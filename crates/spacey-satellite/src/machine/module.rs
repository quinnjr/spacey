//! Modules (ES2015 15.2.1): Source Text Module Records, their linking and
//! evaluation, and module namespace exotic objects (9.4.6).
//!
//! A record is an object script never sees ([`ObjectKind::ModuleRecord`]),
//! kept in its realm's module map under the name the host loader resolved
//! it to. Its environment is a list of cells, one per binding the compiler
//! lists in [`CompiledModule::bindings`]; a named import's cell is the
//! exporting module's own, so imports are live. The compiler compiles a
//! module as two templates over that environment: one that creates the
//! top-level functions, run when the graph is linked, and one that runs
//! the module's statements.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;
use std::sync::Arc;

use crate::ast::{ExportEntry, ImportEntry, ImportName, Module};
use crate::compiler::{Compiler, FunctionTemplate, ModuleBindingKind};
use crate::machine::builtins::regexp::check_literals;
use crate::machine::code::Code;
use crate::machine::heap::{Gc, Trace, Tracer};
use crate::machine::host::HostClass;
use crate::machine::interp::{ScriptSource, VarCell, compile_error_message};
use crate::machine::object::{Object, ObjectKind};
use crate::machine::property::PropertyDescriptor;
use crate::machine::realm::mark_key;
use crate::machine::value::same_value;
use crate::machine::{Context, ErrorKind, JsResult, PropertyKey, ScriptOrigin, Value, WellKnown};
use crate::parser::Parser;
use crate::stack_budget::StackScope;

/// A module the host loader found: the name it resolved the request to,
/// which keys the realm's module map and is the referrer of the module's
/// own requests, and the module's source text.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::LoadedModule;
///
/// let m = LoadedModule { name: "lib/a.js".into(), source: "export let a = 1;".into() };
/// assert_eq!(m.name, "lib/a.js");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModule {
    /// The resolved name.
    pub name: String,
    /// The source text.
    pub source: String,
}

/// The host hook that resolves and loads a module (ES2015 15.2.1.17
/// HostResolveImportedModule): given the referrer's resolved name and the
/// module specifier, the module, or the message of the `TypeError` to
/// throw.
pub type ModuleLoader = Box<dyn FnMut(&str, &str) -> Result<LoadedModule, String>>;

/// A module parsed and compiled (see [`Context::compile_module_source`]).
struct CompiledParts {
    module: Module,
    bindings: Vec<(String, ModuleBindingKind)>,
    instantiation: Arc<FunctionTemplate>,
    body: Arc<FunctionTemplate>,
}

/// Where a module is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// Parsed; its requests not yet loaded.
    New,
    /// Its requests loaded, its environment not yet made.
    Loaded,
    /// Linked: imports resolved, functions made.
    Linked,
    /// Its body, or one of its requests', is running; or its body ran but
    /// a cycle it is part of has not finished.
    Evaluating,
    /// Evaluated, maybe with an error.
    Evaluated,
}

/// A Source Text Module Record (ES2015 15.2.1.16).
pub(crate) struct ModuleRecord {
    /// The resolved name.
    name: String,
    /// The source, for the locations of errors and function source text.
    script: Rc<ScriptSource>,
    /// The bindings of the environment (see [`CompiledModule::bindings`]).
    bindings: Vec<(String, ModuleBindingKind)>,
    /// Creates the top-level functions.
    instantiation: Arc<FunctionTemplate>,
    /// Runs the statements.
    body: Arc<FunctionTemplate>,
    /// `[[RequestedModules]]`.
    requests: Vec<String>,
    /// `[[ImportEntries]]`.
    imports: Vec<ImportEntry>,
    /// `[[LocalExportEntries]]`.
    local_exports: Vec<ExportEntry>,
    /// `[[IndirectExportEntries]]`.
    indirect_exports: Vec<ExportEntry>,
    /// `[[StarExportEntries]]`.
    star_exports: Vec<ExportEntry>,
    /// The record of each request, in the order of `requests`.
    requested: Vec<Gc<Object>>,
    /// The environment: one cell per binding, once linked.
    cells: Vec<Gc<VarCell>>,
    status: Status,
    /// The error evaluation threw, which evaluating again rethrows.
    error: Option<Value>,
    /// The namespace object, once made.
    namespace: Option<Gc<Object>>,
    /// The namespace's exports, sorted by code units, and their bindings.
    namespace_exports: Vec<(PropertyKey, Gc<VarCell>)>,
    /// The binding that holds the namespace object, which namespace
    /// imports and namespace re-exports resolve to (ES2020's
    /// `*namespace*` binding name).
    namespace_cell: Option<Gc<VarCell>>,
    /// Whether the namespace is being made, while its exports resolve.
    building_namespace: bool,
    /// `[[DFSIndex]]` (ES2020 16.2.1.5.2.1): the order evaluation reached
    /// the module in.
    dfs_index: usize,
    /// `[[DFSAncestorIndex]]`: the least index of a module still
    /// evaluating that the module's requests reach, which marks the
    /// cycle it is part of.
    dfs_ancestor: usize,
    /// The evaluation (see `Context::module_evaluations`) whose
    /// depth-first stack `dfs_index` and `dfs_ancestor` refer to.
    evaluation: u64,
}

impl ModuleRecord {
    /// The heap memory the record holds, roughly.
    pub(crate) fn heap_size(&self) -> usize {
        use std::mem::size_of;
        self.name.capacity()
            + self.bindings.capacity() * size_of::<(String, ModuleBindingKind)>()
            + self.cells.capacity() * size_of::<Gc<VarCell>>()
            + self.namespace_exports.capacity() * size_of::<(PropertyKey, Gc<VarCell>)>()
    }

    /// The index of the binding `name`.
    fn binding(&self, name: &str) -> Option<usize> {
        self.bindings.iter().position(|(n, _)| n == name)
    }

    /// The record `specifier` was resolved to.
    fn requested(&self, specifier: &str) -> Gc<Object> {
        let i = self
            .requests
            .iter()
            .position(|r| r == specifier)
            .expect("every specifier is a request");
        self.requested[i]
    }
}

impl Trace for ModuleRecord {
    fn trace(&self, tracer: &mut Tracer) {
        for &m in &self.requested {
            tracer.mark(m);
        }
        for &cell in &self.cells {
            tracer.mark(cell);
        }
        if let Some(error) = self.error {
            tracer.mark_value(error);
        }
        if let Some(namespace) = self.namespace {
            tracer.mark(namespace);
        }
        for &(key, cell) in &self.namespace_exports {
            mark_key(tracer, key);
            tracer.mark(cell);
        }
        if let Some(cell) = self.namespace_cell {
            tracer.mark(cell);
        }
    }
}

impl std::fmt::Debug for ModuleRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleRecord")
            .field("name", &self.name)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// Runs `f` on the record `m`.
fn with_record<R>(m: Gc<Object>, f: impl FnOnce(&ModuleRecord) -> R) -> R {
    let kind = m.kind();
    let ObjectKind::ModuleRecord(record) = &*kind else {
        unreachable!("a module record");
    };
    f(record)
}

/// Runs `f` on the record `m`, mutably.
fn with_record_mut<R>(m: Gc<Object>, f: impl FnOnce(&mut ModuleRecord) -> R) -> R {
    let mut kind = m.kind_mut();
    let ObjectKind::ModuleRecord(record) = &mut *kind else {
        unreachable!("a module record");
    };
    f(record)
}

/// What ResolveExport (ES2015 15.2.1.16.3) finds.
#[derive(Clone, Copy, PartialEq)]
enum Resolution {
    /// The binding, as its cell.
    Found(Gc<VarCell>),
    /// No binding (null).
    NotFound,
    /// Two `export *` give different bindings.
    Ambiguous,
}

/// The class of module namespace objects (ES2015 9.4.6): slot 0 holds the
/// module record.
static NAMESPACE: HostClass = HostClass {
    name: "Module",
    slot_count: 1,
    finalize: None,
    trace: None,
    get: Some(namespace_get),
    set: Some(namespace_set),
    delete: Some(namespace_delete),
    has: Some(namespace_has),
    own_keys: Some(namespace_own_keys),
    get_own: Some(namespace_get_own),
    define: Some(namespace_define),
    call: None,
    construct: None,
    get_prototype_of: None,
    set_prototype_of: None,
    is_extensible: None,
    prevent_extensions: None,
};

/// The binding of the export `key` of the namespace `ns`, if it has one.
fn namespace_binding(cx: &Context, ns: Gc<Object>, key: PropertyKey) -> Option<Gc<VarCell>> {
    if matches!(key, PropertyKey::Symbol(_)) {
        return None;
    }
    let m = cx.host_slot(ns, 0).as_object()?;
    with_record(m, |r| {
        r.namespace_exports
            .iter()
            .find(|(k, _)| *k == key)
            .map(|&(_, cell)| cell)
    })
}

/// The exports of the namespace `ns`, in order, each with its binding's
/// value (`Value::UNINITIALIZED` in its dead zone), read without running
/// script, for showing the namespace.
pub(crate) fn namespace_entries(cx: &Context, ns: Gc<Object>) -> Vec<(PropertyKey, Value)> {
    let Some(m) = cx.host_slot(ns, 0).as_object() else {
        return Vec::new();
    };
    with_record(m, |r| {
        r.namespace_exports
            .iter()
            .map(|&(key, cell)| (key, cell.get()))
            .collect()
    })
}

/// The value of an export's binding, or a `ReferenceError` in its dead
/// zone (ES2015 9.4.6.7 step 12).
fn binding_value(cx: &mut Context, cell: Gc<VarCell>, key: PropertyKey) -> JsResult<Value> {
    let v = cell.get();
    if v == Value::UNINITIALIZED {
        let name = match key {
            PropertyKey::Index(i) => i.to_string(),
            PropertyKey::String(s) => s.to_rust_string_lossy(),
            PropertyKey::Symbol(_) => String::new(),
        };
        let message = format!("Cannot access '{name}' before initialization");
        return Err(cx.throw_error(ErrorKind::Reference, &message));
    }
    Ok(v)
}

/// `[[Get]]` (ES2015 9.4.6.7).
fn namespace_get(
    cx: &mut Context,
    ns: Gc<Object>,
    key: PropertyKey,
    _receiver: Value,
) -> JsResult<Option<Value>> {
    if matches!(key, PropertyKey::Symbol(_)) {
        return Ok(None);
    }
    match namespace_binding(cx, ns, key) {
        Some(cell) => binding_value(cx, cell, key).map(Some),
        // No own property, and no prototype.
        None => Ok(None),
    }
}

/// `[[Set]]` (ES2015 9.4.6.8): always false.
fn namespace_set(
    _cx: &mut Context,
    _ns: Gc<Object>,
    _key: PropertyKey,
    _value: Value,
    _receiver: Value,
) -> JsResult<Option<bool>> {
    Ok(Some(false))
}

/// `[[Delete]]` (ES2015 9.4.6.10): false for an export.
fn namespace_delete(cx: &mut Context, ns: Gc<Object>, key: PropertyKey) -> JsResult<Option<bool>> {
    if matches!(key, PropertyKey::Symbol(_)) {
        return Ok(None);
    }
    Ok(Some(namespace_binding(cx, ns, key).is_none()))
}

/// `[[HasProperty]]` (ES2015 9.4.6.6).
fn namespace_has(cx: &mut Context, ns: Gc<Object>, key: PropertyKey) -> JsResult<Option<bool>> {
    if matches!(key, PropertyKey::Symbol(_)) {
        return Ok(None);
    }
    Ok(Some(namespace_binding(cx, ns, key).is_some()))
}

/// `[[OwnPropertyKeys]]` (ES2015 9.4.6.11): the exports, then the symbols.
fn namespace_own_keys(
    cx: &mut Context,
    ns: Gc<Object>,
    keys: &mut Vec<PropertyKey>,
) -> JsResult<()> {
    if let Some(m) = cx.host_slot(ns, 0).as_object() {
        with_record(m, |r| {
            keys.extend(r.namespace_exports.iter().map(|&(k, _)| k))
        });
    }
    Ok(())
}

/// `[[GetOwnProperty]]` (ES2015 9.4.6.5).
fn namespace_get_own(
    cx: &mut Context,
    ns: Gc<Object>,
    key: PropertyKey,
) -> JsResult<Option<PropertyDescriptor>> {
    let Some(cell) = namespace_binding(cx, ns, key) else {
        return Ok(None);
    };
    let value = binding_value(cx, cell, key)?;
    Ok(Some(PropertyDescriptor::data(value, true, true, false)))
}

/// `[[DefineOwnProperty]]`: accepts only a definition that changes
/// nothing (ES2020 10.4.6.6, which Test262 tests).
fn namespace_define(
    cx: &mut Context,
    ns: Gc<Object>,
    key: PropertyKey,
    desc: PropertyDescriptor,
) -> JsResult<Option<bool>> {
    if matches!(key, PropertyKey::Symbol(_)) {
        return Ok(None);
    }
    let Some(cell) = namespace_binding(cx, ns, key) else {
        return Ok(Some(false));
    };
    let current = binding_value(cx, cell, key)?;
    let unchanged = desc.configurable != Some(true)
        && desc.enumerable != Some(false)
        && !desc.is_accessor_descriptor()
        && desc.writable != Some(false)
        && desc.value.is_none_or(|v| same_value(v, current));
    Ok(Some(unchanged))
}

/// Compares two export names by their UTF-16 code units (ES2015 9.4.6.11:
/// the exports are a List ordered as if by `Array.prototype.sort` with no
/// comparator).
fn code_unit_order(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

impl Context {
    /// Sets the host hook that resolves and loads the modules a module
    /// imports (see [`ModuleLoader`]).
    pub(crate) fn set_module_loader(&mut self, loader: ModuleLoader) {
        self.module_loader = Some(loader);
    }

    /// Parses, links and evaluates `source` as the module named
    /// `origin.name`, loading the modules it imports through the module
    /// loader, and returns its namespace object. A module the realm already
    /// has under that name is not parsed again: it is evaluated if it has
    /// not been, or its evaluation error rethrown.
    pub(crate) fn evaluate_module(
        &mut self,
        source: &str,
        origin: &ScriptOrigin,
    ) -> JsResult<Gc<Object>> {
        let source = crate::lexer::source_text::encode_str(source);
        let entry = self.begin_entry();
        let linking = self.linking_modules;
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.evaluate_module_inner(&source, origin)
        }));
        // A panic may have left a link unfinished.
        self.linking_modules = linking;
        self.end_entry(entry, result)
    }

    /// [`Context::evaluate_module`] without the bookkeeping of an entry.
    fn evaluate_module_inner(
        &mut self,
        source: &str,
        origin: &ScriptOrigin,
    ) -> JsResult<Gc<Object>> {
        if self.interrupt.terminating {
            return Err(crate::machine::Thrown);
        }
        let _scope = StackScope::enter();
        self.enter_rust_call()?;
        let result = self.run_module(source, origin);
        self.leave_rust_call();
        result
    }

    /// Loads, links and evaluates the module, and makes its namespace.
    fn run_module(&mut self, source: &str, origin: &ScriptOrigin) -> JsResult<Gc<Object>> {
        // An interrupt handler may evaluate a module while a graph is being
        // loaded or linked; that graph's records are half made and only
        // the module map holds them, so another link must not see them, or
        // drop them from the map when it fails.
        if self.linking_modules {
            let message = "Cannot load a module while another module is being loaded";
            return Err(self.throw_error(ErrorKind::Type, message));
        }
        let existing = self.realm.module(origin.name);
        let m = match existing {
            Some(m) => m,
            None => self.parse_module_record(origin.name, origin.line, source)?,
        };
        self.link(m)?;
        self.evaluate_record(m)?;
        Ok(self.namespace(m))
    }

    /// Parses and compiles `source` as a module without running it, with
    /// every early error checked: `Ok(Err(message))` holds the message of
    /// the `SyntaxError`; `Err` is a termination.
    pub(crate) fn check_module_syntax(&mut self, source: &str) -> JsResult<Result<(), String>> {
        let source = crate::lexer::source_text::encode_str(source);
        let entry = self.begin_entry();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            if self.interrupt.terminating {
                return Err(crate::machine::Thrown);
            }
            let _scope = StackScope::enter();
            self.enter_rust_call()?;
            let compiled = self.compile_module_source(&source);
            self.leave_rust_call();
            compiled.map(|compiled| compiled.map(drop))
        }));
        self.end_entry(entry, result)
    }

    /// Parses and compiles the module `source`, and checks its regular
    /// expression literals: the parts of its record, or the message of the
    /// `SyntaxError` to throw; `Err` is a termination or an exception the
    /// check threw.
    fn compile_module_source(&mut self, source: &str) -> JsResult<Result<CompiledParts, String>> {
        let budget = self.vm.stack_budget;
        let compiled = {
            // As for scripts, parsing and compiling poll for interrupts;
            // they hold no heap values.
            let mut check = || self.poll_interrupt().is_ok();
            let mut parser = Parser::new(source);
            parser.set_stack_budget(budget);
            parser.set_interrupt_check(&mut check);
            let module = parser.parse_module();
            drop(parser);
            module.and_then(|module| {
                let mut compiler = Compiler::new();
                compiler.set_stack_budget(budget);
                compiler.set_interrupt_check(&mut check);
                compiler
                    .compile_module(&module)
                    .map(|compiled| (module, compiled))
            })
        };
        if self.interrupt.terminating {
            return Err(crate::machine::Thrown);
        }
        let (module, compiled) = match compiled {
            Ok(parts) => parts,
            Err(e) => return Ok(Err(compile_error_message(&e).to_owned())),
        };
        let instantiation = Arc::new(compiled.instantiation);
        let body = Arc::new(compiled.body);
        for template in [&instantiation, &body] {
            if let Err(message) = check_literals(self, template)? {
                return Ok(Err(message));
            }
        }
        Ok(Ok(CompiledParts {
            module,
            bindings: compiled.bindings,
            instantiation,
            body,
        }))
    }

    /// Parses and compiles a module, and adds its record to the realm's
    /// module map. A parse or early error throws a `SyntaxError`.
    fn parse_module_record(&mut self, name: &str, line: u32, source: &str) -> JsResult<Gc<Object>> {
        let origin = ScriptOrigin { name, line };
        let CompiledParts {
            module,
            bindings,
            instantiation,
            body,
        } = match self.compile_module_source(source)? {
            Ok(parts) => parts,
            Err(message) => return Err(self.throw_syntax_error_at(&message, &origin)),
        };
        let record = ModuleRecord {
            name: name.to_owned(),
            script: Rc::new(ScriptSource {
                name: name.to_owned(),
                line,
                text: source.into(),
            }),
            bindings,
            instantiation,
            body,
            requests: module.requests,
            imports: module.imports,
            local_exports: module.local_exports,
            indirect_exports: module.indirect_exports,
            star_exports: module.star_exports,
            requested: Vec::new(),
            cells: Vec::new(),
            status: Status::New,
            error: None,
            namespace: None,
            namespace_exports: Vec::new(),
            namespace_cell: None,
            building_namespace: false,
            dfs_index: 0,
            dfs_ancestor: 0,
            evaluation: 0,
        };
        let m = self.heap.alloc(Object::new(
            None,
            ObjectKind::ModuleRecord(Box::new(record)),
        ));
        self.realm.add_module(name, m);
        Ok(m)
    }

    /// Calls the module loader for `specifier` as `referrer` imports it.
    fn load(&mut self, referrer: &str, specifier: &str) -> JsResult<LoadedModule> {
        let Some(mut loader) = self.module_loader.take() else {
            let message = format!("Cannot load module '{specifier}': no module loader");
            return Err(self.throw_error(ErrorKind::Type, &message));
        };
        let loaded = loader(referrer, specifier);
        self.module_loader = Some(loader);
        loaded.map_err(|message| self.throw_error(ErrorKind::Type, &message))
    }

    /// Loads every module `m`'s graph holds that is not loaded yet; the
    /// records made go on `fresh`.
    fn load_graph(&mut self, m: Gc<Object>, fresh: &mut Vec<Gc<Object>>) -> JsResult<()> {
        let mut pending = vec![m];
        while let Some(m) = pending.pop() {
            if with_record(m, |r| r.status != Status::New) {
                continue;
            }
            fresh.push(m);
            let (name, requests) = with_record(m, |r| (r.name.clone(), r.requests.clone()));
            let mut requested = Vec::with_capacity(requests.len());
            for specifier in &requests {
                self.check_native_stack()?;
                let loaded = self.load(&name, specifier)?;
                let module = match self.realm.module(&loaded.name) {
                    Some(module) => module,
                    None => {
                        let source = crate::lexer::source_text::encode_str(&loaded.source);
                        self.parse_module_record(&loaded.name, 1, &source)?
                    }
                };
                requested.push(module);
                pending.push(module);
            }
            with_record_mut(m, |r| {
                r.requested = requested;
                r.status = Status::Loaded;
            });
        }
        Ok(())
    }

    /// Links `m`'s graph (ES2015 15.2.1.16.4 ModuleDeclarationInstantiation):
    /// loads it, makes the environments, resolves the imports and makes
    /// the top-level functions. On failure the records made are dropped
    /// from the module map.
    fn link(&mut self, m: Gc<Object>) -> JsResult<()> {
        let mut fresh = Vec::new();
        self.linking_modules = true;
        let linked = self.root_scope(|cx| {
            cx.root(Value::object(m));
            let linked = cx
                .load_graph(m, &mut fresh)
                .and_then(|()| cx.link_fresh(&fresh));
            if linked.is_err() {
                for &f in &fresh {
                    let name = with_record(f, |r| r.name.clone());
                    cx.realm.remove_module(&name);
                }
                // A module parsed but never loaded (its requests failed).
                if with_record(m, |r| r.status == Status::New) {
                    let name = with_record(m, |r| r.name.clone());
                    cx.realm.remove_module(&name);
                }
            }
            linked
        });
        self.linking_modules = false;
        linked
    }

    /// Links the loaded records `fresh`.
    fn link_fresh(&mut self, fresh: &[Gc<Object>]) -> JsResult<()> {
        // Every environment first, so imports can find their exporters'
        // bindings whatever the order.
        for &m in fresh {
            let kinds: Vec<ModuleBindingKind> =
                with_record(m, |r| r.bindings.iter().map(|&(_, kind)| kind).collect());
            let cells: Vec<Gc<VarCell>> = kinds
                .into_iter()
                .map(|kind| {
                    let initial = match kind {
                        ModuleBindingKind::Let | ModuleBindingKind::Const => Value::UNINITIALIZED,
                        _ => Value::UNDEFINED,
                    };
                    self.heap.alloc(VarCell::new(initial))
                })
                .collect();
            with_record_mut(m, |r| r.cells = cells);
        }
        for &m in fresh {
            self.resolve_imports(m)?;
        }
        for &m in fresh {
            let (template, cells, script) = with_record(m, |r| {
                (
                    Arc::clone(&r.instantiation),
                    r.cells.clone(),
                    Rc::clone(&r.script),
                )
            });
            let code = self.heap.alloc(Code::new(template, script));
            let closure = self.new_module_closure(code, &cells);
            self.call(Value::object(closure), Value::UNDEFINED, &[])?;
            with_record_mut(m, |r| r.status = Status::Linked);
        }
        Ok(())
    }

    /// ModuleDeclarationInstantiation steps 9-12 for `m`: checks its
    /// indirect exports and binds its imports.
    fn resolve_imports(&mut self, m: Gc<Object>) -> JsResult<()> {
        let (name, indirect, imports) = with_record(m, |r| {
            (
                r.name.clone(),
                r.indirect_exports.clone(),
                r.imports.clone(),
            )
        });
        for e in &indirect {
            let export_name = e
                .export_name
                .as_deref()
                .expect("an indirect export is named");
            let found = self.resolve_export(m, export_name, &mut Vec::new())?;
            if !matches!(found, Resolution::Found(_)) {
                return Err(self.unresolvable(&name, export_name, found));
            }
        }
        for import in &imports {
            let imported = with_record(m, |r| r.requested(&import.module_request));
            let index =
                with_record(m, |r| r.binding(&import.local_name)).expect("an import is a binding");
            match &import.import_name {
                ImportName::Namespace => {
                    let cell = self.namespace_cell(imported);
                    with_record_mut(m, |r| r.cells[index] = cell);
                }
                ImportName::Name(import_name) => {
                    let found = self.resolve_export(imported, import_name, &mut Vec::new())?;
                    let Resolution::Found(cell) = found else {
                        return Err(self.unresolvable(&name, import_name, found));
                    };
                    with_record_mut(m, |r| r.cells[index] = cell);
                }
            }
        }
        Ok(())
    }

    /// The `SyntaxError` for an import or export of `export_name` that
    /// resolves to nothing or ambiguously.
    fn unresolvable(
        &mut self,
        module: &str,
        export_name: &str,
        found: Resolution,
    ) -> crate::machine::Thrown {
        let message = if found == Resolution::Ambiguous {
            format!("The export '{export_name}' is ambiguous (in '{module}')")
        } else {
            format!(
                "The requested module does not provide an export named '{export_name}' (in '{module}')"
            )
        };
        self.throw_error(ErrorKind::Syntax, &message)
    }

    /// ResolveExport (ES2015 15.2.1.16.3, with the ES2020 form that
    /// returns null for a cycle and leaves the error to the caller).
    fn resolve_export(
        &mut self,
        m: Gc<Object>,
        export_name: &str,
        resolve_set: &mut Vec<(Gc<Object>, String)>,
    ) -> JsResult<Resolution> {
        self.check_native_stack()?;
        if resolve_set
            .iter()
            .any(|(seen, name)| *seen == m && name == export_name)
        {
            return Ok(Resolution::NotFound);
        }
        resolve_set.push((m, export_name.to_owned()));
        let local = with_record(m, |r| {
            r.local_exports
                .iter()
                .find(|e| e.export_name.as_deref() == Some(export_name))
                .and_then(|e| r.binding(e.local_name.as_deref()?))
                .map(|i| r.cells[i])
        });
        if let Some(cell) = local {
            return Ok(Resolution::Found(cell));
        }
        let indirect = with_record(m, |r| {
            r.indirect_exports
                .iter()
                .find(|e| e.export_name.as_deref() == Some(export_name))
                .map(|e| {
                    (
                        r.requested(e.module_request.as_deref().expect("a request")),
                        e.import_name.clone(),
                    )
                })
        });
        match indirect {
            Some((imported, Some(import_name))) => {
                return self.resolve_export(imported, &import_name, resolve_set);
            }
            Some((imported, None)) => return Ok(Resolution::Found(self.namespace_cell(imported))),
            None => {}
        }
        if export_name == "default" {
            return Ok(Resolution::NotFound);
        }
        let stars: Vec<Gc<Object>> = with_record(m, |r| {
            r.star_exports
                .iter()
                .map(|e| r.requested(e.module_request.as_deref().expect("a request")))
                .collect()
        });
        let mut star_resolution = Resolution::NotFound;
        for imported in stars {
            match self.resolve_export(imported, export_name, resolve_set)? {
                Resolution::Ambiguous => return Ok(Resolution::Ambiguous),
                Resolution::NotFound => {}
                found @ Resolution::Found(cell) => match star_resolution {
                    Resolution::NotFound => star_resolution = found,
                    Resolution::Found(other) if other != cell => {
                        return Ok(Resolution::Ambiguous);
                    }
                    _ => {}
                },
            }
        }
        Ok(star_resolution)
    }

    /// GetExportedNames (ES2015 15.2.1.16.2), without recursion, so a long
    /// chain of `export *` cannot overflow the native stack: the names of
    /// `m` and of every module its star exports reach, but `default` only
    /// from `m`. The order does not matter, as the namespace sorts them.
    fn exported_names(&mut self, m: Gc<Object>) -> Vec<String> {
        let mut names = Vec::new();
        let mut seen_names = HashSet::new();
        let mut seen = HashSet::from([m]);
        let mut pending = vec![m];
        while let Some(module) = pending.pop() {
            with_record(module, |r| {
                let own = r.local_exports.iter().chain(&r.indirect_exports);
                for name in own.filter_map(|e| e.export_name.as_deref()) {
                    if (module == m || name != "default") && seen_names.insert(name.to_owned()) {
                        names.push(name.to_owned());
                    }
                }
                for e in &r.star_exports {
                    let imported = r.requested(e.module_request.as_deref().expect("a request"));
                    if seen.insert(imported) {
                        pending.push(imported);
                    }
                }
            });
        }
        names
    }

    /// The binding holding `m`'s namespace object, made the first time.
    /// While the namespace is being made (its exports may resolve to it)
    /// the binding is filled when it is done.
    fn namespace_cell(&mut self, m: Gc<Object>) -> Gc<VarCell> {
        if let Some(cell) = with_record(m, |r| r.namespace_cell) {
            return cell;
        }
        // The entry module's namespace is made without the binding.
        let initial = with_record(m, |r| r.namespace).map_or(Value::UNDEFINED, Value::object);
        let cell = self.heap.alloc(VarCell::new(initial));
        with_record_mut(m, |r| r.namespace_cell = Some(cell));
        if !with_record(m, |r| r.building_namespace) {
            self.namespace(m);
        }
        cell
    }

    /// The namespace object of the linked or linking `m` (ES2015
    /// 15.2.1.18 GetModuleNamespace), made the first time.
    fn namespace(&mut self, m: Gc<Object>) -> Gc<Object> {
        if let Some(namespace) = with_record(m, |r| r.namespace) {
            return namespace;
        }
        with_record_mut(m, |r| r.building_namespace = true);
        let mut names = self.exported_names(m);
        names.sort_by(|a, b| code_unit_order(a, b));
        let mut exports = Vec::with_capacity(names.len());
        for name in names {
            // Resolution runs no script; a stack overflow leaves the name
            // out.
            if let Ok(Resolution::Found(cell)) = self.resolve_export(m, &name, &mut Vec::new()) {
                let key = self.key(&name);
                exports.push((key, cell));
            } else {
                let _ = self.take_exception();
            }
        }
        // SAFETY: the class has no finalizer and no private data.
        let namespace = unsafe { self.new_host_object(&NAMESPACE, None, std::ptr::null_mut()) };
        self.set_host_slot(namespace, 0, Value::object(m));
        let tag = PropertyKey::Symbol(self.well_known(WellKnown::ToStringTag));
        let module = Value::string(self.intern("Module"));
        let defined = namespace.define_own_property(
            tag,
            PropertyDescriptor::data(module, false, false, false),
            &mut self.heap,
        );
        debug_assert!(defined, "a fresh object accepts new properties");
        namespace.prevent_extensions();
        let cell = with_record_mut(m, |r| {
            r.namespace = Some(namespace);
            r.namespace_exports = exports;
            r.building_namespace = false;
            r.namespace_cell
        });
        if let Some(cell) = cell {
            cell.set(Value::object(namespace));
        }
        namespace
    }

    /// Whether `o` is a module namespace object.
    pub(crate) fn is_module_namespace(o: Gc<Object>) -> bool {
        crate::machine::host::host_class_of(o).is_some_and(|class| std::ptr::eq(class, &NAMESPACE))
    }

    /// ModuleEvaluation (ES2015 15.2.1.16.5): evaluates `m`'s requests,
    /// then its body, once. As ES2020 16.2.1.5.2 has it, an error is kept
    /// by every module still evaluating, so by each module of the failing
    /// one's cycle as well as by those that import it, and later
    /// evaluations rethrow it.
    fn evaluate_record(&mut self, m: Gc<Object>) -> JsResult<()> {
        self.module_evaluations += 1;
        let evaluation = self.module_evaluations;
        let mut stack = Vec::new();
        let Err(thrown) = self.inner_evaluate(m, evaluation, &mut stack, 0) else {
            debug_assert!(stack.is_empty(), "every cycle finished");
            return Ok(());
        };
        if self.interrupt.terminating {
            // A termination is not an error a module keeps: a module whose
            // body ran is evaluated, and the others may run again.
            for (module, ran) in stack {
                let status = if ran {
                    Status::Evaluated
                } else {
                    Status::Linked
                };
                with_record_mut(module, |r| r.status = status);
            }
            return Err(thrown);
        }
        let error = self.take_exception().unwrap_or(Value::UNDEFINED);
        for (module, _) in stack {
            with_record_mut(module, |r| {
                r.status = Status::Evaluated;
                r.error = Some(error);
            });
        }
        Err(self.throw(error))
    }

    /// InnerModuleEvaluation (ES2020 16.2.1.5.2.1) for `m`, reached as the
    /// `index`th module of evaluation `evaluation`: the next index. The
    /// modules on `stack` are evaluating, each with whether its body ran.
    fn inner_evaluate(
        &mut self,
        m: Gc<Object>,
        evaluation: u64,
        stack: &mut Vec<(Gc<Object>, bool)>,
        mut index: usize,
    ) -> JsResult<usize> {
        match with_record(m, |r| (r.status, r.error)) {
            (Status::Evaluated, Some(error)) => return Err(self.throw(error)),
            (Status::Evaluated | Status::Evaluating, _) => return Ok(index),
            _ => {}
        }
        self.check_native_stack()?;
        with_record_mut(m, |r| {
            r.status = Status::Evaluating;
            r.dfs_index = index;
            r.dfs_ancestor = index;
            r.evaluation = evaluation;
        });
        index += 1;
        let position = stack.len();
        stack.push((m, false));
        let requested = with_record(m, |r| r.requested.clone());
        for imported in requested {
            index = self.inner_evaluate(imported, evaluation, stack, index)?;
            // A module evaluating for an outer evaluation (one an embedder
            // started from script) is not on this stack.
            let (status, ancestor, of) =
                with_record(imported, |r| (r.status, r.dfs_ancestor, r.evaluation));
            if status == Status::Evaluating && of == evaluation {
                with_record_mut(m, |r| r.dfs_ancestor = r.dfs_ancestor.min(ancestor));
            }
        }
        let (template, cells, script) = with_record(m, |r| {
            (Arc::clone(&r.body), r.cells.clone(), Rc::clone(&r.script))
        });
        let code = self.heap.alloc(Code::new(template, script));
        let closure = self.new_module_closure(code, &cells);
        self.call(Value::object(closure), Value::UNDEFINED, &[])?;
        stack[position].1 = true;
        // The first module of a cycle finishes the whole cycle.
        if with_record(m, |r| r.dfs_ancestor == r.dfs_index) {
            for (module, _) in stack.drain(position..) {
                with_record_mut(module, |r| r.status = Status::Evaluated);
            }
        }
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loader over `modules`, each a name (the specifier) and source,
    /// that counts its calls in `loads`.
    fn loader(modules: &[(&str, &str)], loads: Rc<std::cell::Cell<u32>>) -> ModuleLoader {
        let modules: Vec<(String, String)> = modules
            .iter()
            .map(|&(name, source)| (name.to_owned(), source.to_owned()))
            .collect();
        Box::new(move |_referrer, specifier| {
            loads.set(loads.get() + 1);
            modules
                .iter()
                .find(|(name, _)| name == specifier)
                .map(|(name, source)| LoadedModule {
                    name: name.clone(),
                    source: source.clone(),
                })
                .ok_or_else(|| format!("Cannot find module '{specifier}'"))
        })
    }

    /// Runs `main` as the module `main.js` of a context loading `modules`,
    /// and gives `G.out` as a string, or the error thrown.
    fn run_in(cx: &mut Context, main: &str) -> Result<String, String> {
        cx.scope(|s| {
            let setup = ScriptOrigin {
                name: "setup.js",
                line: 1,
            };
            s.evaluate("var G = this;", &setup).unwrap();
            let origin = ScriptOrigin {
                name: "main.js",
                line: 1,
            };
            match s.evaluate_module(main, &origin) {
                Ok(_) => {
                    let global = s.global_object();
                    let out = s.get(global, "out").unwrap();
                    Ok(s.display(out))
                }
                Err(_) => {
                    let e = s.take_exception().unwrap();
                    Err(s.display(e))
                }
            }
        })
    }

    /// [`run_in`] in a fresh context.
    fn run(modules: &[(&str, &str)], main: &str) -> Result<String, String> {
        let mut cx = Context::new();
        cx.set_module_loader(loader(modules, Rc::default()));
        run_in(&mut cx, main)
    }

    #[test]
    fn test_imports_are_live_bindings() {
        let counter = "export let count = 0; export function inc() { count++; } \
            export { count as alias }; export default function () { return 'f'; }";
        let main = "import { count, inc, alias } from 'counter'; import f from 'counter'; \
            var before = count; inc(); inc(); \
            G.out = [before, count, alias, f(), f.name].join();";
        assert_eq!(
            run(&[("counter", counter)], main).unwrap(),
            "0,2,2,f,default"
        );
    }

    #[test]
    fn test_cycles_call_functions_before_evaluation() {
        // `b` runs first, and calls `a`'s function before `a`'s body ran;
        // reading `a`'s `let` then is in its dead zone.
        let a = "import { fromB } from 'b'; export function hello() { return 'hi'; } \
            export let late = 1; G.out = fromB;";
        let b = "import { hello, late } from 'a'; var dead; \
            try { late; } catch (e) { dead = e.constructor.name; } \
            export var fromB = hello() + ' ' + dead;";
        let main = "import 'a';";
        assert_eq!(
            run(&[("a", a), ("b", b)], main).unwrap(),
            "hi ReferenceError"
        );
    }

    #[test]
    fn test_star_exports_and_ambiguity() {
        let x = "export var shared = 'x'; export var onlyX = 1; export default 'dx';";
        let y = "export var shared = 'y'; export var onlyY = 2;";
        let both = "export * from 'x'; export * from 'y';";
        let main = "import * as ns from 'both'; import { onlyX, onlyY } from 'both'; \
            G.out = [Object.keys(ns).join('|'), onlyX, onlyY].join();";
        let modules = [("x", x), ("y", y), ("both", both)];
        assert_eq!(run(&modules, main).unwrap(), "onlyX|onlyY,1,2");
        let ambiguous = "import { shared } from 'both';";
        let e = run(&modules, ambiguous).unwrap_err();
        assert!(
            e.starts_with("SyntaxError") && e.contains("ambiguous"),
            "{e}"
        );
        let missing = "import { nothing } from 'both';";
        assert!(
            run(&modules, missing)
                .unwrap_err()
                .starts_with("SyntaxError")
        );
    }

    #[test]
    fn test_namespace_reexports_are_one_binding() {
        // Two modules exporting the same namespace are not ambiguous.
        let m = "export var v = 1;";
        let a = "import * as ns from 'm'; export { ns };";
        let b = "export * as ns from 'm';";
        let both = "export * from 'a'; export * from 'b';";
        let main = "import { ns } from 'both'; import * as self from 'main.js'; \
            G.out = [ns.v, typeof self, Object.keys(self).length].join();";
        let modules = [
            ("m", m),
            ("a", a),
            ("b", b),
            ("both", both),
            ("main.js", main),
        ];
        assert_eq!(run(&modules, main).unwrap(), "1,object,0");
    }

    #[test]
    fn test_namespace_object_internal_methods() {
        let m = "export var b = 1; export let a = 2; export function c() {}";
        let main = "'use strict'; import * as ns from 'm'; var r = []; \
            r.push(Object.keys(ns).join(''), Reflect.ownKeys(ns).length); \
            r.push(Object.getPrototypeOf(ns), Object.isExtensible(ns)); \
            r.push(ns[Symbol.toStringTag], Object.prototype.toString.call(ns)); \
            r.push(Reflect.set(ns, 'b', 5), Reflect.deleteProperty(ns, 'b'), Reflect.deleteProperty(ns, 'zz')); \
            r.push(Reflect.defineProperty(ns, 'b', { value: 1 }), Reflect.defineProperty(ns, 'b', { value: 9 })); \
            r.push(Reflect.setPrototypeOf(ns, null), Reflect.setPrototypeOf(ns, {})); \
            r.push(ns.hasOwnProperty, Object.prototype.hasOwnProperty.call(ns, 'zz'), 'a' in ns); \
            r.push(Object.isSealed(ns), Object.isFrozen(ns)); \
            try { Object.freeze(ns); } catch (e) { r.push(e.constructor.name); } \
            try { ns.b = 3; } catch (e) { r.push(e.constructor.name); } \
            var d = Object.getOwnPropertyDescriptor(ns, 'a'); \
            r.push(d.value, d.writable, d.enumerable, d.configurable); \
            G.out = r.join();";
        assert_eq!(
            run(&[("m", m)], main).unwrap(),
            "abc,4,,false,Module,[object Module],false,false,true,true,false,true,false,,false,true,true,false,TypeError,TypeError,2,true,true,false"
        );
    }

    #[test]
    fn test_namespace_reads_in_the_dead_zone_throw() {
        // `m` imports the entry back, and reads its namespace before the
        // entry's `let` is initialized: every read of the export throws,
        // `Object.keys` too (it reads each descriptor), but `in` does not.
        let m = "import * as main from 'main.js'; var r = []; \
            try { main.x; } catch (e) { r.push(e.constructor.name); } \
            try { Object.keys(main); r.push('keys'); } catch (e) { r.push(e.constructor.name); } \
            try { Object.getOwnPropertyDescriptor(main, 'x'); } catch (e) { r.push(e.constructor.name); } \
            r.push('x' in main); export var early = r.join();";
        let main = "import { early } from 'm'; export let x = 1; G.out = early;";
        assert_eq!(
            run(&[("m", m), ("main.js", main)], main).unwrap(),
            "ReferenceError,ReferenceError,ReferenceError,true"
        );
    }

    #[test]
    fn test_module_code_is_strict_with_undefined_this() {
        let main = "var r = [typeof this]; \
            try { undeclared = 1; } catch (e) { r.push(e.constructor.name); } \
            r.push((function () { return this; })()); \
            r.push((() => this)()); G.out = r.join();";
        assert_eq!(run(&[], main).unwrap(), "undefined,ReferenceError,,");
    }

    #[test]
    fn test_import_bindings_are_immutable() {
        let m = "export let v = 1; export function set() { v = 2; }";
        let main = "import { v, set } from 'm'; import * as ns from 'm'; var r = []; \
            try { v = 5; } catch (e) { r.push(e.constructor.name); } \
            try { ns = 5; } catch (e) { r.push(e.constructor.name); } \
            set(); r.push(v); G.out = r.join();";
        assert_eq!(run(&[("m", m)], main).unwrap(), "TypeError,TypeError,2");
    }

    #[test]
    fn test_evaluation_errors_are_kept() {
        let bad = "G.runs = (G.runs || 0) + 1; throw new Error('bad');";
        let mut cx = Context::new();
        cx.set_module_loader(loader(&[("bad", bad)], Rc::default()));
        let first = run_in(&mut cx, "import 'bad';").unwrap_err();
        assert_eq!(first, "Error: bad");
        // The entry, which failed with it, rethrows the same error without
        // running anything again.
        let again = run_in(&mut cx, "").unwrap_err();
        assert_eq!(again, "Error: bad");
        cx.scope(|s| {
            let origin = ScriptOrigin {
                name: "check.js",
                line: 1,
            };
            let runs = s.evaluate("runs;", &origin).unwrap();
            assert_eq!(s.as_number(runs), Some(1.0));
        });
    }

    #[test]
    fn test_failed_links_are_forgotten() {
        let loads = Rc::new(std::cell::Cell::new(0));
        let mut cx = Context::new();
        cx.set_module_loader(loader(&[("dep", "export var a = 1;")], Rc::clone(&loads)));
        let e = run_in(&mut cx, "import { b } from 'dep';").unwrap_err();
        assert!(e.starts_with("SyntaxError"), "{e}");
        // Neither the entry nor `dep` stayed in the module map.
        let ok = run_in(&mut cx, "import { a } from 'dep'; G.out = a;").unwrap();
        assert_eq!(ok, "1");
        assert_eq!(loads.get(), 2);
        // Once linked, a module is reused: its loader call is answered from
        // the map.
        let reused = "import { a } from 'dep'; G.out = a + 1;";
        cx.scope(|s| {
            let origin = ScriptOrigin {
                name: "other.js",
                line: 1,
            };
            s.evaluate_module(reused, &origin).unwrap();
        });
        assert_eq!(loads.get(), 3);
    }

    #[test]
    fn test_loader_errors_and_missing_loader() {
        let e = run(&[], "import 'nowhere';").unwrap_err();
        assert_eq!(e, "TypeError: Cannot find module 'nowhere'");
        let mut cx = Context::new();
        let e = run_in(&mut cx, "import 'x';").unwrap_err();
        assert!(e.starts_with("TypeError: Cannot load module 'x'"), "{e}");
        let e = run(&[("broken", "export let;")], "import 'broken';").unwrap_err();
        assert!(e.starts_with("SyntaxError"), "{e}");
        let e = run(&[("re", "/(/;")], "import 're';").unwrap_err();
        assert!(e.starts_with("SyntaxError"), "{e}");
    }

    #[test]
    fn test_default_exports_are_named_default() {
        let f = "export default function () { return 1; }";
        let g = "export default function* () {}";
        let c = "export default class {}";
        let e = "export default (function () {});";
        let n = "export default function named() {} named.tag = 'n';";
        let main = "import f from 'f'; import g from 'g'; import c from 'c'; \
            import e from 'e'; import n from 'n'; \
            G.out = [f.name, g.name, c.name, e.name, n.name, n.tag].join();";
        let modules = [("f", f), ("g", g), ("c", c), ("e", e), ("n", n)];
        assert_eq!(
            run(&modules, main).unwrap(),
            "default,default,default,default,named,n"
        );
    }

    #[test]
    fn test_module_graph_survives_gc_zeal() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        let a = "export let list = []; export function add(v) { list.push({ v }); }";
        let b = "import { add, list } from 'a'; import * as ns from 'a'; \
            for (var i = 0; i < 50; i++) { add(i); } export var total = list.length + ns.list.length;";
        cx.set_module_loader(loader(&[("a", a), ("b", b)], Rc::default()));
        let out = run_in(&mut cx, "import { total } from 'b'; G.out = total;").unwrap();
        assert_eq!(out, "100");
    }

    #[test]
    fn test_code_unit_order_sorts_by_utf16() {
        // U+FF5E sorts after U+1F600 by code units (0xD83D < 0xFF5E), though
        // not by code points.
        assert_eq!(code_unit_order("\u{ff5e}", "\u{1f600}"), Ordering::Greater);
        assert_eq!(code_unit_order("a", "b"), Ordering::Less);
        assert_eq!(code_unit_order("b", "b"), Ordering::Equal);
    }

    #[test]
    fn test_module_record_debug_names_the_module() {
        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "m.js",
            line: 1,
        };
        let ns = cx.evaluate_module("export let a = 1;", &origin).unwrap();
        let m = cx.host_slot(ns, 0).as_object().unwrap();
        let shown = with_record(m, |r| format!("{r:?}"));
        assert!(
            shown.contains("m.js") && shown.contains("Evaluated"),
            "{shown}"
        );
        assert!(with_record(m, ModuleRecord::heap_size) > 0);
    }

    #[test]
    fn test_namespace_imports_of_an_evaluated_entry_module() {
        let mut cx = Context::new();
        let lib = ScriptOrigin {
            name: "lib",
            line: 1,
        };
        cx.evaluate_module("export var x = 1;", &lib).unwrap();
        let main = "import * as ns from 'lib'; export * as again from 'lib'; \
            import { again } from 'main.js'; G.out = typeof ns + ',' + ns.x + ',' + (again === ns);";
        // `main.js` imports itself to read its own re-export.
        cx.set_module_loader(loader(&[("lib", ""), ("main.js", main)], Rc::default()));
        assert_eq!(run_in(&mut cx, main).unwrap(), "object,1,true");
    }

    #[test]
    fn test_long_star_export_chains_do_not_overflow() {
        let mut cx = Context::new();
        cx.set_module_loader(Box::new(|_referrer, specifier| {
            let i: u32 = specifier[1..].parse().unwrap();
            let source = if i == 20_000 {
                "export var leaf = 1;".to_owned()
            } else {
                format!("export * from 'm{}';", i + 1)
            };
            Ok(LoadedModule {
                name: specifier.to_owned(),
                source,
            })
        }));
        // Evaluating 20000 nested modules may run out of stack, but as a
        // RangeError, never an abort.
        match run_in(
            &mut cx,
            "import * as ns from 'm0'; G.out = Object.keys(ns).length;",
        ) {
            Ok(out) => assert!(out == "0" || out == "1", "{out}"),
            Err(e) => assert!(e.starts_with("RangeError"), "{e}"),
        }
    }

    #[test]
    fn test_cycles_share_evaluation_errors() {
        let mut cx = Context::new();
        let a = "import { b } from 'B'; throw new Error('A fails'); export let a = 1;";
        let b = "import { a } from 'A'; export function readA() { return a; } export let b = 1;";
        let c = "import 'A'; export let c = 1;";
        cx.set_module_loader(loader(&[("A", a), ("B", b), ("C", c)], Rc::default()));
        let first = run_in(&mut cx, "import 'C';").unwrap_err();
        assert_eq!(first, "Error: A fails");
        // B is in A's cycle and C imports A: both keep A's error.
        for (name, main) in [
            ("e2.js", "import { readA } from 'B'; readA();"),
            ("e3.js", "import 'C';"),
        ] {
            let origin = ScriptOrigin { name, line: 1 };
            let e = cx.scope(|s| {
                assert!(s.evaluate_module(main, &origin).is_err());
                let e = s.take_exception().unwrap();
                s.display(e)
            });
            assert_eq!(e, "Error: A fails", "{name}");
        }
    }

    #[test]
    fn test_a_cycle_finishes_together() {
        let mut cx = Context::new();
        let a = "import { b } from 'B'; G.log = (G.log || '') + 'A'; export let a = 1;";
        let b = "import { a } from 'A'; G.log = (G.log || '') + 'B'; export let b = 2;";
        cx.set_module_loader(loader(&[("A", a), ("B", b)], Rc::default()));
        let main = "import { a } from 'A'; import { b } from 'B'; G.out = G.log + ':' + a + b;";
        assert_eq!(run_in(&mut cx, main).unwrap(), "BA:12");
    }

    #[test]
    fn test_modules_cannot_load_during_a_load() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        let handle = cx.interrupt_handle();
        let big = "var v = 0;\n".repeat(20_000);
        let a = "export var x = 1; export function f() { return x; }";
        let modules = [("a".to_owned(), a.to_owned()), ("c".to_owned(), big)];
        cx.set_module_loader(Box::new(move |_referrer, specifier| {
            if specifier == "c" {
                handle.request();
            }
            let (name, source) = modules.iter().find(|(name, _)| name == specifier).unwrap();
            Ok(LoadedModule {
                name: name.clone(),
                source: source.clone(),
            })
        }));
        let nested: Rc<std::cell::RefCell<Vec<String>>> = Rc::default();
        let seen = Rc::clone(&nested);
        cx.set_interrupt_handler(Some(Box::new(move |s| {
            for (name, source) in [("y", "import { nope } from 'a';"), ("main.js", "")] {
                let origin = ScriptOrigin { name, line: 1 };
                let message = match s.evaluate_module(source, &origin) {
                    Ok(_) => "ok".to_owned(),
                    Err(_) => {
                        let e = s.take_exception().unwrap();
                        s.display(e)
                    }
                };
                seen.borrow_mut().push(message);
            }
            true
        })));
        let out = run_in(&mut cx, "import { f } from 'a'; import 'c'; G.out = f();").unwrap();
        assert_eq!(out, "1");
        let nested = nested.borrow();
        assert_eq!(nested.len(), 2, "{nested:?}");
        for message in nested.iter() {
            assert!(
                message.starts_with("TypeError") && message.contains("being loaded"),
                "{message}"
            );
        }
    }
}
