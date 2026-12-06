//! Modules used as scopes by the parser (lily/ly-module.cc).

use lilytub_scheme::value::Variable;
use lilytub_scheme::{Value, module, prim};

use crate::scm::{lily_module, type_error};
use crate::warn;

/// `ly_use_module`: makes the public bindings of `used` visible in `module`.
pub fn use_module(m: Value, used: Value) {
    let iface = module::public_interface(used);
    module::module_use(m, if iface.is_true() { iface } else { used });
}

/// `ly_make_module`: a fresh module that exports everything it defines
/// and sees the core and `(lily)` bindings.
pub fn make_module() -> Value {
    let m = module::make_module(Value::NIL, lilytub_scheme::sym!("directory"));
    // module-export-all!: the module is its own public interface.
    module::as_module(m).expect("module").public.set(m);
    use_module(m, module::core_module());
    use_module(m, lily_module());
    m
}

pub fn is_module(v: Value) -> bool {
    module::as_module(v).is_some()
}

/// `ly_reexport_module`: exports every binding of the module.
pub fn reexport_module(m: Value) {
    for (name, _) in module::module_bindings(m) {
        // The variables exist, so no observer is called.
        let _ = module::module_export(m, name, name);
    }
}

/// The bound variables of a module as an alist.
pub fn module_to_alist(m: Value) -> Value {
    let mut out = Vec::new();
    for (name, var) in module::module_bindings(m) {
        match var.get::<Variable>().map(|v| v.value.get()) {
            Some(value) if !value.is_undefined() => out.push(Value::cons(name, value)),
            _ => warn::programming_error("unbound variable in module", ""),
        }
    }
    // Upstream folds over the hash table, consing onto the front.
    out.reverse();
    Value::list(&out)
}

/// `ly_module_copy`: defines every bound variable of `src` in `dest`.
pub fn module_copy(dest: Value, src: Value) {
    for (name, var) in module::module_bindings(src) {
        if let Some(value) = var.get::<Variable>().map(|v| v.value.get())
            && !value.is_undefined()
        {
            module::module_define(dest, name, value);
        }
    }
}

/// Value of `name` if it is bound directly in `m`.
pub fn module_lookup(m: Value, name: Value) -> Option<Value> {
    let var = module::module_local_variable(m, name)?;
    let value = var.get::<Variable>()?.value.get();
    if value.is_undefined() { None } else { Some(value) }
}

pub(crate) fn init() {
    prim!("ly:module-copy", 2, 0, false, |a| {
        if !is_module(a[1]) {
            // SCM_VALIDATE_MODULE reports the C function name.
            return lilytub_scheme::error::wrong_type("ly_module_copy", 1, a[1]);
        }
        module_copy(a[0], a[1]);
        Ok(Value::UNSPECIFIED)
    });
    // The modules need not be related; the first binding found wins.
    prim!("ly:modules-lookup", 2, 1, false, |a| {
        for m in a[0].iter() {
            if !is_module(m) {
                return lilytub_scheme::error::wrong_type("module-variable", 1, m);
            }
            let value = module::module_variable(m, a[1]).and_then(|v| v.get::<Variable>()).map(|v| v.value.get());
            if let Some(value) = value.filter(|v| !v.is_undefined()) {
                return Ok(value);
            }
        }
        Ok(a.get(2).copied().filter(|v| !v.is_undefined()).unwrap_or(Value::FALSE))
    });
    prim!("ly:module->alist", 1, 0, false, |a| {
        if !is_module(a[0]) {
            return type_error("ly_module_2_alist", 1, a[0], "module");
        }
        Ok(module_to_alist(a[0]))
    });
}
