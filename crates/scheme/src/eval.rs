//! The evaluator.

use std::cell::{Cell, RefCell};
use std::mem::MaybeUninit;

use smallvec::SmallVec;

use crate::compile::{CaptureSrc, Compiler, GlobalRef, Lambda, Node, Scope, VarInfo};
use crate::error::{self, R};
use crate::syntax::{self, MacroKind, Special};
use crate::value::{Closure, Keyword, Primitive, Value, Variable};
use crate::{heap, module, port, reader};

pub type ArgVec = SmallVec<[Value; INLINE_ARGS]>;

/// Arguments that calls collect without allocating.
const INLINE_ARGS: usize = 8;

/// Maximum depth of non-tail procedure calls.
const MAX_DEPTH: usize = 180_000;

thread_local! {
    /// Active closure calls, innermost last.  Entries of calls that exited
    /// by a throw are left in place until the throw is caught, so that an
    /// uncaught error can still report where it came from.
    static CALLS: RefCell<Vec<&'static Lambda>> = const { RefCell::new(Vec::new()) };
    static APPLY_PRIM: Cell<Option<Value>> = const { Cell::new(None) };
}

pub(crate) fn set_apply_prim(v: Value) {
    APPLY_PRIM.with(|a| a.set(Some(v)));
}

/// Depth of the call stack, for [`unwind_calls`].
pub fn call_depth() -> usize {
    CALLS.with(|c| c.borrow().len())
}

/// Discards call records above `depth` after catching a throw.
pub fn unwind_calls(depth: usize) {
    CALLS.with(|c| c.borrow_mut().truncate(depth));
}

/// Names of the innermost active procedures, innermost first.
pub fn backtrace(limit: usize) -> Vec<String> {
    CALLS.with(|c| {
        c.borrow()
            .iter()
            .rev()
            .take(limit)
            .map(|l| {
                let name = l.name.get();
                let label = if name.is_true() { crate::printer::display_string(name) } else { "<anonymous>".to_owned() };
                match l.loc {
                    Some(loc) if loc.file.is_true() => {
                        format!("{label} ({}:{})", crate::printer::display_string(loc.file), loc.line + 1)
                    }
                    _ => label,
                }
            })
            .collect()
    })
}

struct Frame {
    slots: SmallVec<[Value; 16]>,
    captures: &'static [Value],
    tail: Option<(Value, ArgVec)>,
}

/// Truncates multiple values to the first one, as Guile does when they
/// reach a continuation that accepts a single value.
#[inline]
fn single(v: Value) -> Value {
    match v.get::<crate::value::Values>() {
        Some(vals) => vals.vals.first().copied().unwrap_or(Value::UNSPECIFIED),
        None => v,
    }
}

#[inline]
fn unbox(v: Value) -> Value {
    match v.get::<Variable>() {
        Some(var) => var.value.get(),
        None => v,
    }
}

#[inline]
fn set_box(cell: Value, v: Value) {
    if let Some(var) = cell.get::<Variable>() {
        var.value.set(v);
    }
}

#[cold]
fn unbound_local(var: &VarInfo) -> R {
    error::unbound_variable(syntax::strip(var.name))
}

#[cold]
fn global_slow(g: &GlobalRef) -> R {
    match module::module_variable(g.module, g.symbol) {
        Some(found) => {
            let var = found.get::<Variable>().expect("variable");
            g.cache.set(Some(var));
            let v = var.value.get();
            if v.is_undefined() { error::unbound_variable(g.symbol) } else { Ok(v) }
        }
        None => error::unbound_variable(g.symbol),
    }
}

#[inline]
fn global_get(g: &GlobalRef) -> R {
    if let Some(var) = g.cache.get() {
        let v = var.value.get();
        if !v.is_undefined() {
            return Ok(v);
        }
    }
    global_slow(g)
}

fn make_closure(l: &'static Lambda, f: &Frame) -> Value {
    let srcs = l.captures.get();
    let captures = heap::alloc_slice_with(srcs.len(), |k| match srcs[k] {
        CaptureSrc::Local(i) => f.slots[i as usize],
        CaptureSrc::Captured(i) => f.captures[i as usize],
    });
    Value::alloc(Closure::new(l, captures))
}

#[inline(always)]
fn variable_value(raw: Value, var: &VarInfo) -> R {
    let v = if var.boxed.get() { unbox(raw) } else { raw };
    if var.letrec && v.is_undefined() {
        return unbound_local(var);
    }
    Ok(v)
}

/// [`eval`] with constants and variable references handled in place,
/// which saves the call.
#[inline(always)]
fn eval_quick(n: &Node, f: &mut Frame) -> R {
    match *n {
        Node::Const(v) => Ok(v),
        Node::Local(var) => variable_value(f.slots[var.slot as usize], var),
        Node::Captured(i, var) => variable_value(f.captures[i as usize], var),
        Node::Global(g) => global_get(g),
        Node::If(..) | Node::Seq(_) | Node::And(_) | Node::Or(_) | Node::Call(..) => eval(n, f),
        _ => eval_other(n, f),
    }
}

fn eval(mut n: &Node, f: &mut Frame) -> R {
    // Expressions in tail position are evaluated by the loop.
    loop {
        return match *n {
            Node::Const(v) => Ok(v),
            Node::Local(var) => variable_value(f.slots[var.slot as usize], var),
            Node::Captured(i, var) => variable_value(f.captures[i as usize], var),
            Node::Global(g) => global_get(g),
            Node::If(test, then, otherwise) => {
                n = if eval_quick(test, f)?.is_true() { then } else { otherwise };
                continue;
            }
            Node::Seq(seq) => {
                let (last, init) = seq.split_last().expect("non-empty sequence");
                for n in init {
                    eval_quick(n, f)?;
                }
                n = last;
                continue;
            }
            Node::And(seq) => {
                let (last, init) = seq.split_last().expect("non-empty and");
                for n in init {
                    let v = eval_quick(n, f)?;
                    if v.is_false() {
                        return Ok(v);
                    }
                }
                n = last;
                continue;
            }
            Node::Or(seq) => {
                let (last, init) = seq.split_last().expect("non-empty or");
                for n in init {
                    let v = eval_quick(n, f)?;
                    if v.is_true() {
                        return Ok(v);
                    }
                }
                n = last;
                continue;
            }
            Node::Call(fnode, argnodes, tail) => {
                let fv = eval_quick(fnode, f)?;
                if argnodes.len() > INLINE_ARGS {
                    return call_many(fv, argnodes, tail, f);
                }
                // The arguments are collected in an array: the count is
                // known, which spares the bookkeeping of a `SmallVec`.
                let mut buf = [MaybeUninit::<Value>::uninit(); INLINE_ARGS];
                for (arg, a) in buf.iter_mut().zip(argnodes) {
                    arg.write(single(eval_quick(a, f)?));
                }
                // SAFETY: the loop initialised the first `argnodes.len()`
                // elements, which are no more than `INLINE_ARGS`.
                let args = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<Value>(), argnodes.len()) };
                call_values(fv, args, tail, f)
            }
            _ => eval_other(n, f),
        };
    }
}

/// Calls `fv` with the evaluated arguments of a [`Node::Call`].
#[inline(always)]
fn call_values(fv: Value, args: &[Value], tail: bool, f: &mut Frame) -> R {
    if let Some(p) = fv.get::<Primitive>() {
        if tail && args.len() >= 2 && APPLY_PRIM.with(Cell::get) == Some(fv) {
            return tail_apply(args, f);
        }
        check_arity(p, fv, args.len())?;
        return (p.func)(args);
    }
    if let Some(c) = fv.get::<Closure>() {
        if tail {
            return tail_call(fv, args, f);
        }
        return apply_closure(fv, c, args);
    }
    apply(fv, args)
}

/// Leaves a tail call of the closure `fv` to the caller's loop.  Kept out
/// of [`eval`] so that the argument vector is not in its frame.
#[inline(never)]
fn tail_call(fv: Value, args: &[Value], f: &mut Frame) -> R {
    f.tail = Some((fv, SmallVec::from_slice(args)));
    Ok(Value::TAILCALL)
}

/// A [`Node::Call`] with more than [`INLINE_ARGS`] arguments.
#[inline(never)]
fn call_many(fv: Value, argnodes: &[Node], tail: bool, f: &mut Frame) -> R {
    let mut args = ArgVec::new();
    for a in argnodes {
        args.push(single(eval_quick(a, f)?));
    }
    call_values(fv, &args, tail, f)
}

/// The nodes other than those [`eval`] handles itself: kept out of it so
/// that its frame stays small.
#[inline(never)]
fn eval_other(n: &Node, f: &mut Frame) -> R {
    match *n {
        Node::SetLocal(var, e) => {
            let v = single(eval_quick(e, f)?);
            if var.boxed.get() {
                set_box(f.slots[var.slot as usize], v);
            } else {
                f.slots[var.slot as usize] = v;
            }
            Ok(Value::UNSPECIFIED)
        }
        Node::SetCaptured(i, _, e) => {
            let v = single(eval_quick(e, f)?);
            set_box(f.captures[i as usize], v);
            Ok(Value::UNSPECIFIED)
        }
        Node::SetGlobal(g, e) => {
            let v = single(eval_quick(e, f)?);
            let var = match g.cache.get() {
                Some(var) => var,
                None => match module::module_variable(g.module, g.symbol) {
                    Some(found) => {
                        let var = found.get::<Variable>().expect("variable");
                        g.cache.set(Some(var));
                        var
                    }
                    None => return error::unbound_variable(g.symbol),
                },
            };
            var.value.set(v);
            Ok(Value::UNSPECIFIED)
        }
        Node::Bind(var, e) => {
            let v = single(eval_quick(e, f)?);
            f.slots[var.slot as usize] = if var.boxed.get() { Value::variable(v) } else { v };
            Ok(Value::UNSPECIFIED)
        }
        Node::Default(var, e) => {
            let raw = f.slots[var.slot as usize];
            let current = if var.boxed.get() { unbox(raw) } else { raw };
            if current.is_undefined() {
                let v = eval_quick(e, f)?;
                if var.boxed.get() {
                    set_box(f.slots[var.slot as usize], v);
                } else {
                    f.slots[var.slot as usize] = v;
                }
            }
            Ok(Value::UNSPECIFIED)
        }
        Node::BindRec(vars) => {
            for var in vars {
                f.slots[var.slot as usize] = if var.boxed.get() { Value::variable(Value::UNDEFINED) } else { Value::UNDEFINED };
            }
            Ok(Value::UNSPECIFIED)
        }
        Node::InitRec(var, e) => {
            let v = single(eval_quick(e, f)?);
            if var.boxed.get() {
                set_box(f.slots[var.slot as usize], v);
            } else {
                f.slots[var.slot as usize] = v;
            }
            Ok(Value::UNSPECIFIED)
        }
        Node::Define(g, e) => {
            let v = single(eval_quick(e, f)?);
            let var = module::module_ensure_local_variable(g.module, g.symbol);
            // As Guile's module-make-local-var!, before the value is set.
            module::module_modified(g.module)?;
            let var = var.get::<Variable>().expect("variable");
            var.value.set(v);
            g.cache.set(Some(var));
            if let Some(c) = v.get::<Closure>()
                && c.code.name.get().is_false()
            {
                c.code.name.set(g.symbol);
            }
            Ok(Value::UNSPECIFIED)
        }
        Node::Lambda(l) => Ok(make_closure(l, f)),
        Node::Const(_)
        | Node::Local(_)
        | Node::Captured(..)
        | Node::Global(_)
        | Node::If(..)
        | Node::Seq(_)
        | Node::And(_)
        | Node::Or(_)
        | Node::Call(..) => eval(n, f),
    }
}

/// `(apply f arg ... list)` in tail position.
#[inline(never)]
fn tail_apply(args: &[Value], f: &mut Frame) -> R {
    let (target, spread) = spread_apply_args(args)?;
    if target.is::<Closure>() {
        f.tail = Some((target, spread));
        return Ok(Value::TAILCALL);
    }
    apply(target, &spread)
}

/// Splits the arguments of `apply` into the procedure and its arguments.
pub(crate) fn spread_apply_args(args: &[Value]) -> R<(Value, ArgVec)> {
    let target = args[0];
    let mut out: ArgVec = SmallVec::from_slice(&args[1..args.len() - 1]);
    let last = args[args.len() - 1];
    let mut cur = last;
    while let Some(p) = cur.as_pair() {
        out.push(p.car());
        cur = p.cdr();
    }
    if !cur.is_nil() {
        return error::wrong_type("apply", args.len(), last);
    }
    Ok((target, out))
}

fn boxed_params(l: &'static Lambda) -> &'static [u32] {
    if let Some(b) = l.boxed_params.get() {
        return b;
    }
    let slots: Vec<u32> = l.params.iter().filter(|p| p.boxed.get()).map(|p| p.slot).collect();
    let b = heap::alloc_slice(&slots);
    l.boxed_params.set(Some(b));
    b
}

#[cold]
fn bind_complex(l: &'static Lambda, closure: Value, args: &[Value], slots: &mut [Value]) -> R<()> {
    let nreq = l.nreq as usize;
    if args.len() < nreq {
        return error::wrong_num_args(closure);
    }
    slots[..nreq].copy_from_slice(&args[..nreq]);
    let mut i = nreq;
    let mut taken = 0;
    while taken < l.nopt as usize && i < args.len() {
        if l.has_keys && args[i].is::<Keyword>() {
            break;
        }
        slots[nreq + taken] = args[i];
        taken += 1;
        i += 1;
    }
    if let Some(rest) = l.rest {
        slots[rest.slot as usize] = Value::list(&args[i..]);
    }
    if l.has_keys {
        let mut j = i;
        while j < args.len() {
            let kw = args[j];
            if !kw.is::<Keyword>() {
                if l.rest.is_some() {
                    j += 1;
                    continue;
                }
                return error::scm_error(crate::sym!("keyword-argument-error"), "", "Invalid keyword", Value::NIL, Value::list(&[kw]));
            }
            let Some(&value) = args.get(j + 1) else {
                return error::scm_error(
                    crate::sym!("keyword-argument-error"),
                    "",
                    "Keyword argument has no value",
                    Value::NIL,
                    Value::list(&[kw]),
                );
            };
            match l.keys.iter().find(|k| k.keyword == kw) {
                Some(k) => slots[k.var.slot as usize] = value,
                None if l.allow_other_keys => {}
                None => {
                    return error::scm_error(
                        crate::sym!("keyword-argument-error"),
                        "",
                        "Unrecognized keyword",
                        Value::NIL,
                        Value::list(&[kw]),
                    );
                }
            }
            j += 2;
        }
    } else if l.rest.is_none() && i < args.len() {
        return error::wrong_num_args(closure);
    }
    Ok(())
}

/// Fills the empty `slots` with the slots of a frame of `l`: `args`
/// first, then unbound values.
#[inline]
fn init_slots(slots: &mut SmallVec<[Value; 16]>, l: &Lambda, args: &[Value]) {
    let nslots = l.nslots.get() as usize;
    assert!(slots.is_empty() && args.len() <= nslots);
    if nslots > slots.capacity() {
        // Not `reserve_exact`: rounding up to a power of two keeps the
        // spilled frames in few allocator size classes, which takes
        // noticeably less memory.
        slots.reserve(nslots);
    }
    // SAFETY: the capacity covers `nslots`, and every slot below it is
    // written before the length is set.
    unsafe {
        let p = slots.as_mut_ptr();
        for (i, &a) in args.iter().enumerate() {
            p.add(i).write(a);
        }
        for i in args.len()..nslots {
            p.add(i).write(Value::UNDEFINED);
        }
        slots.set_len(nslots);
    }
}

/// Binds the arguments of a call of `c` to the (empty) `slots`.
#[inline]
fn bind_args(slots: &mut SmallVec<[Value; 16]>, closure: Value, c: &'static Closure, args: &[Value]) -> R<()> {
    let l = c.code;
    if l.is_simple() && l.rest.is_none() {
        if args.len() != l.nreq as usize {
            return error::wrong_num_args(closure);
        }
        init_slots(slots, l, args);
    } else if l.is_simple() {
        let nreq = l.nreq as usize;
        if args.len() < nreq {
            return error::wrong_num_args(closure);
        }
        init_slots(slots, l, &args[..nreq]);
        slots[l.rest.expect("rest parameter").slot as usize] = Value::list(&args[nreq..]);
    } else {
        init_slots(slots, l, &[]);
        bind_complex(l, closure, args, slots)?;
    }
    for &slot in boxed_params(l) {
        slots[slot as usize] = Value::variable(slots[slot as usize]);
    }
    Ok(())
}

#[cold]
fn stack_overflow() -> R {
    // Drop the records so that handlers have room to run.
    error::scm_error(crate::sym!("stack-overflow"), "", "Stack overflow", Value::NIL, Value::FALSE)
}

#[inline(never)]
fn apply_closure(mut closure: Value, mut c: &'static Closure, args: &[Value]) -> R {
    let depth = CALLS.with(|calls| {
        let mut calls = calls.borrow_mut();
        calls.push(c.code);
        calls.len()
    });
    if depth > MAX_DEPTH {
        return stack_overflow();
    }
    let mut frame = Frame { slots: SmallVec::new(), captures: c.captures(), tail: None };
    bind_args(&mut frame.slots, closure, c, args)?;
    loop {
        let body = c.code.body.get().expect("compiled body");
        let v = eval(body, &mut frame)?;
        if !v.is_tailcall() {
            CALLS.with(|calls| calls.borrow_mut().truncate(depth - 1));
            return Ok(v);
        }
        let (target, targs) = frame.tail.take().expect("pending tail call");
        match target.get::<Closure>() {
            Some(next) => {
                closure = target;
                c = next;
                CALLS.with(|calls| {
                    let mut calls = calls.borrow_mut();
                    calls.truncate(depth - 1);
                    calls.push(c.code);
                });
                // The slots are reused: closures copy what they capture.
                frame.slots.clear();
                frame.captures = c.captures();
                bind_args(&mut frame.slots, closure, c, &targs)?;
            }
            None => {
                CALLS.with(|calls| calls.borrow_mut().truncate(depth - 1));
                return apply(target, &targs);
            }
        }
    }
}

#[inline]
fn check_arity(p: &Primitive, this: Value, n: usize) -> R<()> {
    if n < p.req as usize || (!p.rest && n > (p.req + p.opt) as usize) { error::wrong_num_args(this) } else { Ok(()) }
}

/// Applies a procedure to arguments.
pub fn apply(f: Value, args: &[Value]) -> R {
    if let Some(p) = f.get::<Primitive>() {
        check_arity(p, f, args.len())?;
        return (p.func)(args);
    }
    if let Some(c) = f.get::<Closure>() {
        return apply_closure(f, c, args);
    }
    match f.as_object().and_then(|obj| obj.apply(f, args)) {
        Some(r) => r,
        None => error::wrong_type_to_apply(f),
    }
}

pub fn call0(f: Value) -> R {
    apply(f, &[])
}

pub fn call1(f: Value, a: Value) -> R {
    apply(f, &[a])
}

pub fn call2(f: Value, a: Value, b: Value) -> R {
    apply(f, &[a, b])
}

pub fn call3(f: Value, a: Value, b: Value, c: Value) -> R {
    apply(f, &[a, b, c])
}

fn run_lambda(l: &'static Lambda) -> R {
    let closure = Value::alloc(Closure::new(l, &[]));
    apply(closure, &[])
}

/// Evaluates a top-level form in the current module.
pub fn eval_toplevel(form: Value) -> R {
    let cc = Compiler { module: module::current_module(), site: std::cell::Cell::new(None) };
    let scope = Scope::new(None);
    let mut form = form;
    // Expand macros at the head so that `begin` can be spliced and each
    // definition takes effect before the next form is compiled.
    while let Some(p) = form.as_pair() {
        if !syntax::is_identifier(p.car()) {
            break;
        }
        let Some(mac) = cc.head_macro(&scope, p.car()) else { break };
        match (&mac.kind, mac.special) {
            (_, Special::Begin) => {
                let mut last = Value::UNSPECIFIED;
                for sub in p.cdr().iter() {
                    last = eval_toplevel(sub)?;
                }
                return Ok(last);
            }
            (MacroKind::Core(_), _) => break,
            _ => {
                let next = syntax::expand(&cc, mac, form)?;
                if let Some(loc) = reader::source_location(form) {
                    reader::set_source_location(next, loc);
                }
                form = next;
            }
        }
    }
    run_lambda(cc.compile_toplevel(form)?)
}

/// Evaluates `form` with `module` current, then restores the module.
pub fn eval_in_module(form: Value, module: Value) -> R {
    module::with_current_module(module, || eval_toplevel(form))
}

/// Evaluates every form read from `port`; returns the last value.
pub fn eval_port(port: &port::Port) -> R {
    let mut last = Value::UNSPECIFIED;
    loop {
        let form = reader::read(port)?;
        if form == Value::EOF {
            return Ok(last);
        }
        last = eval_toplevel(form)?;
    }
}

/// Evaluates all forms in `text` in the current module.
pub fn eval_str(text: &str) -> R {
    let p = port::open_input_string(text);
    eval_port(port::as_port(p).unwrap())
}

thread_local! {
    static LOAD_STACK: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

/// The file currently being loaded, or `#f`.
pub fn current_load_file() -> Value {
    LOAD_STACK.with(|s| s.borrow().last().copied().unwrap_or(Value::FALSE))
}

/// Files being loaded, innermost first.  After an error this still names
/// the files that were being loaded when it was raised.
pub fn load_stack() -> Vec<String> {
    LOAD_STACK.with(|s| s.borrow().iter().rev().filter_map(|v| v.as_string()).collect())
}

/// Loads a source file; the current module is restored afterwards.
pub fn load_file(path: &str) -> R {
    let p = port::open_input_file(path)?;
    let saved = module::current_module();
    LOAD_STACK.with(|s| s.borrow_mut().push(Value::str(path)));
    let result = eval_port(port::as_port(p).unwrap());
    module::set_current_module(saved);
    // Keep the entry while an error propagates, for error reports; a
    // handler that catches it restores the depth.
    if result.is_ok() {
        LOAD_STACK.with(|s| s.borrow_mut().pop());
    }
    result
}

/// Depth of the load stack, to restore after catching an error.
pub fn load_depth() -> usize {
    LOAD_STACK.with(|s| s.borrow().len())
}

pub fn unwind_loads(depth: usize) {
    LOAD_STACK.with(|s| s.borrow_mut().truncate(depth));
}

/// Directories searched for source files.
pub fn load_path() -> Vec<String> {
    module::module_ref(module::core_module(), crate::sym!("%load-path"))
        .map(|list| list.iter().filter_map(|v| v.as_string()).collect())
        .unwrap_or_default()
}

pub fn set_load_path(dirs: &[String]) {
    let list: Vec<Value> = dirs.iter().map(|d| Value::str(d)).collect();
    module::defvar("%load-path", Value::list(&list));
}

/// Finds `name` (with or without `.scm`) on the load path.
pub fn search_load_path(name: &str) -> Option<String> {
    let candidates = |base: &std::path::Path| {
        [base.to_path_buf(), base.with_file_name(format!("{}.scm", base.file_name()?.to_string_lossy()))].into_iter().find(|p| p.is_file())
    };
    let direct = std::path::Path::new(name);
    if direct.is_absolute() {
        return candidates(direct).map(|p| p.to_string_lossy().into_owned());
    }
    load_path().iter().find_map(|dir| candidates(&std::path::Path::new(dir).join(name))).map(|p| p.to_string_lossy().into_owned())
}

fn module_loader(name: Value) -> R<bool> {
    let parts: Vec<String> = name.iter().map(crate::printer::display_string).collect();
    let Some(path) = search_load_path(&parts.join("/")) else { return Ok(false) };
    // Give the file a fresh environment to start from.
    let saved = module::set_current_module(module::define_module(Value::list(&[crate::intern("guile-user")])));
    let result = load_file(&path);
    module::set_current_module(saved);
    result.map(|_| true)
}

pub(crate) fn init() {
    module::set_module_loader(module_loader);
    module::defvar("%load-path", Value::NIL);
    module::defvar("%load-extensions", Value::list(&[Value::str(".scm"), Value::str("")]));
}
