//! Control flow, procedures, dynamic state, evaluation and modules.

use std::cell::{Cell, RefCell};

use rustc_hash::FxHashMap;

use crate::error::{self, R};
use crate::eval::{self, apply, call_depth, unwind_calls};
use crate::prims::{native, opt_arg, string_arg};
use crate::value::{Closure, Keyword, Object, Primitive, V, Value, Values, equal, eqv, gensym, intern};
use crate::{module, port, prim, printer, sym};

pub struct Promise {
    thunk: Cell<Value>,
    value: Cell<Option<Value>>,
}

impl Object for Promise {
    fn type_name(&self) -> &'static str {
        "promise"
    }
}

pub fn force(v: Value) -> R {
    let Some(p) = v.downcast::<Promise>() else { return Ok(v) };
    if let Some(value) = p.value.get() {
        return Ok(value);
    }
    let value = apply(p.thunk.get(), &[])?;
    // The thunk may have forced the promise recursively.
    if let Some(earlier) = p.value.get() {
        return Ok(earlier);
    }
    p.value.set(Some(value));
    p.thunk.set(Value::FALSE);
    Ok(value)
}

pub struct Fluid {
    pub value: Cell<Value>,
}

impl Object for Fluid {
    fn type_name(&self) -> &'static str {
        "fluid"
    }
}

pub struct Parameter {
    pub value: Cell<Value>,
    pub converter: Value,
}

impl Object for Parameter {
    fn type_name(&self) -> &'static str {
        "parameter"
    }
    fn apply(&self, _this: Value, args: &[Value]) -> Option<R> {
        Some(match args {
            [] => Ok(self.value.get()),
            [v] => {
                self.value.set(*v);
                Ok(Value::UNSPECIFIED)
            }
            _ => error::misc("parameter", "too many arguments", &[]),
        })
    }
    fn is_procedure(&self) -> bool {
        true
    }
}

/// Temporarily rebinds fluids or parameters around `body`.
fn with_dynamic_bindings(cells: &[&Cell<Value>], values: &[Value], body: impl FnOnce() -> R) -> R {
    let saved: Vec<Value> = cells.iter().map(|c| c.get()).collect();
    for (cell, value) in cells.iter().zip(values) {
        cell.set(*value);
    }
    let result = body();
    for (cell, value) in cells.iter().zip(saved) {
        cell.set(value);
    }
    result
}

pub struct ProcedureWithSetter {
    pub procedure: Value,
    pub setter: Value,
}

impl Object for ProcedureWithSetter {
    fn type_name(&self) -> &'static str {
        "procedure-with-setter"
    }
    fn apply(&self, _this: Value, args: &[Value]) -> Option<R> {
        Some(apply(self.procedure, args))
    }
    fn is_procedure(&self) -> bool {
        true
    }
}

pub fn make_procedure_with_setter(procedure: Value, setter: Value) -> Value {
    Value::foreign(ProcedureWithSetter { procedure, setter })
}

struct CaseLambda {
    clauses: Vec<Value>,
}

impl Object for CaseLambda {
    fn type_name(&self) -> &'static str {
        "procedure"
    }
    fn apply(&self, this: Value, args: &[Value]) -> Option<R> {
        for &clause in &self.clauses {
            let Some(c) = clause.get::<Closure>() else { continue };
            let l = c.code;
            let n = args.len() as u32;
            let max_ok = l.rest.is_some() || l.has_keys || n <= l.nreq + l.nopt;
            if n >= l.nreq && max_ok {
                return Some(apply(clause, args));
            }
        }
        Some(error::wrong_num_args(this))
    }
    fn is_procedure(&self) -> bool {
        true
    }
}

struct Continuation {
    id: i64,
}

impl Object for Continuation {
    fn type_name(&self) -> &'static str {
        "continuation"
    }
    fn apply(&self, _this: Value, args: &[Value]) -> Option<R> {
        Some(error::throw(sym!("%escape"), Value::cons(Value::int(self.id), Value::list(args))))
    }
    fn is_procedure(&self) -> bool {
        true
    }
}

thread_local! {
    static CONTINUATION_IDS: Cell<i64> = const { Cell::new(0) };
    static OBJECT_PROPERTIES: RefCell<FxHashMap<Value, Value>> = RefCell::new(FxHashMap::default());
}

/// Calls `f` with an escape-only continuation.
fn call_with_escape(f: Value) -> R {
    let id = CONTINUATION_IDS.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    let k = Value::foreign(Continuation { id });
    let depth = call_depth();
    match apply(f, &[k]) {
        Ok(v) => Ok(v),
        Err(thrown) => {
            let (key, args) = error::pending();
            if key == sym!("%escape") && args.as_pair().is_some_and(|p| p.car().as_fixnum() == Some(id)) {
                unwind_calls(depth);
                let vals = args.cdr()?.list_to_vec().unwrap_or_default();
                return Ok(Value::values(&vals));
            }
            Err(thrown)
        }
    }
}

fn is_uncatchable(key: Value) -> bool {
    key == sym!("%escape")
}

fn key_matches(wanted: Value, key: Value) -> bool {
    !is_uncatchable(key) && (wanted == Value::TRUE || wanted == key)
}

/// `(catch key thunk handler [pre-unwind-handler])`
pub fn catch(wanted: Value, thunk: Value, handler: Value, pre_unwind: Option<Value>) -> R {
    let depth = call_depth();
    let loads = eval::load_depth();
    match apply(thunk, &[]) {
        Ok(v) => Ok(v),
        Err(thrown) => {
            let (key, args) = error::pending();
            if !key_matches(wanted, key) {
                return Err(thrown);
            }
            let handler_args = Value::cons(key, args).list_to_vec().unwrap_or_else(|| vec![key]);
            if let Some(pre) = pre_unwind {
                apply(pre, &handler_args)?;
            }
            unwind_calls(depth);
            eval::unwind_loads(loads);
            apply(handler, &handler_args)
        }
    }
}

pub fn object_property(obj: Value, key: Value) -> Value {
    OBJECT_PROPERTIES.with(|props| {
        let props = props.borrow();
        let Some(alist) = props.get(&obj) else { return Value::FALSE };
        alist.iter().find_map(|entry| entry.as_pair().filter(|p| p.car() == key).map(|p| p.cdr())).unwrap_or(Value::FALSE)
    })
}

pub fn set_object_property(obj: Value, key: Value, value: Value) {
    OBJECT_PROPERTIES.with(|props| {
        let mut props = props.borrow_mut();
        let alist = props.get(&obj).copied().unwrap_or(Value::NIL);
        if let Some(p) = alist.iter().find_map(|entry| entry.as_pair().filter(|p| p.car() == key)) {
            p.set_cdr(value);
        } else {
            props.insert(obj, Value::cons(Value::cons(key, value), alist));
        }
    });
}

thread_local! {
    /// The procedure properties of closures, which are rarely set.
    static CLOSURE_PROPERTIES: RefCell<FxHashMap<Value, Value>> = RefCell::new(FxHashMap::default());
}

/// The property alist of a procedure.
fn procedure_props(v: Value) -> Option<Value> {
    match v.view() {
        V::Closure(_) => Some(closure_props(v)),
        V::Prim(p) => Some(p.props.get()),
        _ => None,
    }
}

fn closure_props(v: Value) -> Value {
    CLOSURE_PROPERTIES.with(|t| t.borrow().get(&v).copied().unwrap_or(Value::NIL))
}

fn set_procedure_props(v: Value, alist: Value) {
    match v.view() {
        V::Closure(_) => CLOSURE_PROPERTIES.with(|t| {
            t.borrow_mut().insert(v, alist);
        }),
        V::Prim(p) => p.props.set(alist),
        _ => {}
    }
}

pub fn procedure_name(v: Value) -> Value {
    match v.view() {
        V::Closure(c) => {
            let explicit = alist_get(closure_props(v), sym!("name"));
            if explicit.is_true() { explicit } else { c.code.name.get() }
        }
        V::Prim(p) => intern(p.name),
        V::Foreign(_) => match v.downcast::<ProcedureWithSetter>() {
            Some(pws) => procedure_name(pws.procedure),
            None => v.downcast::<super::NativeFn>().map_or(Value::FALSE, |f| intern(f.name)),
        },
        _ => Value::FALSE,
    }
}

fn alist_get(alist: Value, key: Value) -> Value {
    alist.iter().find_map(|entry| entry.as_pair().filter(|p| p.car() == key).map(|p| p.cdr())).unwrap_or(Value::FALSE)
}

pub fn procedure_property(proc: Value, key: Value) -> Value {
    if key == sym!("name") {
        return procedure_name(proc);
    }
    if key == sym!("documentation")
        && let Some(c) = proc.get::<Closure>()
    {
        let explicit = alist_get(closure_props(proc), key);
        return if explicit.is_true() { explicit } else { c.code.doc.get() };
    }
    match procedure_props(proc) {
        Some(props) => alist_get(props, key),
        None => match proc.downcast::<ProcedureWithSetter>() {
            Some(pws) => procedure_property(pws.procedure, key),
            None => Value::FALSE,
        },
    }
}

pub fn set_procedure_property(proc: Value, key: Value, value: Value) -> R<()> {
    let target = match proc.downcast::<ProcedureWithSetter>() {
        Some(pws) => pws.procedure,
        None => proc,
    };
    let Some(props) = procedure_props(target) else {
        return error::wrong_type("set-procedure-property!", 1, proc);
    };
    match props.iter().find_map(|entry| entry.as_pair().filter(|p| p.car() == key)) {
        Some(p) => p.set_cdr(value),
        None => set_procedure_props(target, Value::cons(Value::cons(key, value), props)),
    }
    Ok(())
}

/// `(req opt rest?)` as returned by `procedure-minimum-arity`.
fn arity(v: Value) -> Option<(i64, i64, bool)> {
    match v.view() {
        V::Closure(c) => Some((c.code.nreq as i64, c.code.nopt as i64, c.code.rest.is_some() || c.code.has_keys)),
        V::Prim(p) => Some((p.req as i64, p.opt as i64, p.rest)),
        V::Foreign(_) => match v.downcast::<ProcedureWithSetter>() {
            Some(pws) => arity(pws.procedure),
            None if v.is_procedure() => Some((0, 0, true)),
            None => None,
        },
        _ => None,
    }
}

pub struct Hook {
    procs: RefCell<Vec<Value>>,
}

impl Object for Hook {
    fn type_name(&self) -> &'static str {
        "hook"
    }
}

fn module_spec(m: Value, spec: Value) -> R<Value> {
    // spec: (name ...) or ((name ...) #:select (...) #:prefix p #:hide (...) #:renamer proc)
    let is_plain = spec.as_pair().is_some_and(|p| p.car().is_symbol());
    if is_plain {
        let iface = module::resolve_interface(spec)?;
        module::module_use(m, iface);
        return Ok(iface);
    }
    let Some(p) = spec.as_pair() else { return error::syntax("bad module specification", spec) };
    let iface = module::resolve_interface(p.car())?;
    let options = p.cdr().list_to_vec().unwrap_or_default();
    let mut select: Option<Vec<(Value, Value)>> = None;
    let mut prefix: Option<String> = None;
    let mut hide: Vec<Value> = Vec::new();
    let mut i = 0;
    while i + 1 < options.len() {
        let key = options[i].get::<Keyword>().and_then(|k| k.symbol.symbol_name()).unwrap_or("");
        let value = options[i + 1];
        match key {
            "select" => {
                select = Some(
                    value
                        .iter()
                        .map(|item| match item.as_pair() {
                            Some(pair) => (pair.car(), pair.cdr()),
                            None => (item, item),
                        })
                        .collect(),
                );
            }
            "prefix" => prefix = value.symbol_name().map(str::to_owned),
            "hide" => hide = value.list_to_vec().unwrap_or_default(),
            _ => {}
        }
        i += 2;
    }
    if select.is_none() && prefix.is_none() && hide.is_empty() {
        module::module_use(m, iface);
        return Ok(iface);
    }
    let custom = module::custom_interface(iface, select, prefix.as_deref(), &hide)?;
    module::module_use(m, custom);
    Ok(custom)
}

fn export_names(m: Value, names: Value, re_export: bool) -> R<()> {
    for item in names.iter() {
        let (name, as_name) = match item.as_pair() {
            Some(p) => (p.car(), p.cdr()),
            None => (item, item),
        };
        if re_export {
            module::module_re_export(m, name, as_name)?;
        } else {
            module::module_export(m, name, as_name)?;
        }
    }
    Ok(())
}

fn define_module(args: Value) -> R {
    let Some(p) = args.as_pair() else { return error::syntax("bad define-module", args) };
    let m = module::define_module(p.car());
    module::set_current_module(m);
    let options = p.cdr().list_to_vec().unwrap_or_default();
    let mut i = 0;
    while i < options.len() {
        let key = options[i].get::<Keyword>().and_then(|k| k.symbol.symbol_name()).unwrap_or("");
        let value = options.get(i + 1).copied().unwrap_or(Value::NIL);
        match key {
            "use-module" => {
                module_spec(m, value)?;
                i += 2;
            }
            "export" | "export-syntax" | "replace" | "replace-syntax" => {
                export_names(m, value, false)?;
                i += 2;
            }
            "re-export" | "re-export-and-replace" | "re-export-syntax" => {
                // The names may not exist yet; defer nothing, as Guile also
                // resolves them eagerly.
                export_names(m, value, true)?;
                i += 2;
            }
            "autoload" => {
                module_spec(m, value)?;
                i += 3;
            }
            "pure" | "no-backtrace" => i += 1,
            _ => i += 2,
        }
    }
    Ok(m)
}

pub(crate) fn init() {
    let apply_prim = prim!("apply", 1, 0, true, |a| {
        if a.len() == 1 {
            return apply(a[0], &[]);
        }
        let (target, args) = eval::spread_apply_args(a)?;
        apply(target, &args)
    });
    eval::set_apply_prim(apply_prim);

    prim!("values", 0, 0, true, |a| Ok(Value::values(a)));
    prim!("call-with-values", 2, 0, false, |a| {
        let produced = apply(a[0], &[])?;
        match produced.get::<Values>() {
            Some(vals) => apply(a[1], vals.vals),
            None => apply(a[1], &[produced]),
        }
    });
    // Converts a possibly multiple-valued result to a list.
    prim!("%values->list", 1, 0, false, |a| {
        Ok(match a[0].get::<Values>() {
            Some(vals) => Value::list(vals.vals),
            None => Value::list(&[a[0]]),
        })
    });

    prim!("throw", 1, 0, true, |a| error::throw(a[0], Value::list(&a[1..])));
    prim!("catch", 3, 1, false, |a| catch(a[0], a[1], a[2], opt_arg(a, 3)));
    prim!("with-throw-handler", 3, 0, false, |a| {
        match apply(a[1], &[]) {
            Ok(v) => Ok(v),
            Err(thrown) => {
                let pending = error::pending();
                if !key_matches(a[0], pending.0) {
                    return Err(thrown);
                }
                let handler_args = Value::cons(pending.0, pending.1).list_to_vec().unwrap_or_default();
                apply(a[2], &handler_args)?;
                error::rethrow(pending)
            }
        }
    });
    // Exceptions are represented as (key . args) lists.  The handler runs
    // after unwinding; its value is returned (as with #:unwind? #t).
    prim!("with-exception-handler", 2, 0, true, |a| {
        let depth = call_depth();
        match apply(a[1], &[]) {
            Ok(v) => Ok(v),
            Err(thrown) => {
                let (key, args) = error::pending();
                if is_uncatchable(key) {
                    return Err(thrown);
                }
                unwind_calls(depth);
                let exception = if key == sym!("%exception") { args.car()? } else { Value::cons(key, args) };
                apply(a[0], &[exception])
            }
        }
    });
    prim!("raise-exception", 1, 0, true, |a| error::throw(sym!("%exception"), Value::list(&[a[0]])));
    prim!("raise", 1, 0, false, |a| error::throw(sym!("%exception"), Value::list(&[a[0]])));
    prim!("exception-kind", 1, 0, false, |a| Ok(a[0].as_pair().map_or(sym!("%exception"), |p| p.car())));
    prim!("exception-args", 1, 0, false, |a| Ok(a[0].as_pair().map_or(Value::NIL, |p| p.cdr())));
    prim!("error", 0, 0, true, |a| {
        if a.is_empty() {
            return error::misc("", "?", &[]);
        }
        let mut fmt = String::from("~A");
        for _ in 1..a.len() {
            fmt.push_str(" ~S");
        }
        error::scm_error(sym!("misc-error"), "", &fmt, Value::list(a), Value::FALSE)
    });
    prim!("scm-error", 5, 0, false, |a| error::throw(a[0], Value::list(&a[1..])));
    prim!("dynamic-wind", 3, 0, false, |a| {
        apply(a[0], &[])?;
        let result = apply(a[1], &[]);
        let pending = error::pending();
        apply(a[2], &[])?;
        match result {
            Ok(v) => Ok(v),
            Err(_) => error::rethrow(pending),
        }
    });
    prim!("call-with-current-continuation", 1, 0, false, |a| call_with_escape(a[0]));
    prim!("call/cc", 1, 0, false, |a| call_with_escape(a[0]));
    prim!("call-with-escape-continuation", 1, 0, false, |a| call_with_escape(a[0]));
    prim!("call/ec", 1, 0, false, |a| call_with_escape(a[0]));
    prim!("make-prompt-tag", 0, 1, false, |_| Ok(gensym("prompt")));
    prim!("default-prompt-tag", 0, 0, false, |_| Ok(sym!("%default-prompt")));
    prim!("call-with-prompt", 3, 0, false, |a| {
        let depth = call_depth();
        match apply(a[1], &[]) {
            Ok(v) => Ok(v),
            Err(thrown) => {
                let (key, args) = error::pending();
                if key == sym!("%abort") && args.as_pair().is_some_and(|p| p.car() == a[0]) {
                    unwind_calls(depth);
                    // The continuation passed to the handler cannot be
                    // resumed; only escaping aborts are supported.
                    let k = native("aborted-continuation", |_| error::misc("", "delimited continuations cannot be re-entered", &[]));
                    let mut handler_args = vec![k];
                    handler_args.extend(args.cdr()?.iter());
                    return apply(a[2], &handler_args);
                }
                Err(thrown)
            }
        }
    });
    prim!("abort-to-prompt", 1, 0, true, |a| error::throw(sym!("%abort"), Value::list(a)));

    prim!("make-promise", 1, 0, false, |a| { Ok(Value::foreign(Promise { thunk: Cell::new(a[0]), value: Cell::new(None) })) });
    prim!("force", 1, 0, false, |a| force(a[0]));
    prim!("promise?", 1, 0, false, |a| Ok(Value::bool(a[0].downcast::<Promise>().is_some())));

    prim!("procedure?", 1, 0, false, |a| Ok(Value::bool(a[0].is_procedure())));
    prim!("thunk?", 1, 0, false, |a| Ok(Value::bool(arity(a[0]).is_some_and(|(req, _, _)| req == 0))));
    prim!("procedure-name", 1, 0, false, |a| Ok(procedure_name(a[0])));
    prim!("procedure-property", 2, 0, false, |a| Ok(procedure_property(a[0], a[1])));
    prim!("set-procedure-property!", 3, 0, false, |a| {
        set_procedure_property(a[0], a[1], a[2])?;
        Ok(Value::UNSPECIFIED)
    });
    prim!("procedure-properties", 1, 0, false, |a| Ok(procedure_props(a[0]).unwrap_or(Value::NIL)));
    prim!("set-procedure-properties!", 2, 0, false, |a| {
        set_procedure_props(a[0], a[1]);
        Ok(Value::UNSPECIFIED)
    });
    prim!("procedure-documentation", 1, 0, false, |a| Ok(procedure_property(a[0], sym!("documentation"))));
    prim!("procedure-source", 1, 0, false, |_| Ok(Value::FALSE));
    prim!("procedure-minimum-arity", 1, 0, false, |a| {
        Ok(match arity(a[0]) {
            Some((req, opt, rest)) => Value::list(&[Value::int(req), Value::int(opt), Value::bool(rest)]),
            None => Value::FALSE,
        })
    });
    prim!("make-procedure-with-setter", 2, 0, false, |a| Ok(make_procedure_with_setter(a[0], a[1])));
    prim!("procedure-with-setter?", 1, 0, false, |a| Ok(Value::bool(a[0].downcast::<ProcedureWithSetter>().is_some())));
    prim!("procedure", 1, 0, false, |a| match a[0].downcast::<ProcedureWithSetter>() {
        Some(pws) => Ok(pws.procedure),
        None => error::wrong_type("procedure", 1, a[0]),
    });
    prim!("setter", 1, 0, false, |a| {
        if let Some(pws) = a[0].downcast::<ProcedureWithSetter>() {
            return Ok(pws.setter);
        }
        if let Some(setter) = crate::goops::accessor_setter(a[0]) {
            return Ok(setter);
        }
        let name = match a[0].get::<Primitive>() {
            Some(p) => match p.name {
                "car" => "set-car!",
                "cdr" => "set-cdr!",
                "vector-ref" => "vector-set!",
                "string-ref" => "string-set!",
                "hash-ref" => "hash-set!",
                "hashq-ref" => "hashq-set!",
                "hashv-ref" => "hashv-set!",
                "variable-ref" => "variable-set!",
                "fluid-ref" => "fluid-set!",
                "object-property" => "set-object-property!",
                "procedure-property" => "set-procedure-property!",
                _ => return error::wrong_type_expecting("setter", 1, "procedure with setter", a[0]),
            },
            None => return error::wrong_type_expecting("setter", 1, "procedure with setter", a[0]),
        };
        Ok(module::core_ref(name))
    });
    prim!("%case-lambda", 0, 0, true, |a| Ok(Value::foreign(CaseLambda { clauses: a.to_vec() })));

    prim!("object-property", 2, 0, false, |a| Ok(object_property(a[0], a[1])));
    prim!("set-object-property!", 3, 0, false, |a| {
        set_object_property(a[0], a[1], a[2]);
        Ok(a[2])
    });
    prim!("object-properties", 1, 0, false, |a| {
        Ok(OBJECT_PROPERTIES.with(|props| props.borrow().get(&a[0]).copied().unwrap_or(Value::NIL)))
    });
    prim!("set-object-properties!", 2, 0, false, |a| {
        OBJECT_PROPERTIES.with(|props| props.borrow_mut().insert(a[0], a[1]));
        Ok(a[1])
    });
    prim!("make-object-property", 0, 0, false, |_| {
        let table: &'static RefCell<FxHashMap<Value, Value>> = crate::heap::alloc(RefCell::new(FxHashMap::default()));
        let getter = native("object-property-getter", move |a| match a {
            [obj] => Ok(table.borrow().get(obj).copied().unwrap_or(Value::FALSE)),
            _ => error::misc("object-property", "expected one argument", &[]),
        });
        let setter = native("object-property-setter", move |a| match a {
            [obj, value] => {
                table.borrow_mut().insert(*obj, *value);
                Ok(*value)
            }
            _ => error::misc("object-property", "expected two arguments", &[]),
        });
        Ok(make_procedure_with_setter(getter, setter))
    });

    prim!("make-fluid", 0, 1, false, |a| { Ok(Value::foreign(Fluid { value: Cell::new(opt_arg(a, 0).unwrap_or(Value::FALSE)) })) });
    prim!("make-unbound-fluid", 0, 0, false, |_| Ok(Value::foreign(Fluid { value: Cell::new(Value::UNDEFINED) })));
    prim!("make-thread-local-fluid", 0, 1, false, |a| {
        Ok(Value::foreign(Fluid { value: Cell::new(opt_arg(a, 0).unwrap_or(Value::FALSE)) }))
    });
    prim!("fluid?", 1, 0, false, |a| Ok(Value::bool(a[0].downcast::<Fluid>().is_some())));
    prim!("fluid-ref", 1, 0, false, |a| match a[0].downcast::<Fluid>() {
        Some(f) if !f.value.get().is_undefined() => Ok(f.value.get()),
        Some(_) => error::misc("fluid-ref", "unbound fluid: ~S", &[a[0]]),
        None => error::wrong_type_expecting("fluid-ref", 1, "fluid", a[0]),
    });
    prim!("fluid-set!", 2, 0, false, |a| match a[0].downcast::<Fluid>() {
        Some(f) => {
            f.value.set(a[1]);
            Ok(Value::UNSPECIFIED)
        }
        None => error::wrong_type_expecting("fluid-set!", 1, "fluid", a[0]),
    });
    prim!("fluid-bound?", 1, 0, false, |a| match a[0].downcast::<Fluid>() {
        Some(f) => Ok(Value::bool(!f.value.get().is_undefined())),
        None => error::wrong_type_expecting("fluid-bound?", 1, "fluid", a[0]),
    });
    // (with-fluids* fluids values thunk); also accepts parameters.
    prim!("with-fluids*", 3, 0, false, |a| {
        let mut cells: Vec<&Cell<Value>> = Vec::new();
        let mut values: Vec<Value> = Vec::new();
        for (target, value) in a[0].iter().zip(a[1].iter()) {
            if let Some(f) = target.downcast::<Fluid>() {
                cells.push(&f.value);
                values.push(value);
            } else if let Some(p) = target.downcast::<Parameter>() {
                cells.push(&p.value);
                values.push(if p.converter.is_true() { apply(p.converter, &[value])? } else { value });
            } else {
                return error::wrong_type_expecting("with-fluids*", 1, "fluid", target);
            }
        }
        let thunk = a[2];
        with_dynamic_bindings(&cells, &values, || apply(thunk, &[]))
    });
    prim!("with-fluid*", 3, 0, false, |a| match a[0].downcast::<Fluid>() {
        Some(f) => {
            let thunk = a[2];
            with_dynamic_bindings(&[&f.value], &[a[1]], || apply(thunk, &[]))
        }
        None => error::wrong_type_expecting("with-fluid*", 1, "fluid", a[0]),
    });
    prim!("make-parameter", 1, 1, false, |a| {
        let converter = opt_arg(a, 1).unwrap_or(Value::FALSE);
        let value = if converter.is_true() { apply(converter, &[a[0]])? } else { a[0] };
        Ok(Value::foreign(Parameter { value: Cell::new(value), converter }))
    });
    prim!("parameter?", 1, 0, false, |a| Ok(Value::bool(a[0].downcast::<Parameter>().is_some())));

    prim!("make-hook", 0, 1, false, |_| Ok(Value::foreign(Hook { procs: RefCell::new(Vec::new()) })));
    prim!("hook?", 1, 0, false, |a| Ok(Value::bool(a[0].downcast::<Hook>().is_some())));
    prim!("hook-empty?", 1, 0, false, |a| match a[0].downcast::<Hook>() {
        Some(h) => Ok(Value::bool(h.procs.borrow().is_empty())),
        None => error::wrong_type("hook-empty?", 1, a[0]),
    });
    prim!("add-hook!", 2, 1, false, |a| match a[0].downcast::<Hook>() {
        Some(h) => {
            let mut procs = h.procs.borrow_mut();
            procs.retain(|p| *p != a[1]);
            if opt_arg(a, 2).is_some_and(|v| v.is_true()) {
                procs.push(a[1]);
            } else {
                procs.insert(0, a[1]);
            }
            Ok(Value::UNSPECIFIED)
        }
        None => error::wrong_type("add-hook!", 1, a[0]),
    });
    prim!("remove-hook!", 2, 0, false, |a| match a[0].downcast::<Hook>() {
        Some(h) => {
            h.procs.borrow_mut().retain(|p| *p != a[1]);
            Ok(Value::UNSPECIFIED)
        }
        None => error::wrong_type("remove-hook!", 1, a[0]),
    });
    prim!("reset-hook!", 1, 0, false, |a| match a[0].downcast::<Hook>() {
        Some(h) => {
            h.procs.borrow_mut().clear();
            Ok(Value::UNSPECIFIED)
        }
        None => error::wrong_type("reset-hook!", 1, a[0]),
    });
    prim!("run-hook", 1, 0, true, |a| match a[0].downcast::<Hook>() {
        Some(h) => {
            let procs = h.procs.borrow().clone();
            for p in procs {
                apply(p, &a[1..])?;
            }
            Ok(Value::UNSPECIFIED)
        }
        None => error::wrong_type("run-hook", 1, a[0]),
    });
    prim!("hook->list", 1, 0, false, |a| match a[0].downcast::<Hook>() {
        Some(h) => Ok(Value::list(&h.procs.borrow())),
        None => error::wrong_type("hook->list", 1, a[0]),
    });

    prim!("eval", 1, 1, false, |a| match opt_arg(a, 1) {
        Some(m) if module::as_module(m).is_some() => eval::eval_in_module(a[0], m),
        Some(m) => error::wrong_type_expecting("eval", 2, "module", m),
        None => eval::eval_toplevel(a[0]),
    });
    prim!("primitive-eval", 1, 0, false, |a| eval::eval_toplevel(a[0]));
    prim!("eval-string", 1, 0, true, |a| {
        let text = string_arg("eval-string", 1, a[0])?;
        match a.get(1).copied().filter(|m| module::as_module(*m).is_some()) {
            Some(m) => module::with_current_module(m, || eval::eval_str(&text)),
            None => eval::eval_str(&text),
        }
    });
    prim!("load", 1, 0, true, |a| eval::load_file(&string_arg("load", 1, a[0])?));
    prim!("primitive-load", 1, 0, false, |a| eval::load_file(&string_arg("primitive-load", 1, a[0])?));
    prim!("primitive-load-path", 1, 1, false, |a| {
        let name = string_arg("primitive-load-path", 1, a[0])?;
        match eval::search_load_path(&name) {
            Some(path) => eval::load_file(&path),
            None => error::misc("primitive-load-path", "Unable to find file ~S in load path", &[a[0]]),
        }
    });
    prim!("load-from-path", 1, 0, false, |a| {
        let name = string_arg("load-from-path", 1, a[0])?;
        match eval::search_load_path(&name) {
            Some(path) => eval::load_file(&path),
            None => error::misc("load-from-path", "Unable to find file ~S in load path", &[a[0]]),
        }
    });
    prim!("%search-load-path", 1, 0, false, |a| {
        let name = string_arg("%search-load-path", 1, a[0])?;
        Ok(eval::search_load_path(&name).map_or(Value::FALSE, |p| Value::str(&p)))
    });
    prim!("search-path", 2, 1, false, |a| {
        let name = string_arg("search-path", 2, a[1])?;
        for dir in a[0].iter() {
            let Some(dir) = dir.as_string() else { continue };
            let candidate = std::path::Path::new(&dir).join(&name);
            if candidate.is_file() {
                return Ok(Value::str(&candidate.to_string_lossy()));
            }
        }
        Ok(Value::FALSE)
    });
    prim!("current-filename", 0, 0, false, |_| Ok(eval::current_load_file()));
    prim!("current-load-port", 0, 0, false, |_| Ok(Value::FALSE));

    prim!("%define-module", 1, 0, false, |a| define_module(a[0]));
    prim!("%use-modules", 2, 0, false, |a| {
        // Imports go to the module that is current when the form runs.
        let m = module::current_module();
        for spec in a[1].iter() {
            module_spec(m, spec)?;
        }
        Ok(Value::UNSPECIFIED)
    });
    prim!("%export", 2, 0, false, |a| {
        export_names(module::current_module(), a[1], false)?;
        Ok(Value::UNSPECIFIED)
    });
    prim!("%re-export", 2, 0, false, |a| {
        export_names(module::current_module(), a[1], true)?;
        Ok(Value::UNSPECIFIED)
    });
    prim!("%module-ref", 3, 0, false, |a| {
        let m = module::resolve_module(a[0])?;
        let scope = if a[2].is_true() {
            let iface = module::public_interface(m);
            if iface.is_true() { iface } else { m }
        } else {
            m
        };
        match module::module_ref(scope, a[1]).or_else(|| module::module_ref(m, a[1])) {
            Some(v) => Ok(v),
            None => error::unbound_variable(a[1]),
        }
    });

    prim!("exit", 0, 1, false, |a| {
        port::flush_all();
        error::throw(sym!("quit"), Value::list(a))
    });
    prim!("quit", 0, 1, false, |a| {
        port::flush_all();
        error::throw(sym!("quit"), Value::list(a))
    });
    prim!("primitive-exit", 0, 1, false, |a| {
        port::flush_all();
        std::process::exit(a.first().and_then(|v| v.as_fixnum()).unwrap_or(0) as i32)
    });
    prim!("primitive-_exit", 0, 1, false, |a| {
        port::flush_all();
        std::process::exit(a.first().and_then(|v| v.as_fixnum()).unwrap_or(0) as i32)
    });

    // Guile's equivalence predicates take any number of arguments and
    // compare neighbours.
    prim!("eq?", 0, 2, true, |a| Ok(Value::bool(a.windows(2).all(|w| w[0] == w[1]))));
    prim!("eqv?", 0, 2, true, |a| Ok(Value::bool(a.windows(2).all(|w| eqv(w[0], w[1])))));
    prim!("equal?", 0, 2, true, |a| {
        Ok(Value::bool(a.windows(2).all(|w| equal(w[0], w[1]) || crate::goops::equal_fallback(w[0], w[1]))))
    });
    prim!("not", 1, 0, false, |a| Ok(Value::bool(a[0].is_false())));
    prim!("boolean?", 1, 0, false, |a| Ok(Value::bool(a[0] == Value::TRUE || a[0] == Value::FALSE)));
    prim!("unspecified?", 1, 0, false, |a| Ok(Value::bool(a[0].is_unspecified())));
    prim!("identity", 1, 0, false, |a| Ok(a[0]));
    prim!("noop", 0, 0, true, |a| Ok(a.first().copied().unwrap_or(Value::FALSE)));
    prim!("gc", 0, 1, false, |_| Ok(Value::UNSPECIFIED));
    prim!("gc-stats", 0, 0, false, |_| {
        let allocated = Value::int(crate::heap::bytes_allocated() as i64);
        Ok(Value::list(&[
            Value::cons(sym!("gc-time-taken"), Value::fixnum(0)),
            Value::cons(sym!("heap-size"), allocated),
            Value::cons(sym!("heap-free-size"), Value::fixnum(0)),
            Value::cons(sym!("heap-total-allocated"), allocated),
            Value::cons(sym!("heap-allocated-since-gc"), Value::fixnum(0)),
            Value::cons(sym!("protected-objects"), Value::fixnum(0)),
            Value::cons(sym!("gc-times"), Value::fixnum(0)),
        ]))
    });
    prim!("object-address", 1, 0, false, |a| Ok(Value::int((a[0].bits() >> 3) as i64)));
    prim!("object->string", 1, 1, false, |a| match opt_arg(a, 1) {
        Some(printer_proc) => {
            let obj = a[0];
            Ok(Value::string(port::with_output_to_string(|| apply(printer_proc, &[obj]))?))
        }
        None => Ok(Value::string(printer::write_string(a[0]))),
    });
    prim!("read-hash-extend", 2, 0, false, |a| match a[0].as_char() {
        Some(c) => {
            crate::reader::read_hash_extend(c, a[1]);
            Ok(Value::UNSPECIFIED)
        }
        None => error::wrong_type("read-hash-extend", 1, a[0]),
    });
    prim!("source-properties", 1, 0, false, |a| {
        Ok(match crate::reader::source_location(a[0]) {
            Some(loc) => Value::list(&[
                Value::cons(sym!("filename"), loc.file),
                Value::cons(sym!("line"), Value::int(loc.line)),
                Value::cons(sym!("column"), Value::int(loc.column)),
            ]),
            None => Value::NIL,
        })
    });
    prim!("source-property", 2, 0, false, |a| {
        Ok(match crate::reader::source_location(a[0]) {
            Some(loc) => match a[1].symbol_name() {
                Some("filename") => loc.file,
                Some("line") => Value::int(loc.line),
                Some("column") => Value::int(loc.column),
                _ => Value::FALSE,
            },
            None => Value::FALSE,
        })
    });
    prim!("set-source-properties!", 2, 0, false, |_| Ok(Value::UNSPECIFIED));
    prim!("set-source-property!", 3, 0, false, |_| Ok(Value::UNSPECIFIED));
    prim!("supports-source-properties?", 1, 0, false, |a| Ok(Value::bool(crate::reader::supports_source_properties(a[0]))));
    prim!("gettext", 1, 2, false, |a| Ok(a[0]));
    prim!("ngettext", 3, 2, false, |a| Ok(if a[2].as_fixnum() == Some(1) { a[0] } else { a[1] }));
    prim!("textdomain", 0, 1, false, |_| Ok(Value::str("lilypond")));
    prim!("bindtextdomain", 1, 1, false, |_| Ok(Value::UNSPECIFIED));
    prim!("setlocale", 1, 1, false, |_| Ok(Value::str("C")));

    module::defvar("*unspecified*", Value::UNSPECIFIED);
    module::defvar("%escape", sym!("%escape"));
}
