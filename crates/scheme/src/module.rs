//! Guile-style first-class modules.
//!
//! A module maps symbols to variables.  Its *public interface* is a second
//! module holding the exported subset (sharing the variable objects); other
//! modules import by listing interfaces in their `uses`.

use std::cell::{Cell, RefCell};

use rustc_hash::FxHashMap;

use crate::error::{self, R};
use crate::value::{Object, PrimFn, Primitive, Value, Variable, intern};
use crate::{printer, sym};

pub struct Module {
    pub name: Cell<Value>,
    pub obarray: RefCell<FxHashMap<Value, Value>>,
    pub uses: RefCell<Vec<Value>>,
    /// The public interface, or `#f`.
    pub public: Cell<Value>,
    /// `directory`, `interface`, ...
    pub kind: Cell<Value>,
    pub submodules: Cell<Value>,
    /// Optional lazy binder `(lambda (module symbol define?) ...)`.
    pub binder: Cell<Value>,
    /// Insertion order of local definitions, for deterministic iteration.
    pub order: RefCell<Vec<Value>>,
    /// A bit for each symbol ever bound in `obarray` (`key_bit`), so that
    /// most lookups of a symbol that the module does not bind need not
    /// hash it: a module sees the bindings of the ten or so modules it
    /// uses, most of which bind a handful of names.
    keys: Cell<u64>,
    /// The procedures of `module-observe`, in the order they were added,
    /// called with the module when a binding of it is added or defined.
    observers: RefCell<Vec<Value>>,
}

#[inline]
fn key_bit(symbol: Value) -> u64 {
    1 << (symbol.bits().wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58)
}

impl Object for Module {
    fn type_name(&self) -> &'static str {
        "module"
    }
    fn print(&self, out: &mut String, _write: bool) {
        let kind = if self.kind.get() == sym!("interface") { "interface" } else { "directory" };
        out.push_str(&format!("#<{kind} {}>", printer::write_string(self.name.get())));
    }
}

thread_local! {
    /// The root of the module tree: the module named `()`.
    static ROOT: Cell<Option<Value>> = const { Cell::new(None) };
    static CURRENT: Cell<Option<Value>> = const { Cell::new(None) };
    static CORE: Cell<Option<Value>> = const { Cell::new(None) };
    static LOADER: Cell<Option<ModuleLoader>> = const { Cell::new(None) };
    /// The built-in bindings moved out of the core module into library
    /// modules (see [`relocate_library_bindings`]).
    static LIBRARY: RefCell<FxHashMap<Value, Value>> = RefCell::new(FxHashMap::default());
    static BUILTINS: Cell<Option<Value>> = const { Cell::new(None) };
}

/// The module in which the built-in macros and Rust code resolve names: it
/// sees the core bindings and the library ones, as the Guile modules that
/// define those macros and procedures see what they use.  It has no name
/// in the module tree, so Scheme code cannot reach it.
pub fn builtins_module() -> Value {
    BUILTINS.with(|b| match b.get() {
        Some(m) => m,
        None => {
            let m = make_module(Value::list(&[intern("%builtins")]), sym!("directory"));
            b.set(Some(m));
            m
        }
    })
}

/// Loads the source file that defines the module `name`; returns whether a
/// file was found.
pub type ModuleLoader = fn(name: Value) -> R<bool>;

pub fn set_module_loader(loader: ModuleLoader) {
    LOADER.with(|l| l.set(Some(loader)));
}

pub fn make_module(name: Value, kind: Value) -> Value {
    Value::foreign(Module {
        name: Cell::new(name),
        obarray: RefCell::new(FxHashMap::default()),
        uses: RefCell::new(Vec::new()),
        public: Cell::new(Value::FALSE),
        kind: Cell::new(kind),
        submodules: Cell::new(Value::FALSE),
        binder: Cell::new(Value::FALSE),
        order: RefCell::new(Vec::new()),
        keys: Cell::new(0),
        observers: RefCell::new(Vec::new()),
    })
}

pub fn as_module(v: Value) -> Option<&'static Module> {
    v.downcast::<Module>()
}

fn expect_module(subr: &str, pos: usize, v: Value) -> R<&'static Module> {
    match as_module(v) {
        Some(m) => Ok(m),
        None => error::wrong_type_expecting(subr, pos, "module", v),
    }
}

/// The `(guile)` module holding all built-in bindings.
pub fn core_module() -> Value {
    CORE.with(|c| match c.get() {
        Some(m) => m,
        None => {
            let name = Value::list(&[intern("guile")]);
            let m = make_module(name, sym!("directory"));
            // The core module is its own public interface.
            as_module(m).unwrap().public.set(m);
            register_module(name, m);
            c.set(Some(m));
            m
        }
    })
}

pub fn current_module() -> Value {
    CURRENT.with(|c| match c.get() {
        Some(m) => m,
        None => {
            let m = define_module(Value::list(&[intern("guile-user")]));
            c.set(Some(m));
            m
        }
    })
}

pub fn set_current_module(m: Value) -> Value {
    let old = current_module();
    CURRENT.with(|c| c.set(Some(m)));
    old
}

/// Runs `f` with `m` as the current module, restoring the previous one.
pub fn with_current_module<T>(m: Value, f: impl FnOnce() -> T) -> T {
    let old = set_current_module(m);
    let result = f();
    set_current_module(old);
    result
}

/// The root module, as returned by `(resolve-module '())`.  Named modules
/// hang off it through the `submodules` tables, as in Guile, so replacing
/// a table (`set-module-submodules!`) forgets the modules below it.
pub fn root_module() -> Value {
    ROOT.with(|r| match r.get() {
        Some(m) => m,
        None => {
            let m = make_module(Value::NIL, sym!("directory"));
            r.set(Some(m));
            m
        }
    })
}

fn submodule_table(m: Value) -> Value {
    let module = as_module(m).expect("module");
    if module.submodules.get().downcast::<crate::hashtable::HashTable>().is_none() {
        module.submodules.set(crate::hashtable::make_table());
    }
    module.submodules.get()
}

fn submodule(m: Value, name: Value) -> Option<Value> {
    let table = as_module(m)?.submodules.get();
    crate::hashtable::table_ref(table, name, crate::hashtable::Mode::Eq).filter(|v| as_module(*v).is_some())
}

/// The module registered under `name`, a list of symbols.
pub fn lookup_registered(name: Value) -> Option<Value> {
    let mut m = root_module();
    let mut rest = name;
    while let Some(p) = rest.as_pair() {
        m = submodule(m, p.car())?;
        rest = p.cdr();
    }
    rest.is_nil().then_some(m)
}

/// Enters `m` into the module tree under `name`, creating the modules
/// above it as needed.
fn register_module(name: Value, m: Value) {
    let components: Vec<Value> = name.iter().collect();
    let Some((&last, parents)) = components.split_last() else { return };
    let mut parent = root_module();
    for (i, &component) in parents.iter().enumerate() {
        parent = match submodule(parent, component) {
            Some(next) => next,
            None => {
                let next = make_module(Value::list(&components[..=i]), sym!("directory"));
                crate::hashtable::table_set(submodule_table(parent), component, next, crate::hashtable::Mode::Eq);
                next
            }
        };
    }
    crate::hashtable::table_set(submodule_table(parent), last, m, crate::hashtable::Mode::Eq);
}

/// All modules in the tree below the root, ordered by name.
pub fn registered_modules() -> Vec<Value> {
    fn collect(m: Value, out: &mut Vec<(String, Value)>) {
        let Some(table) = as_module(m).and_then(|module| crate::hashtable::as_table(module.submodules.get())) else { return };
        for (_, child) in table.entries() {
            if let Some(module) = as_module(child) {
                out.push((printer::write_string(module.name.get()), child));
                collect(child, out);
            }
        }
    }
    let mut all = Vec::new();
    collect(root_module(), &mut all);
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all.into_iter().map(|(_, v)| v).collect()
}

pub fn unregister_module(name: Value) {
    let components: Vec<Value> = name.iter().collect();
    let Some((&last, parents)) = components.split_last() else { return };
    let Some(parent) = lookup_registered(Value::list(parents)) else { return };
    if let Some(table) = as_module(parent).and_then(|module| crate::hashtable::as_table(module.submodules.get())) {
        table.remove(last, crate::hashtable::Mode::Eq);
    }
}

/// Returns the module called `name`, creating an empty one if necessary.
/// Does not attempt to load anything.
pub fn define_module(name: Value) -> Value {
    if let Some(m) = lookup_registered(name) {
        return m;
    }
    let m = make_module(name, sym!("directory"));
    let iface = make_module(name, sym!("interface"));
    let module = as_module(m).unwrap();
    module.public.set(iface);
    module.uses.borrow_mut().push(core_module());
    register_module(name, m);
    m
}

/// Modules that are built in rather than loaded from a file: their
/// bindings are the built-ins `relocate_library_bindings` gives them.
fn is_builtin_module(name: Value) -> bool {
    let Some(first) = name.as_pair().and_then(|p| p.car().symbol_name()) else { return false };
    matches!(first, "ice-9" | "srfi" | "oop" | "rnrs" | "system" | "language" | "guile" | "scheme" | "texinfo" | "sxml")
}

/// Finds or loads the module called `name`.
pub fn resolve_module(name: Value) -> R<Value> {
    if let Some(m) = lookup_registered(name) {
        return Ok(m);
    }
    if is_builtin_module(name) {
        return Ok(define_module(name));
    }
    let found = match LOADER.with(Cell::get) {
        Some(loader) => loader(name)?,
        None => false,
    };
    match lookup_registered(name) {
        Some(m) => Ok(m),
        None if found => Ok(define_module(name)),
        None => error::misc("resolve-module", "no code for module ~S", &[name]),
    }
}

pub fn public_interface(m: Value) -> Value {
    as_module(m).map_or(Value::FALSE, |module| module.public.get())
}

pub fn resolve_interface(name: Value) -> R<Value> {
    let m = resolve_module(name)?;
    let iface = public_interface(m);
    Ok(if iface.is_false() { m } else { iface })
}

/// Variable bound directly in `m`.
pub fn module_local_variable(m: Value, symbol: Value) -> Option<Value> {
    local_variable(as_module(m)?, m, symbol)
}

/// `module_local_variable` of `m`, which is `module`.
#[inline]
fn local_variable(module: &Module, m: Value, symbol: Value) -> Option<Value> {
    if module.keys.get() & key_bit(symbol) != 0
        && let Some(&var) = module.obarray.borrow().get(&symbol)
    {
        return Some(var);
    }
    let binder = module.binder.get();
    if binder.is_true() {
        let var = crate::eval::apply(binder, &[m, symbol, Value::FALSE]).ok()?;
        if var.is::<Variable>() {
            return Some(var);
        }
    }
    None
}

/// Variable visible in `m`: local, imported, or built in.
pub fn module_variable(m: Value, symbol: Value) -> Option<Value> {
    let module = as_module(m)?;
    if let Some(var) = local_variable(module, m, symbol) {
        return Some(var);
    }
    // Later imports take precedence, as in Guile's duplicate handler `last`.
    // Indexed rather than iterated, since a binder may add imports.
    let mut i = module.uses.borrow().len();
    while i > 0 {
        i -= 1;
        let Some(used) = module.uses.borrow().get(i).copied() else { continue };
        if let Some(var) = module_local_variable(used, symbol) {
            return Some(var);
        }
    }
    // An interface holds just what its module exports.
    if module.kind.get() == sym!("interface") {
        return None;
    }
    let core = core_module();
    if m != core
        && let Some(var) = module_local_variable(core, symbol)
    {
        return Some(var);
    }
    if m == builtins_module() { LIBRARY.with(|l| l.borrow().get(&symbol).copied()) } else { None }
}

/// Moves the built-in bindings that Guile keeps out of `(guile)` into the
/// library modules that export them (`module_data`), and adds to those
/// modules the core bindings they re-export, so that a module sees them
/// only once it imports them, as in Guile.
pub fn relocate_library_bindings() {
    let core = as_module(core_module()).expect("core module");
    for library in crate::module_data::LIBRARY_MODULES {
        let name = Value::list(&library.name.split(' ').map(intern).collect::<Vec<_>>());
        let m = define_module(name);
        let iface = public_interface(m);
        for &binding in library.moved {
            let symbol = intern(binding);
            let var = match core.obarray.borrow_mut().remove(&symbol) {
                Some(var) => {
                    LIBRARY.with(|l| l.borrow_mut().insert(symbol, var));
                    var
                }
                // Moved already for an earlier module, or not built in.
                None => match LIBRARY.with(|l| l.borrow().get(&symbol).copied()) {
                    Some(var) => var,
                    None => continue,
                },
            };
            module_add(m, symbol, var);
            module_add(iface, symbol, var);
        }
        for &binding in library.reexported {
            let symbol = intern(binding);
            if let Some(var) = module_local_variable(core_module(), symbol) {
                module_add(m, symbol, var);
                module_add(iface, symbol, var);
            }
        }
    }
    core.order.borrow_mut().retain(|s| core.obarray.borrow().contains_key(s));
}

pub fn module_ensure_local_variable(m: Value, symbol: Value) -> Value {
    let module = as_module(m).expect("module");
    if let Some(&var) = module.obarray.borrow().get(&symbol) {
        return var;
    }
    let var = Value::variable(Value::UNDEFINED);
    module_add(m, symbol, var);
    var
}

/// Binds `symbol` to an existing variable object.
pub fn module_add(m: Value, symbol: Value, var: Value) {
    let module = as_module(m).expect("module");
    module.keys.set(module.keys.get() | key_bit(symbol));
    if module.obarray.borrow_mut().insert(symbol, var).is_none() {
        module.order.borrow_mut().push(symbol);
    }
}

pub fn module_define(m: Value, symbol: Value, value: Value) {
    let var = module_ensure_local_variable(m, symbol);
    var.get::<Variable>().unwrap().value.set(value);
}

/// Defines `symbol` as Guile's `scm_module_define` does, for top-level
/// `define` and LilyPond's assignments: through `module-make-local-var!`,
/// which tells the observers before the value is set.
pub fn module_define_observed(m: Value, symbol: Value, value: Value) -> R<()> {
    let var = module_ensure_local_variable(m, symbol);
    module_modified(m)?;
    var.get::<Variable>().unwrap().value.set(value);
    Ok(())
}

/// Guile's `module-modified`: calls the observers of `m`, the latest
/// first, as `module-call-observers` does.
pub fn module_modified(m: Value) -> R<()> {
    let Some(module) = as_module(m) else { return Ok(()) };
    if module.observers.borrow().is_empty() {
        return Ok(());
    }
    let observers: Vec<Value> = module.observers.borrow().iter().rev().copied().collect();
    for observer in observers {
        crate::eval::call1(observer, m)?;
    }
    Ok(())
}

pub fn module_ref(m: Value, symbol: Value) -> Option<Value> {
    let var = module_variable(m, symbol)?;
    let v = var.get::<Variable>()?.value.get();
    if v.is_undefined() { None } else { Some(v) }
}

/// Exports `symbol` (optionally under another name) from `m`.
/// Guile's `module-export!`, which makes the variable with
/// `module-ensure-local-variable!` (telling the observers if it is new).
pub fn module_export(m: Value, symbol: Value, as_name: Value) -> R<()> {
    let var = match module_local_variable(m, symbol) {
        Some(var) => var,
        None => {
            let var = module_ensure_local_variable(m, symbol);
            module_modified(m)?;
            var
        }
    };
    let iface = public_interface(m);
    if iface.is_true() && iface != m {
        module_add(iface, as_name, var);
    }
    Ok(())
}

/// Re-exports an imported binding.
pub fn module_re_export(m: Value, symbol: Value, as_name: Value) -> R<()> {
    let Some(var) = module_variable(m, symbol) else {
        return error::misc("re-export", "Undefined variable: ~S", &[symbol]);
    };
    let iface = public_interface(m);
    if iface.is_true() && iface != m {
        module_add(iface, as_name, var);
    }
    Ok(())
}

pub fn module_use(m: Value, iface: Value) {
    let module = as_module(m).expect("module");
    let mut uses = module.uses.borrow_mut();
    uses.retain(|&u| u != iface);
    uses.push(iface);
}

/// Local bindings in definition order.
pub fn module_bindings(m: Value) -> Vec<(Value, Value)> {
    let Some(module) = as_module(m) else { return Vec::new() };
    let obarray = module.obarray.borrow();
    module.order.borrow().iter().filter_map(|s| obarray.get(s).map(|v| (*s, *v))).collect()
}

/// Defines a primitive procedure in the core module.
pub fn defprim(name: &'static str, req: u16, opt: u16, rest: bool, func: PrimFn) -> Value {
    let prim = Value::alloc(Primitive { name, func, req, opt, rest, props: Cell::new(Value::NIL) });
    module_define(core_module(), intern(name), prim);
    prim
}

/// Defines a variable in the core module.
pub fn defvar(name: &str, value: Value) {
    module_define(core_module(), intern(name), value);
}

/// Value of a built-in binding, core or library; panics if it does not
/// exist.
pub fn core_ref(name: &str) -> Value {
    module_ref(builtins_module(), intern(name)).unwrap_or_else(|| panic!("core binding `{name}` is missing"))
}

/// Builds an interface exposing a subset of `iface`, optionally renamed.
pub fn custom_interface(iface: Value, select: Option<Vec<(Value, Value)>>, prefix: Option<&str>, hide: &[Value]) -> R<Value> {
    let source = as_module(iface).expect("module");
    let custom = make_module(source.name.get(), sym!("interface"));
    let rename = |name: Value| match prefix {
        Some(p) => intern(&format!("{p}{}", name.symbol_name().unwrap_or(""))),
        None => name,
    };
    match select {
        Some(pairs) => {
            for (orig, seen_as) in pairs {
                let Some(var) = module_local_variable(iface, orig) else {
                    return error::misc("resolve-interface", "no binding `~A' in module ~A", &[orig, source.name.get()]);
                };
                module_add(custom, rename(seen_as), var);
            }
        }
        None => {
            for (name, var) in module_bindings(iface) {
                if !hide.contains(&name) {
                    module_add(custom, rename(name), var);
                }
            }
        }
    }
    Ok(custom)
}

pub(crate) fn init() {
    use crate::prim;

    prim!("current-module", 0, 0, false, |_| Ok(current_module()));
    prim!("set-current-module", 1, 0, false, |a| {
        expect_module("set-current-module", 1, a[0])?;
        Ok(set_current_module(a[0]))
    });
    prim!("module?", 1, 0, false, |a| Ok(Value::bool(as_module(a[0]).is_some())));
    prim!("make-module", 0, 1, false, |_| Ok(make_module(Value::NIL, sym!("directory"))));
    prim!("resolve-module", 1, 0, true, |a| {
        // (resolve-module name [autoload version #:ensure bool])
        let ensure = a.len() < 2 || a[1..].iter().all(|v| v.is_true());
        match lookup_registered(a[0]) {
            Some(m) => Ok(m),
            None if ensure => resolve_module(a[0]).or_else(|_| Ok(define_module(a[0]))),
            None => resolve_module(a[0]).or(Ok(Value::FALSE)),
        }
    });
    prim!("resolve-interface", 1, 0, true, |a| resolve_interface(a[0]));
    prim!("module-public-interface", 1, 0, false, |a| Ok(public_interface(a[0])));
    prim!("set-module-public-interface!", 2, 0, false, |a| {
        expect_module("set-module-public-interface!", 1, a[0])?.public.set(a[1]);
        Ok(Value::UNSPECIFIED)
    });
    // Makes every binding public: the module becomes its own interface.
    prim!("module-export-all!", 1, 0, false, |a| {
        expect_module("module-export-all!", 1, a[0])?.public.set(a[0]);
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-name", 1, 0, false, |a| Ok(expect_module("module-name", 1, a[0])?.name.get()));
    prim!("set-module-name!", 2, 0, false, |a| {
        expect_module("set-module-name!", 1, a[0])?.name.set(a[1]);
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-kind", 1, 0, false, |a| Ok(expect_module("module-kind", 1, a[0])?.kind.get()));
    prim!("module-uses", 1, 0, false, |a| Ok(Value::list(&expect_module("module-uses", 1, a[0])?.uses.borrow())));
    prim!("module-use!", 2, 0, false, |a| {
        expect_module("module-use!", 1, a[0])?;
        expect_module("module-use!", 2, a[1])?;
        module_use(a[0], a[1]);
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-use-interfaces!", 2, 0, false, |a| {
        expect_module("module-use-interfaces!", 1, a[0])?;
        for iface in a[1].iter() {
            module_use(a[0], iface);
        }
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-binder", 1, 0, false, |a| Ok(expect_module("module-binder", 1, a[0])?.binder.get()));
    prim!("set-module-binder!", 2, 0, false, |a| {
        expect_module("set-module-binder!", 1, a[0])?.binder.set(a[1]);
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-submodules", 1, 0, false, |a| {
        expect_module("module-submodules", 1, a[0])?;
        Ok(submodule_table(a[0]))
    });
    prim!("set-module-submodules!", 2, 0, false, |a| {
        expect_module("set-module-submodules!", 1, a[0])?.submodules.set(a[1]);
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-variable", 2, 0, false, |a| {
        expect_module("module-variable", 1, a[0])?;
        Ok(module_variable(a[0], a[1]).unwrap_or(Value::FALSE))
    });
    prim!("module-local-variable", 2, 0, false, |a| {
        expect_module("module-local-variable", 1, a[0])?;
        Ok(module_local_variable(a[0], a[1]).unwrap_or(Value::FALSE))
    });
    // Guile's module-make-local-var! tells the observers whether or not
    // the variable is new; module-ensure-local-variable! only when it is.
    prim!("module-make-local-var!", 2, 0, false, |a| {
        expect_module("module-make-local-var!", 1, a[0])?;
        let var = module_ensure_local_variable(a[0], a[1]);
        module_modified(a[0])?;
        Ok(var)
    });
    prim!("module-ensure-local-variable!", 2, 0, false, |a| {
        expect_module("module-ensure-local-variable!", 1, a[0])?;
        if let Some(var) = module_local_variable(a[0], a[1]) {
            return Ok(var);
        }
        let var = module_ensure_local_variable(a[0], a[1]);
        module_modified(a[0])?;
        Ok(var)
    });
    prim!("module-add!", 3, 0, false, |a| {
        expect_module("module-add!", 1, a[0])?;
        module_add(a[0], a[1], a[2]);
        module_modified(a[0])?;
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-remove!", 2, 0, false, |a| {
        let m = expect_module("module-remove!", 1, a[0])?;
        m.order.borrow_mut().retain(|&s| s != a[1]);
        let removed = m.obarray.borrow_mut().remove(&a[1]).is_some();
        module_modified(a[0])?;
        Ok(Value::bool(removed))
    });
    prim!("module-clear!", 1, 0, false, |a| {
        let m = expect_module("module-clear!", 1, a[0])?;
        m.obarray.borrow_mut().clear();
        m.order.borrow_mut().clear();
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-define!", 3, 0, false, |a| {
        expect_module("module-define!", 1, a[0])?;
        module_define(a[0], a[1], a[2]);
        module_modified(a[0])?;
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-set!", 3, 0, false, |a| {
        expect_module("module-set!", 1, a[0])?;
        match module_variable(a[0], a[1]) {
            Some(var) => {
                var.get::<Variable>().unwrap().value.set(a[2]);
                Ok(Value::UNSPECIFIED)
            }
            None => error::unbound_variable(a[1]),
        }
    });
    prim!("module-ref", 2, 1, false, |a| {
        expect_module("module-ref", 1, a[0])?;
        match (module_ref(a[0], a[1]), a.get(2)) {
            (Some(v), _) => Ok(v),
            (None, Some(&default)) => Ok(default),
            // Guile's module-ref is Scheme code calling `error`.
            (None, None) => error::misc("", "No variable named ~S ~S ~S", &[a[1], crate::sym!("in"), a[0]]),
        }
    });
    prim!("module-defined?", 2, 0, false, |a| {
        expect_module("module-defined?", 1, a[0])?;
        Ok(Value::bool(module_ref(a[0], a[1]).is_some()))
    });
    prim!("module-bound?", 2, 0, false, |a| {
        expect_module("module-bound?", 1, a[0])?;
        Ok(Value::bool(module_ref(a[0], a[1]).is_some()))
    });
    prim!("module-locally-bound?", 2, 0, false, |a| {
        expect_module("module-locally-bound?", 1, a[0])?;
        let bound =
            module_local_variable(a[0], a[1]).and_then(|var| var.get::<Variable>()).is_some_and(|var| !var.value.get().is_undefined());
        Ok(Value::bool(bound))
    });
    prim!("module-symbol-binding", 2, 1, false, |a| {
        expect_module("module-symbol-binding", 1, a[0])?;
        match (module_ref(a[0], a[1]), a.get(2)) {
            (Some(v), _) => Ok(v),
            (None, Some(&default)) => Ok(default),
            (None, None) => error::unbound_variable(a[1]),
        }
    });
    prim!("module-export!", 2, 0, false, |a| {
        expect_module("module-export!", 1, a[0])?;
        for name in a[1].iter() {
            match name.as_pair() {
                Some(p) => module_export(a[0], p.car(), p.cdr())?,
                None => module_export(a[0], name, name)?,
            }
        }
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-re-export!", 2, 0, false, |a| {
        expect_module("module-re-export!", 1, a[0])?;
        for name in a[1].iter() {
            match name.as_pair() {
                Some(p) => module_re_export(a[0], p.car(), p.cdr())?,
                None => module_re_export(a[0], name, name)?,
            }
        }
        Ok(Value::UNSPECIFIED)
    });
    // (module-map proc module) and (module-for-each proc module) visit
    // (symbol variable) pairs of local bindings.
    prim!("module-map", 2, 0, false, |a| {
        expect_module("module-map", 2, a[1])?;
        let mut out = Vec::new();
        for (name, var) in module_bindings(a[1]) {
            out.push(crate::eval::apply(a[0], &[name, var])?);
        }
        Ok(Value::list(&out))
    });
    prim!("module-for-each", 2, 0, false, |a| {
        expect_module("module-for-each", 2, a[1])?;
        for (name, var) in module_bindings(a[1]) {
            crate::eval::apply(a[0], &[name, var])?;
        }
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-obarray", 1, 0, false, |a| {
        expect_module("module-obarray", 1, a[0])?;
        let table = crate::hashtable::make_table();
        for (name, var) in module_bindings(a[0]) {
            crate::hashtable::table_set(table, name, var, crate::hashtable::Mode::Eq);
        }
        Ok(table)
    });
    prim!("variable?", 1, 0, false, |a| Ok(Value::bool(a[0].is::<Variable>())));
    prim!("make-variable", 1, 0, false, |a| Ok(Value::variable(a[0])));
    prim!("make-undefined-variable", 0, 0, false, |_| Ok(Value::variable(Value::UNDEFINED)));
    prim!("variable-ref", 1, 0, false, |a| match a[0].get::<Variable>() {
        Some(var) if !var.value.get().is_undefined() => Ok(var.value.get()),
        Some(_) => error::misc("variable-ref", "Unbound variable: ~S", &[a[0]]),
        None => error::wrong_type("variable-ref", 1, a[0]),
    });
    prim!("variable-set!", 2, 0, false, |a| match a[0].get::<Variable>() {
        Some(var) => {
            var.value.set(a[1]);
            Ok(Value::UNSPECIFIED)
        }
        None => error::wrong_type("variable-set!", 1, a[0]),
    });
    prim!("variable-bound?", 1, 0, false, |a| match a[0].get::<Variable>() {
        Some(var) => Ok(Value::bool(!var.value.get().is_undefined())),
        None => error::wrong_type("variable-bound?", 1, a[0]),
    });
    prim!("variable-unset!", 1, 0, false, |a| match a[0].get::<Variable>() {
        Some(var) => {
            var.value.set(Value::UNDEFINED);
            Ok(Value::UNSPECIFIED)
        }
        None => error::wrong_type("variable-unset!", 1, a[0]),
    });
    prim!("defined?", 1, 1, false, |a| {
        let m = a.get(1).copied().unwrap_or_else(current_module);
        Ok(Value::bool(module_ref(m, a[0]).is_some()))
    });
    prim!("interaction-environment", 0, 0, false, |_| Ok(current_module()));
    prim!("the-root-module", 0, 0, false, |_| Ok(core_module()));
    prim!("the-scm-module", 0, 0, false, |_| Ok(core_module()));
    prim!("nested-ref-module", 2, 0, false, |a| Ok(lookup_registered(a[1]).unwrap_or(Value::FALSE)));
    // The token is `(module . procedure)`, as Guile's.
    prim!("module-observe", 2, 0, false, |a| {
        let m = expect_module("module-observe", 1, a[0])?;
        m.observers.borrow_mut().push(a[1]);
        Ok(Value::cons(a[0], a[1]))
    });
    prim!("module-unobserve", 1, 0, false, |a| {
        if let Some(p) = a[0].as_pair()
            && let Some(m) = as_module(p.car())
        {
            let mut observers = m.observers.borrow_mut();
            if let Some(i) = observers.iter().rposition(|&o| o == p.cdr()) {
                observers.remove(i);
            }
        }
        Ok(Value::UNSPECIFIED)
    });
    prim!("module-modified", 1, 0, false, |a| {
        module_modified(a[0])?;
        Ok(Value::UNSPECIFIED)
    });
}
