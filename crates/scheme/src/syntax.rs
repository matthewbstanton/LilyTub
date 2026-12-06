//! Macros: syntax objects, `syntax-rules`, `syntax-case` and `defmacro`.
//!
//! Syntax is represented as ordinary data in which identifiers introduced
//! by a macro template are wrapped in [`Ident`] objects.  An `Ident`
//! remembers the module of the macro that introduced it (so its free
//! references resolve there) and is unique per expansion (so binders it
//! introduces cannot capture user variables).

use std::cell::RefCell;

use rustc_hash::FxHashMap;

use crate::compile::{Compiler, CoreFn, Ctx, Node, Resolved, RewriteFn, Scope};
use crate::error::{self, R};
use crate::eval::{apply, eval_in_module};
use crate::value::{Object, Value, Vector, equal, gensym, intern};
use crate::{heap, module, reader, sym};

pub struct Ident {
    pub symbol: Value,
    /// The identifier this one wraps: a symbol, or an outer `Ident`.
    pub parent: Value,
    pub module: Value,
    /// Introduced by a macro defined at top level.
    pub toplevel: bool,
}

impl Object for Ident {
    fn type_name(&self) -> &'static str {
        "syntax"
    }
    fn print(&self, out: &mut String, _write: bool) {
        out.push_str("#<syntax ");
        out.push_str(self.symbol.symbol_name().unwrap_or("?"));
        out.push('>');
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Special {
    None,
    Begin,
    Define,
    DefineSyntax,
}

pub struct SyntaxRules {
    literals: Vec<Value>,
    ellipsis: Value,
    rules: Vec<(Value, Value)>,
}

pub enum MacroKind {
    Core(CoreFn),
    Rewrite(RewriteFn),
    Rules(SyntaxRules),
    /// Transformer taking and returning a syntax object.
    Procedural(Value),
    /// Transformer applied to the unwrapped argument forms.
    Defmacro(Value),
}

pub struct Macro {
    pub kind: MacroKind,
    pub name: Value,
    pub module: Value,
    pub special: Special,
    pub toplevel: bool,
}

impl Object for Macro {
    fn type_name(&self) -> &'static str {
        "macro"
    }
    fn print(&self, out: &mut String, _write: bool) {
        out.push_str("#<macro ");
        out.push_str(self.name.symbol_name().unwrap_or("?"));
        out.push('>');
    }
}

pub fn make_macro(kind: MacroKind, name: Value, module: Value, special: Special, toplevel: bool) -> Value {
    Value::foreign(Macro { kind, name, module, special, toplevel })
}

#[inline]
pub fn as_ident(v: Value) -> Option<&'static Ident> {
    v.downcast::<Ident>()
}

#[inline]
pub fn is_identifier(v: Value) -> bool {
    v.is_symbol() || as_ident(v).is_some()
}

/// The symbol named by an identifier.
pub fn symbol_of(v: Value) -> Option<Value> {
    if v.is_symbol() {
        return Some(v);
    }
    as_ident(v).map(|i| i.symbol)
}

fn ident_name(v: Value) -> Option<&'static str> {
    symbol_of(v).and_then(|s| s.symbol_name())
}

fn contains_ident(v: Value) -> bool {
    let mut cur = v;
    loop {
        if let Some(p) = cur.as_pair() {
            if contains_ident(p.car()) {
                return true;
            }
            cur = p.cdr();
        } else if let Some(vec) = cur.get::<Vector>() {
            return vec.iter().any(contains_ident);
        } else {
            return as_ident(cur).is_some();
        }
    }
}

/// `syntax->datum`: removes all identifier wrappers.
pub fn strip(v: Value) -> Value {
    if !contains_ident(v) {
        return v;
    }
    fn go(v: Value) -> Value {
        if let Some(p) = v.as_pair() {
            let copy = Value::cons(go(p.car()), go(p.cdr()));
            if let Some(loc) = reader::source_location(v) {
                reader::set_source_location(copy, loc);
            }
            copy
        } else if let Some(vec) = v.get::<Vector>() {
            Value::vector(vec.iter().map(go).collect())
        } else if let Some(id) = as_ident(v) {
            id.symbol
        } else {
            v
        }
    }
    go(v)
}

/// An identifier that always denotes the core binding `name`, regardless
/// of local bindings or module-level redefinitions at the use site.
pub fn core_id(name: &str) -> Value {
    thread_local! {
        static CACHE: RefCell<FxHashMap<String, Value>> = RefCell::new(FxHashMap::default());
    }
    CACHE.with(|c| {
        if let Some(&v) = c.borrow().get(name) {
            return v;
        }
        let symbol = intern(name);
        let v = Value::foreign(Ident { symbol, parent: symbol, module: module::builtins_module(), toplevel: true });
        c.borrow_mut().insert(name.to_owned(), v);
        v
    })
}

// ---- expansion contexts -------------------------------------------------------

struct Expansion {
    toplevel: bool,
    idents: FxHashMap<(Value, Value), Value>,
}

thread_local! {
    static EXPANSIONS: RefCell<Vec<Expansion>> = const { RefCell::new(Vec::new()) };
}

fn with_expansion<T>(toplevel: bool, f: impl FnOnce() -> T) -> T {
    EXPANSIONS.with(|e| e.borrow_mut().push(Expansion { toplevel, idents: FxHashMap::default() }));
    let result = f();
    EXPANSIONS.with(|e| e.borrow_mut().pop());
    result
}

/// Wraps a template identifier for the current expansion.
fn wrap(leaf: Value, module: Value) -> Value {
    EXPANSIONS.with(|e| {
        let mut stack = e.borrow_mut();
        let Some(exp) = stack.last_mut() else { return leaf };
        let toplevel = exp.toplevel;
        *exp.idents.entry((leaf, module)).or_insert_with(|| {
            let symbol = symbol_of(leaf).unwrap_or(leaf);
            Value::foreign(Ident { symbol, parent: leaf, module, toplevel })
        })
    })
}

// ---- patterns -------------------------------------------------------------------

/// A pattern variable binding: `depth` levels of list nesting around syntax.
#[derive(Clone, Copy)]
struct PatBinding {
    key: Value,
    value: Value,
    depth: u32,
}

struct Matcher<'a> {
    literals: &'a [Value],
    ellipsis: Value,
    /// Compare pattern variables by symbol name (syntax-rules) rather than
    /// by identity (syntax-case).
    by_name: bool,
}

impl Matcher<'_> {
    fn is_ellipsis(&self, v: Value) -> bool {
        is_identifier(v) && symbol_of(v) == Some(self.ellipsis)
    }

    fn is_literal(&self, v: Value) -> bool {
        let name = symbol_of(v);
        self.literals.iter().any(|l| symbol_of(*l) == name)
    }

    fn key(&self, id: Value) -> Value {
        if self.by_name { symbol_of(id).unwrap_or(id) } else { id }
    }

    fn vars(&self, pat: Value, depth: u32, out: &mut Vec<(Value, u32)>) {
        if is_identifier(pat) {
            if !self.is_ellipsis(pat) && !self.is_literal(pat) && ident_name(pat) != Some("_") {
                out.push((self.key(pat), depth));
            }
        } else if let Some(p) = pat.as_pair() {
            let followed = p.cdr().as_pair().is_some_and(|n| self.is_ellipsis(n.car()));
            if followed {
                self.vars(p.car(), depth + 1, out);
                self.vars(p.cdr().as_pair().unwrap().cdr(), depth, out);
            } else {
                self.vars(p.car(), depth, out);
                self.vars(p.cdr(), depth, out);
            }
        } else if let Some(vec) = pat.get::<Vector>() {
            self.vars(Value::list(&vec.to_vec()), depth, out);
        }
    }

    fn matches(&self, pat: Value, form: Value, out: &mut Vec<PatBinding>) -> bool {
        if is_identifier(pat) {
            if ident_name(pat) == Some("_") {
                return true;
            }
            if self.is_literal(pat) {
                return is_identifier(form) && symbol_of(form) == symbol_of(pat);
            }
            out.push(PatBinding { key: self.key(pat), value: form, depth: 0 });
            return true;
        }
        if let Some(p) = pat.as_pair() {
            if let Some(next) = p.cdr().as_pair()
                && self.is_ellipsis(next.car())
            {
                let tail_pat = next.cdr();
                // Minimum number of forms the tail pattern consumes.
                let mut min_tail = 0;
                let mut t = tail_pat;
                while let Some(tp) = t.as_pair() {
                    min_tail += 1;
                    t = tp.cdr();
                }
                let mut items = Vec::new();
                let mut rest = form;
                while let Some(fp) = rest.as_pair() {
                    items.push(fp.car());
                    rest = fp.cdr();
                }
                if items.len() < min_tail {
                    return false;
                }
                let repeat = items.len() - min_tail;
                let mut sub_vars = Vec::new();
                self.vars(p.car(), 0, &mut sub_vars);
                let mut columns: Vec<Vec<Value>> = vec![Vec::new(); sub_vars.len()];
                for &item in &items[..repeat] {
                    let mut sub = Vec::new();
                    if !self.matches(p.car(), item, &mut sub) {
                        return false;
                    }
                    for (col, (key, _)) in columns.iter_mut().zip(&sub_vars) {
                        match sub.iter().find(|b| b.key == *key) {
                            Some(b) => col.push(b.value),
                            None => return false,
                        }
                    }
                }
                for ((key, depth), col) in sub_vars.iter().zip(columns) {
                    out.push(PatBinding { key: *key, value: Value::list(&col), depth: depth + 1 });
                }
                // Rebuild the remaining form: the last `min_tail` items plus
                // the improper tail.
                let remaining = Value::list_with_tail(&items[repeat..], rest);
                return self.matches(tail_pat, remaining, out);
            }
            let Some(fp) = form.as_pair() else { return false };
            return self.matches(p.car(), fp.car(), out) && self.matches(p.cdr(), fp.cdr(), out);
        }
        if pat.is_nil() {
            return form.is_nil();
        }
        if let Some(vec) = pat.get::<Vector>() {
            let Some(fv) = form.get::<Vector>() else { return false };
            return self.matches(Value::list(&vec.to_vec()), Value::list(&fv.to_vec()), out);
        }
        equal(pat, strip(form))
    }
}

struct Template {
    ellipsis: Value,
    by_name: bool,
    module: Value,
}

impl Template {
    fn lookup<'e>(&self, env: &'e [PatBinding], id: Value) -> Option<&'e PatBinding> {
        let key = if self.by_name { symbol_of(id).unwrap_or(id) } else { id };
        env.iter().rev().find(|b| b.key == key)
    }

    fn is_ellipsis(&self, v: Value) -> bool {
        is_identifier(v) && symbol_of(v) == Some(self.ellipsis)
    }

    /// Pattern variables of positive depth occurring in `tmpl`.
    fn driving_vars(&self, env: &[PatBinding], tmpl: Value, out: &mut Vec<Value>) {
        if is_identifier(tmpl) {
            if let Some(b) = self.lookup(env, tmpl)
                && b.depth > 0
                && !out.contains(&b.key)
            {
                out.push(b.key);
            }
        } else if let Some(p) = tmpl.as_pair() {
            self.driving_vars(env, p.car(), out);
            self.driving_vars(env, p.cdr(), out);
        } else if let Some(vec) = tmpl.get::<Vector>() {
            for item in vec.iter() {
                self.driving_vars(env, item, out);
            }
        }
    }

    fn expand(&self, env: &[PatBinding], tmpl: Value, escaped: bool) -> R<Value> {
        if is_identifier(tmpl) {
            return match self.lookup(env, tmpl) {
                Some(b) if b.depth == 0 => Ok(b.value),
                Some(_) => error::syntax("pattern variable used with too few ellipses", strip(tmpl)),
                None => Ok(wrap(tmpl, self.module)),
            };
        }
        if let Some(p) = tmpl.as_pair() {
            if !escaped && self.is_ellipsis(p.car()) {
                // (... template): treat ellipses in template literally.
                return match p.cdr().as_pair() {
                    Some(inner) => self.expand(env, inner.car(), true),
                    None => error::syntax("misplaced ellipsis in template", strip(tmpl)),
                };
            }
            // Count ellipses following the first element.
            let mut depth = 0;
            let mut rest = p.cdr();
            if !escaped {
                while let Some(n) = rest.as_pair() {
                    if !self.is_ellipsis(n.car()) {
                        break;
                    }
                    depth += 1;
                    rest = n.cdr();
                }
            }
            if depth == 0 {
                let car = self.expand(env, p.car(), escaped)?;
                let cdr = self.expand(env, p.cdr(), escaped)?;
                // No source location is attached: code produced by a macro
                // is attributed to where the macro is used.
                return Ok(Value::cons(car, cdr));
            }
            let mut results = Vec::new();
            self.expand_repeated(env, p.car(), depth, &mut results)?;
            let tail = self.expand(env, rest, escaped)?;
            return Ok(Value::list_with_tail(&results, tail));
        }
        if let Some(vec) = tmpl.get::<Vector>() {
            let list = self.expand(env, Value::list(&vec.to_vec()), escaped)?;
            return Ok(Value::vector(list.list_to_vec().unwrap_or_default()));
        }
        Ok(tmpl)
    }

    fn expand_repeated(&self, env: &[PatBinding], sub: Value, depth: u32, out: &mut Vec<Value>) -> R<()> {
        let mut drivers = Vec::new();
        self.driving_vars(env, sub, &mut drivers);
        if drivers.is_empty() {
            return error::syntax("no pattern variable under ellipsis in template", strip(sub));
        }
        let mut len: Option<usize> = None;
        let mut columns: Vec<(PatBinding, Vec<Value>)> = Vec::new();
        for key in drivers {
            let b = *env.iter().rev().find(|b| b.key == key).unwrap();
            let items = b.value.list_to_vec().unwrap_or_default();
            match len {
                None => len = Some(items.len()),
                Some(l) if l != items.len() => {
                    return error::syntax("pattern variables under one ellipsis have different lengths", strip(sub));
                }
                _ => {}
            }
            columns.push((b, items));
        }
        for i in 0..len.unwrap_or(0) {
            let mut inner: Vec<PatBinding> = env.to_vec();
            for (b, items) in &columns {
                inner.push(PatBinding { key: b.key, value: items[i], depth: b.depth - 1 });
            }
            if depth > 1 {
                self.expand_repeated(&inner, sub, depth - 1, out)?;
            } else {
                out.push(self.expand(&inner, sub, false)?);
            }
        }
        Ok(())
    }
}

// ---- syntax-rules -----------------------------------------------------------------

fn parse_syntax_rules(spec: Value) -> R<SyntaxRules> {
    // (syntax-rules [ellipsis] (literal ...) (pattern template) ...)
    let Some(mut items) = spec.list_to_vec() else { return error::syntax("bad syntax-rules", strip(spec)) };
    items.remove(0);
    let mut ellipsis = sym!("...");
    if items.first().is_some_and(|v| is_identifier(*v)) {
        ellipsis = symbol_of(items.remove(0)).unwrap();
    }
    if items.is_empty() {
        return error::syntax("bad syntax-rules", strip(spec));
    }
    let literals = items.remove(0).list_to_vec().unwrap_or_default();
    let mut rules = Vec::new();
    for rule in items {
        let parts = rule.list_to_vec().unwrap_or_default();
        if parts.len() != 2 {
            return error::syntax("bad syntax-rules clause", strip(rule));
        }
        rules.push((parts[0], parts[1]));
    }
    Ok(SyntaxRules { literals, ellipsis, rules })
}

fn expand_rules(rules: &SyntaxRules, module: Value, form: Value) -> R<Value> {
    let matcher = Matcher { literals: &rules.literals, ellipsis: rules.ellipsis, by_name: true };
    for &(pattern, template) in &rules.rules {
        let mut env = Vec::new();
        // The keyword position of the pattern is ignored.
        let (Some(pp), Some(fp)) = (pattern.as_pair(), form.as_pair()) else { continue };
        if matcher.matches(pp.cdr(), fp.cdr(), &mut env) {
            let t = Template { ellipsis: rules.ellipsis, by_name: true, module };
            return t.expand(&env, template, false);
        }
    }
    error::syntax("source expression failed to match any pattern", strip(form))
}

/// Expands one use of a non-core macro.
pub fn expand(cc: &Compiler, mac: &'static Macro, form: Value) -> R<Value> {
    match &mac.kind {
        MacroKind::Core(_) => unreachable!("core forms are compiled directly"),
        MacroKind::Rewrite(f) => f(cc, form),
        MacroKind::Rules(rules) => with_expansion(mac.toplevel, || expand_rules(rules, mac.module, form)),
        MacroKind::Procedural(proc) => with_expansion(mac.toplevel, || apply(*proc, &[form])),
        MacroKind::Defmacro(proc) => {
            let args = strip(form.cdr()?).list_to_vec().unwrap_or_default();
            apply(*proc, &args)
        }
    }
}

/// Builds the macro defined by a `define-syntax`-like form; returns the
/// identifier being defined and the macro object.
pub fn macro_from_definition(cc: &Compiler, form: Value, toplevel: bool) -> R<(Value, Value)> {
    let Some(items) = form.list_to_vec() else { return error::syntax("bad macro definition", strip(form)) };
    if items.len() < 3 {
        return error::syntax("bad macro definition", strip(form));
    }
    let keyword = ident_name(items[0]).unwrap_or("");
    // The starred forms take lambda* parameter lists.
    let lambda = core_id(if keyword.contains('*') { "lambda*" } else { "lambda" });
    match keyword {
        "define-syntax-rule" => {
            let Some(head) = items[1].as_pair() else { return error::syntax("bad define-syntax-rule", strip(form)) };
            let template = *items.last().unwrap();
            let rules = SyntaxRules { literals: Vec::new(), ellipsis: sym!("..."), rules: vec![(items[1], template)] };
            let name = head.car();
            Ok((name, make_macro(MacroKind::Rules(rules), strip(name), cc.module, Special::None, toplevel)))
        }
        "define-macro" | "defmacro" | "defmacro-public" | "defmacro*" | "defmacro*-public" => {
            let (name, proc_form) = if keyword.starts_with("defmacro") {
                // (defmacro name formals body ...)
                (items[1], Value::cons(lambda, Value::cons(items[2], Value::list(&items[3..]))))
            } else if let Some(head) = items[1].as_pair() {
                // (define-macro (name . formals) body ...)
                (head.car(), Value::cons(lambda, Value::cons(head.cdr(), Value::list(&items[2..]))))
            } else {
                (items[1], items[2])
            };
            let proc = eval_in_module(proc_form, cc.module)?;
            let mac = make_macro(MacroKind::Defmacro(proc), strip(name), cc.module, Special::None, toplevel);
            if keyword.contains("public") && toplevel {
                module::module_define(cc.module, strip(name), mac);
                module::module_export(cc.module, strip(name), strip(name))?;
            }
            Ok((name, mac))
        }
        _ => {
            // (define-syntax name transformer)
            let name = items[1];
            let value = eval_in_module(items[2], cc.module)?;
            let mac = match value.downcast::<Macro>() {
                Some(m) => match &m.kind {
                    MacroKind::Rules(r) => {
                        let rules = SyntaxRules { literals: r.literals.clone(), ellipsis: r.ellipsis, rules: r.rules.clone() };
                        make_macro(MacroKind::Rules(rules), strip(name), m.module, Special::None, toplevel)
                    }
                    _ => value,
                },
                None if value.is_procedure() => make_macro(MacroKind::Procedural(value), strip(name), cc.module, Special::None, toplevel),
                None => return error::syntax("invalid syntax transformer", strip(form)),
            };
            Ok((name, mac))
        }
    }
}

// ---- core forms -------------------------------------------------------------------

fn node(n: Node) -> &'static Node {
    heap::alloc(n)
}

fn nodes(n: &[Node]) -> &'static [Node] {
    heap::alloc_slice(n)
}

fn prim_call(name: &str, args: &[Node]) -> Node {
    Node::Call(node(Node::Const(module::core_ref(name))), nodes(args), false)
}

fn c_syntax_rules(cc: &Compiler, x: Value, _: &Scope, _: Ctx) -> R<Node> {
    let rules = parse_syntax_rules(x)?;
    Ok(Node::Const(make_macro(MacroKind::Rules(rules), Value::FALSE, cc.module, Special::None, true)))
}

/// Identifiers in `tmpl` that denote pattern variables, with a node that
/// reads each one.
fn template_vars(cc: &Compiler, s: &Scope, tmpl: Value, out: &mut Vec<(Value, i32, Node)>) {
    if is_identifier(tmpl) {
        if out.iter().any(|(k, _, _)| *k == tmpl) {
            return;
        }
        match cc.resolve(s, tmpl) {
            Resolved::Local(var) if var.pattern_depth.get() >= 0 => out.push((tmpl, var.pattern_depth.get(), Node::Local(var))),
            Resolved::Captured(i, var) if var.pattern_depth.get() >= 0 => {
                out.push((tmpl, var.pattern_depth.get(), Node::Captured(i, var)));
            }
            _ => {}
        }
    } else if let Some(p) = tmpl.as_pair() {
        template_vars(cc, s, p.car(), out);
        template_vars(cc, s, p.cdr(), out);
    } else if let Some(vec) = tmpl.get::<Vector>() {
        for item in vec.iter() {
            template_vars(cc, s, item, out);
        }
    }
}

fn emit_syntax(cc: &Compiler, s: &Scope, tmpl: Value, extra: Vec<(Value, i32, Node)>) -> Node {
    let mut vars = extra;
    template_vars(cc, s, tmpl, &mut vars);
    let keys: Vec<Value> = vars.iter().map(|(k, _, _)| *k).collect();
    let depths: Vec<Value> = vars.iter().map(|(_, d, _)| Value::int(*d as i64)).collect();
    let mut args = vec![Node::Const(tmpl), Node::Const(cc.module), Node::Const(Value::list(&keys)), Node::Const(Value::list(&depths))];
    args.extend(vars.iter().map(|(_, _, n)| *n));
    prim_call("%syntax", &args)
}

fn c_syntax(cc: &Compiler, x: Value, s: &Scope, _: Ctx) -> R<Node> {
    let Some(tmpl) = x.cdr()?.as_pair().map(|p| p.car()) else { return error::syntax("bad syntax form", strip(x)) };
    Ok(emit_syntax(cc, s, tmpl, Vec::new()))
}

/// Replaces `unsyntax` forms by fresh pattern variables.
fn lift_unsyntax(cc: &Compiler, s: &Scope, tmpl: Value, extra: &mut Vec<(Value, i32, Node)>) -> R<Value> {
    let Some(p) = tmpl.as_pair() else {
        if let Some(vec) = tmpl.get::<Vector>() {
            let list = lift_unsyntax(cc, s, Value::list(&vec.to_vec()), extra)?;
            return Ok(Value::vector(list.list_to_vec().unwrap_or_default()));
        }
        return Ok(tmpl);
    };
    let unary = |v: Value, name: &str| -> Option<Value> {
        let vp = v.as_pair()?;
        if ident_name(vp.car()) != Some(name) {
            return None;
        }
        let arg = vp.cdr().as_pair()?;
        if arg.cdr().is_nil() { Some(arg.car()) } else { None }
    };
    if let Some(e) = unary(tmpl, "unsyntax") {
        let key = gensym("unsyntax");
        extra.push((key, 0, cc.compile(e, s, Ctx::inner(false))?));
        return Ok(key);
    }
    if let Some(e) = unary(p.car(), "unsyntax-splicing") {
        let key = gensym("unsyntax-splicing");
        extra.push((key, 1, cc.compile(e, s, Ctx::inner(false))?));
        let rest = lift_unsyntax(cc, s, p.cdr(), extra)?;
        return Ok(Value::cons(key, Value::cons(sym!("..."), rest)));
    }
    let car = lift_unsyntax(cc, s, p.car(), extra)?;
    let cdr = lift_unsyntax(cc, s, p.cdr(), extra)?;
    Ok(Value::cons(car, cdr))
}

fn c_quasisyntax(cc: &Compiler, x: Value, s: &Scope, _: Ctx) -> R<Node> {
    let Some(tmpl) = x.cdr()?.as_pair().map(|p| p.car()) else { return error::syntax("bad quasisyntax form", strip(x)) };
    let mut extra = Vec::new();
    let lifted = lift_unsyntax(cc, s, tmpl, &mut extra)?;
    Ok(emit_syntax(cc, s, lifted, extra))
}

fn c_syntax_case(cc: &Compiler, x: Value, s: &Scope, c: Ctx) -> R<Node> {
    let Some(items) = x.list_to_vec() else { return error::syntax("bad syntax-case", strip(x)) };
    if items.len() < 3 {
        return error::syntax("bad syntax-case", strip(x));
    }
    let literals = items[2].list_to_vec().unwrap_or_default();
    let matcher = Matcher { literals: &literals, ellipsis: sym!("..."), by_name: false };
    let outer_mark = s.mark();
    let subject = s.declare(gensym("subject"), false);
    let subject_init = cc.compile(items[1], s, Ctx::inner(false))?;
    struct Clause {
        test: Node,
        binds: Vec<Node>,
        fender: Option<Node>,
        output: Node,
    }
    let mut clauses = Vec::new();
    for &clause in &items[3..] {
        let parts = clause.list_to_vec().unwrap_or_default();
        if parts.len() < 2 || parts.len() > 3 {
            return error::syntax("bad syntax-case clause", strip(clause));
        }
        let pattern = parts[0];
        let mut pvars = Vec::new();
        matcher.vars(pattern, 0, &mut pvars);
        let mark = s.mark();
        let result = s.declare(gensym("match"), false);
        let keys: Vec<Value> = pvars.iter().map(|(k, _)| *k).collect();
        let test = Node::Bind(
            result,
            node(prim_call(
                "%syntax-match",
                &[Node::Local(subject), Node::Const(pattern), Node::Const(Value::list(&literals)), Node::Const(Value::list(&keys))],
            )),
        );
        let mut binds = Vec::new();
        for (i, &(key, depth)) in pvars.iter().enumerate() {
            let var = s.declare(key, false);
            var.pattern_depth.set(depth as i32);
            binds.push(Node::Bind(var, node(prim_call("vector-ref", &[Node::Local(result), Node::Const(Value::int(i as i64))]))));
        }
        let fender = if parts.len() == 3 { Some(cc.compile(parts[1], s, Ctx::inner(false))?) } else { None };
        let output = cc.compile(*parts.last().unwrap(), s, Ctx::inner(c.tail))?;
        s.release(mark);
        clauses.push(Clause { test, binds, fender, output });
    }
    s.release(outer_mark);
    let mut rest: &'static Node = node(prim_call("%syntax-no-match", &[Node::Local(subject)]));
    for clause in clauses.into_iter().rev() {
        let matched = match clause.fender {
            Some(f) => Node::If(node(f), node(clause.output), rest),
            None => clause.output,
        };
        let mut seq = clause.binds;
        seq.push(matched);
        let body = Node::Seq(nodes(&seq));
        // The Bind node yields the match result, which doubles as the test.
        rest = node(Node::If(
            node(Node::Seq(nodes(&[
                clause.test,
                Node::Local(match clause.test {
                    Node::Bind(var, _) => var,
                    _ => unreachable!(),
                }),
            ]))),
            node(body),
            rest,
        ));
    }
    Ok(Node::Seq(nodes(&[Node::Bind(subject, node(subject_init)), *rest])))
}

fn c_let_syntax(cc: &Compiler, x: Value, s: &Scope, c: Ctx) -> R<Node> {
    let Some(items) = x.list_to_vec() else { return error::syntax("bad let-syntax", strip(x)) };
    if items.len() < 3 {
        return error::syntax("bad let-syntax", strip(x));
    }
    let mark = s.mark();
    for binding in items[1].list_to_vec().unwrap_or_default() {
        let parts = binding.list_to_vec().unwrap_or_default();
        if parts.len() != 2 {
            return error::syntax("bad let-syntax binding", strip(binding));
        }
        let form = Value::list(&[core_id("define-syntax"), parts[0], parts[1]]);
        cc.define_syntax_form(form, Some(s))?;
    }
    let body = cc.compile_body(&items[2..], s, c.tail, x);
    s.release(mark);
    body
}

fn int_list(v: Value) -> Vec<u32> {
    v.iter().map(|d| d.as_fixnum().unwrap_or(0) as u32).collect()
}

pub(crate) fn init() {
    use crate::compile::defcore;
    use crate::prim;

    defcore("syntax-rules", c_syntax_rules, Special::None);
    defcore("syntax", c_syntax, Special::None);
    defcore("quasisyntax", c_quasisyntax, Special::None);
    defcore("syntax-case", c_syntax_case, Special::None);
    defcore("let-syntax", c_let_syntax, Special::None);
    defcore("letrec-syntax", c_let_syntax, Special::None);

    // (%syntax template module keys depths value ...)
    prim!("%syntax", 4, 0, true, |a| {
        let keys = a[2].list_to_vec().unwrap_or_default();
        let depths = int_list(a[3]);
        let env: Vec<PatBinding> =
            keys.iter().zip(depths).zip(&a[4..]).map(|((key, depth), value)| PatBinding { key: *key, value: *value, depth }).collect();
        let t = Template { ellipsis: sym!("..."), by_name: false, module: a[1] };
        t.expand(&env, a[0], false)
    });
    // (%syntax-match subject pattern literals keys) => vector of bindings or #f
    prim!("%syntax-match", 4, 0, false, |a| {
        let literals = a[2].list_to_vec().unwrap_or_default();
        let matcher = Matcher { literals: &literals, ellipsis: sym!("..."), by_name: false };
        let mut env = Vec::new();
        if !matcher.matches(a[1], a[0], &mut env) {
            return Ok(Value::FALSE);
        }
        let mut out = Vec::new();
        for key in a[3].iter() {
            match env.iter().find(|b| b.key == key) {
                Some(b) => out.push(b.value),
                None => out.push(Value::NIL),
            }
        }
        Ok(Value::vector(out))
    });
    prim!("%syntax-no-match", 1, 0, false, |a| { error::syntax("source expression failed to match any pattern", strip(a[0])) });
    prim!("syntax->datum", 1, 0, false, |a| Ok(strip(a[0])));
    prim!("datum->syntax", 2, 0, true, |a| {
        // The datum takes the lexical context of the template identifier.
        let Some(id) = as_ident(a[0]) else { return Ok(a[1]) };
        fn go(v: Value, module: Value) -> Value {
            if v.is_symbol() {
                wrap(v, module)
            } else if let Some(p) = v.as_pair() {
                Value::cons(go(p.car(), module), go(p.cdr(), module))
            } else {
                v
            }
        }
        Ok(go(a[1], id.module))
    });
    prim!("identifier?", 1, 0, false, |a| Ok(Value::bool(is_identifier(a[0]))));
    prim!("syntax?", 1, 0, false, |a| Ok(Value::bool(as_ident(a[0]).is_some())));
    prim!("free-identifier=?", 2, 0, false, |a| Ok(Value::bool(symbol_of(a[0]) == symbol_of(a[1]))));
    prim!("bound-identifier=?", 2, 0, false, |a| Ok(Value::bool(a[0] == a[1])));
    prim!("generate-temporaries", 1, 0, false, |a| {
        let n = a[0].list_len().unwrap_or(0);
        Ok(Value::list(&(0..n).map(|_| gensym("t-")).collect::<Vec<_>>()))
    });
    prim!("syntax-source", 1, 0, false, |_| Ok(Value::FALSE));
    prim!("syntax-violation", 3, 1, false, |a| {
        let message = a[1].as_string().unwrap_or_default();
        error::syntax_violation(a[0], &message, a[2], a.get(3).copied().unwrap_or(Value::FALSE))
    });
    prim!("macro?", 1, 0, false, |a| Ok(Value::bool(a[0].downcast::<Macro>().is_some())));
    prim!("macro-transformer", 1, 0, false, |a| {
        Ok(match a[0].downcast::<Macro>().map(|m| &m.kind) {
            Some(MacroKind::Procedural(p) | MacroKind::Defmacro(p)) => *p,
            _ => Value::FALSE,
        })
    });
    prim!("make-syntax-transformer", 3, 0, false, |a| {
        Ok(make_macro(MacroKind::Procedural(a[2]), a[0], module::current_module(), Special::None, true))
    });
    prim!("macroexpand", 1, 0, true, |a| {
        let cc = Compiler { module: module::current_module(), site: std::cell::Cell::new(None) };
        let scope = Scope::new(None);
        let mut form = a[0];
        while let Some(p) = form.as_pair() {
            if !is_identifier(p.car()) {
                break;
            }
            match cc.head_macro(&scope, p.car()) {
                Some(mac) if !matches!(mac.kind, MacroKind::Core(_)) => form = expand(&cc, mac, form)?,
                _ => break,
            }
        }
        Ok(strip(form))
    });
}
