//! Scope management for variable resolution during compilation.

use rustc_hash::FxHashMap;

use crate::Error;

/// The most local slots a function may have: slot numbers and
/// `local_count` are `u16` operands.
pub const MAX_LOCAL_SLOTS: usize = u16::MAX as usize;

/// What declared a local variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalKind {
    /// A `var` (or a `var` binding Annex B.3.3 gives a block function).
    Var,
    /// A parameter.
    Param,
    /// A function declaration at the top level of a function body.
    Function,
    /// A function declaration in a block: lexical to the block.
    BlockFunction,
    /// A `let` binding.
    Let,
    /// A `const` binding.
    Const,
    /// A catch parameter.
    Catch,
    /// The name of a named function expression, inside it: immutable.
    Callee,
    /// A binding the compiler makes itself (`arguments` held in a local,
    /// the lexical `this`); a declaration in the code may shadow it.
    Implicit,
}

impl LocalKind {
    /// Whether the binding has a temporal dead zone: `let` and `const`.
    pub fn has_tdz(self) -> bool {
        matches!(self, LocalKind::Let | LocalKind::Const)
    }

    /// Whether the binding is lexically declared, so a `var` of the same
    /// name may not be hoisted through its scope.
    pub fn is_lexical(self) -> bool {
        matches!(
            self,
            LocalKind::Let | LocalKind::Const | LocalKind::BlockFunction
        )
    }
}

/// A local variable in a scope.
#[derive(Debug, Clone)]
pub struct Local {
    /// The variable name
    pub name: String,
    /// The scope depth where this was declared
    pub depth: usize,
    /// What declared the variable
    pub kind: LocalKind,
    /// Whether the variable's declaration has been compiled: for a `let` or
    /// `const`, code compiled from here on in this scope runs after the
    /// binding is initialized (unless `always_check`).
    pub initialized: bool,
    /// Whether every access must check for the temporal dead zone, even
    /// after `initialized`: `let`/`const` directly in a `switch`, where a
    /// jump to a later case skips the declaration.
    pub always_check: bool,
    /// The frame slot holding the variable
    pub slot: usize,
    /// Number of `with` statements of this function enclosing the declaration
    pub with_depth: usize,
}

/// A scope for variable resolution.
///
/// Lookups by name are hash lookups: `by_name` lists, for each name, the
/// positions in `locals` that declare it, in order, so the innermost
/// declaration is the last. Every change to `locals` goes through the
/// methods here, which keep the two in step.
#[derive(Debug, Default)]
pub struct Scope {
    /// Local variables in this scope, ordered by depth (outermost first).
    locals: Vec<Local>,
    /// The positions in `locals` of each name's declarations, ascending.
    by_name: FxHashMap<String, Vec<usize>>,
    /// For each slot, the position in `locals` of the local it holds, valid
    /// while that local is in scope.
    by_slot: Vec<usize>,
    /// The slots of locals whose scope has ended, for later ones to use.
    free_slots: Vec<usize>,
    /// Those of them that closures captured. Such a slot holds a heap cell,
    /// which would make a local that nothing captures slower, so they are
    /// used again only when there are no new slots left.
    free_captured_slots: Vec<usize>,
    /// Current scope depth (0 = global)
    pub depth: usize,
    /// Number of slots handed out so far, not counting reuse: the number
    /// of local slots a frame needs.
    pub slot_count: usize,
    /// Number of `with` statements of this function enclosing the current
    /// position; maintained by the compiler.
    pub with_depth: usize,
}

impl Scope {
    /// Creates a new scope.
    pub fn new() -> Self {
        Self {
            locals: Vec::new(),
            by_name: FxHashMap::default(),
            by_slot: Vec::new(),
            free_slots: Vec::new(),
            free_captured_slots: Vec::new(),
            depth: 0,
            slot_count: 0,
            with_depth: 0,
        }
    }

    /// Begin a new scope.
    pub fn begin_scope(&mut self) {
        self.depth += 1;
    }

    /// End the current scope and return the number of locals to pop. Their
    /// slots may be used again by locals declared later, whose code must
    /// not count on finding `undefined` there (see `OpCode::ResetLocal`).
    /// `captured` tells whether a closure captured the local in a slot.
    pub fn end_scope(&mut self, captured: impl Fn(usize) -> bool) -> usize {
        let mut count = 0;
        while self
            .locals
            .last()
            .is_some_and(|local| local.depth == self.depth)
        {
            let local = self.locals.pop().expect("checked above");
            self.unindex(&local.name);
            if captured(local.slot) {
                self.free_captured_slots.push(local.slot);
            } else {
                self.free_slots.push(local.slot);
            }
            count += 1;
        }
        self.depth -= 1;
        count
    }

    /// Declare a local variable, returning its slot. A name already
    /// declared at the current depth is a `SyntaxError`, unless that
    /// declaration is [`LocalKind::Implicit`], which the new one shadows.
    pub fn declare(&mut self, name: String, kind: LocalKind) -> Result<usize, Error> {
        if self
            .declared_here_local(&name)
            .is_some_and(|local| local.kind != LocalKind::Implicit)
        {
            return Err(Error::SyntaxError(format!(
                "Identifier '{name}' has already been declared"
            )));
        }
        let slot = self.next_slot()?;
        self.push(self.local(name, kind, slot, self.depth));
        Ok(slot)
    }

    /// Whether `name` is declared at the current depth.
    pub fn declared_here(&self, name: &str) -> bool {
        self.declared_here_local(name).is_some()
    }

    /// The declaration of `name` at the current depth, if any.
    pub fn declared_here_local(&self, name: &str) -> Option<&Local> {
        // Locals are ordered by depth and deeper ones are gone, so the
        // innermost declaration of `name` is at the current depth if any is.
        self.resolve_local(name)
            .filter(|local| local.depth >= self.depth)
    }

    /// Whether a lexical declaration of `name` (see
    /// [`LocalKind::is_lexical`]) is visible: a `var` of that name here
    /// would be hoisted through its scope, an early error.
    pub fn lexically_declared(&self, name: &str) -> bool {
        self.by_name.get(name).is_some_and(|positions| {
            positions
                .iter()
                .any(|&at| self.locals[at].kind.is_lexical())
        })
    }

    /// Requires every access to the local in `slot` to check for the
    /// temporal dead zone (see [`Local::always_check`]).
    pub fn set_always_check(&mut self, slot: usize) {
        if let Some(local) = self.local_in(slot) {
            local.always_check = true;
        }
    }

    /// Appends `local`, the innermost declaration of its name.
    fn push(&mut self, local: Local) {
        let at = self.locals.len();
        self.by_name.entry(local.name.clone()).or_default().push(at);
        self.index_slot(local.slot, at);
        self.locals.push(local);
    }

    /// Records that `slot` holds the local at position `at`.
    fn index_slot(&mut self, slot: usize, at: usize) {
        if self.by_slot.len() <= slot {
            self.by_slot.resize(slot + 1, usize::MAX);
        }
        self.by_slot[slot] = at;
    }

    /// The local in scope that `slot` holds, if any.
    fn local_in(&mut self, slot: usize) -> Option<&mut Local> {
        let at = *self.by_slot.get(slot)?;
        self.locals.get_mut(at).filter(|local| local.slot == slot)
    }

    /// Forgets the innermost declaration of `name`, just popped.
    fn unindex(&mut self, name: &str) {
        if let Some(positions) = self.by_name.get_mut(name) {
            positions.pop();
            if positions.is_empty() {
                self.by_name.remove(name);
            }
        }
    }

    /// Declare a parameter, returning its slot. A repeated name is allowed
    /// (non-strict code): the later parameter shadows the earlier one.
    pub fn declare_param(&mut self, name: String) -> Result<usize, Error> {
        let slot = self.next_slot()?;
        self.push(self.local(name, LocalKind::Param, slot, self.depth));
        Ok(slot)
    }

    /// Declare a binding one depth outside the current scope, returning its
    /// slot: the name of a named function expression, which anything the
    /// function body declares shadows.
    pub fn declare_outer(&mut self, name: String, kind: LocalKind) -> Result<usize, Error> {
        let slot = self.next_slot()?;
        let depth = self.depth.saturating_sub(1);
        // Keep the list ordered by depth.
        let at = self
            .locals
            .iter()
            .rposition(|local| local.depth <= depth)
            .map_or(0, |i| i + 1);
        let local = self.local(name, kind, slot, depth);
        if at == self.locals.len() {
            self.push(local);
        } else {
            // Rare (once per named function expression, before its body):
            // rebuild the index, whose later positions all shift.
            self.locals.insert(at, local);
            self.by_name.clear();
            for i in 0..self.locals.len() {
                let (name, slot) = (self.locals[i].name.clone(), self.locals[i].slot);
                self.by_name.entry(name).or_default().push(i);
                self.index_slot(slot, i);
            }
        }
        Ok(slot)
    }

    /// Allocates a slot that no name refers to, for the compiler's own use:
    /// always a new one, as its value may have to outlast code compiled
    /// before it was allocated.
    pub fn declare_hidden(&mut self) -> Result<usize, Error> {
        self.new_slot()
    }

    /// Hands out a slot: one whose local is out of scope, or a new one.
    fn next_slot(&mut self) -> Result<usize, Error> {
        let free = self.free_slots.pop().or_else(|| {
            if self.slot_count < MAX_LOCAL_SLOTS {
                return None;
            }
            self.free_captured_slots.pop()
        });
        match free {
            Some(slot) => Ok(slot),
            None => self.new_slot(),
        }
    }

    /// Hands out a new slot, failing past [`MAX_LOCAL_SLOTS`].
    fn new_slot(&mut self) -> Result<usize, Error> {
        if self.slot_count >= MAX_LOCAL_SLOTS {
            return Err(Error::SyntaxError("too many local variables".into()));
        }
        let slot = self.slot_count;
        self.slot_count += 1;
        Ok(slot)
    }

    fn local(&self, name: String, kind: LocalKind, slot: usize, depth: usize) -> Local {
        Local {
            name,
            depth,
            kind,
            initialized: false,
            always_check: false,
            slot,
            with_depth: self.with_depth,
        }
    }

    /// Mark the variable in `slot` as initialized.
    pub fn mark_initialized(&mut self, slot: usize) {
        if let Some(local) = self.local_in(slot) {
            local.initialized = true;
        }
    }

    /// Mark the variable in `slot` as not initialized yet.
    pub fn mark_uninitialized(&mut self, slot: usize) {
        if let Some(local) = self.local_in(slot) {
            local.initialized = false;
        }
    }

    /// Resolve a local variable by name, returning its slot.
    pub fn resolve(&self, name: &str) -> Option<usize> {
        self.resolve_local(name).map(|local| local.slot)
    }

    /// The names of the visible local variables, each once, in no
    /// particular order.
    pub fn visible_names(&self) -> impl Iterator<Item = &str> {
        self.by_name.keys().map(String::as_str)
    }

    /// Resolve a local variable by name, returning its declaration.
    pub fn resolve_local(&self, name: &str) -> Option<&Local> {
        let &at = self.by_name.get(name)?.last()?;
        Some(&self.locals[at])
    }

    /// The innermost declaration of `name` among the function's variables:
    /// its `var`s, parameters and functions, even if a declaration of
    /// another kind, such as a catch parameter, hides it.
    pub fn function_variable(&self, name: &str) -> Option<&Local> {
        self.by_name
            .get(name)?
            .iter()
            .rev()
            .map(|&at| &self.locals[at])
            .find(|local| {
                matches!(
                    local.kind,
                    LocalKind::Var | LocalKind::Param | LocalKind::Function | LocalKind::Implicit
                )
            })
    }

    /// Check if a variable is a local (vs global).
    pub fn is_local(&self, name: &str) -> bool {
        self.resolve(name).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scope_new() {
        let scope = Scope::new();
        assert_eq!(scope.depth, 0);
        assert!(scope.locals.is_empty());
    }

    #[test]
    fn test_scope_begin_end() {
        let mut scope = Scope::new();
        scope.begin_scope();
        assert_eq!(scope.depth, 1);
        scope.end_scope(|_| false);
        assert_eq!(scope.depth, 0);
    }

    #[test]
    fn test_scope_declare() {
        let mut scope = Scope::new();
        scope.begin_scope();
        let idx = scope.declare("x".to_string(), LocalKind::Var).unwrap();
        assert_eq!(idx, 0);
        assert_eq!(scope.locals.len(), 1);
    }

    #[test]
    fn test_scope_resolve() {
        let mut scope = Scope::new();
        scope.begin_scope();
        scope.declare("x".to_string(), LocalKind::Var).unwrap();
        assert_eq!(scope.resolve("x"), Some(0));
        assert_eq!(scope.resolve("y"), None);
    }

    #[test]
    fn test_scope_reuses_slots_no_closure_captured() {
        let mut scope = Scope::new();
        scope.begin_scope();
        scope.begin_scope();
        assert_eq!(scope.declare("a".to_string(), LocalKind::Var).unwrap(), 0);
        scope.mark_initialized(0);
        assert!(scope.locals[0].initialized);
        assert_eq!(scope.end_scope(|_| false), 1);
        assert_eq!(scope.resolve("a"), None);
        // The compiler's own slots are always new.
        assert_eq!(scope.declare_hidden().unwrap(), 1);
        scope.begin_scope();
        assert_eq!(scope.declare("b".to_string(), LocalKind::Var).unwrap(), 0);
        assert!(!scope.resolve_local("b").unwrap().initialized);
        scope.mark_initialized(0);
        assert!(scope.resolve_local("b").unwrap().initialized);
        scope.end_scope(|slot| slot == 0);
        assert_eq!(scope.declare("c".to_string(), LocalKind::Var).unwrap(), 2);
        assert_eq!(scope.slot_count, 3);
        // Captured slots are used again when there is nothing else.
        scope.slot_count = MAX_LOCAL_SLOTS;
        assert_eq!(scope.declare("d".to_string(), LocalKind::Var).unwrap(), 0);
        assert!(scope.declare("e".to_string(), LocalKind::Var).is_err());
    }

    #[test]
    fn test_scope_records_with_depth_of_declaration() {
        let mut scope = Scope::new();
        scope.declare("a".to_string(), LocalKind::Var).unwrap();
        scope.with_depth = 2;
        scope.declare("b".to_string(), LocalKind::Var).unwrap();
        assert_eq!(scope.resolve_local("a").unwrap().with_depth, 0);
        assert_eq!(scope.resolve_local("b").unwrap().with_depth, 2);
        assert!(scope.resolve_local("c").is_none());
    }

    #[test]
    fn test_scope_params_may_repeat_and_outer_names_are_shadowed() {
        let mut scope = Scope::new();
        scope.begin_scope();
        assert_eq!(scope.declare_param("a".to_string()).unwrap(), 0);
        assert_eq!(scope.declare_param("a".to_string()).unwrap(), 1);
        assert_eq!(scope.resolve("a"), Some(1));
        assert_eq!(
            scope
                .declare_outer("f".to_string(), LocalKind::Callee)
                .unwrap(),
            2
        );
        // The outer binding sorts before the parameters.
        assert_eq!(scope.locals[0].name, "f");
        assert!(!scope.declared_here("f"));
        assert!(scope.declared_here("a"));
        assert_eq!(scope.declare("f".to_string(), LocalKind::Var).unwrap(), 3);
        assert_eq!(scope.resolve("f"), Some(3));
        // A duplicate is found even when an outer binding was declared
        // after it.
        assert!(scope.declare("a".to_string(), LocalKind::Var).is_err());
    }

    #[test]
    fn test_scope_slots_are_limited_to_u16() {
        let mut scope = Scope::new();
        scope.slot_count = MAX_LOCAL_SLOTS - 1;
        assert_eq!(scope.declare_hidden().unwrap(), MAX_LOCAL_SLOTS - 1);
        for result in [
            scope.declare_hidden(),
            scope.declare("x".to_string(), LocalKind::Var),
            scope.declare_param("p".to_string()),
            scope.declare_outer("o".to_string(), LocalKind::Callee),
        ] {
            assert!(matches!(result, Err(Error::SyntaxError(_))));
        }
    }

    #[test]
    fn test_scope_duplicate_error() {
        let mut scope = Scope::new();
        scope.begin_scope();
        scope.declare("x".to_string(), LocalKind::Var).unwrap();
        let result = scope.declare("x".to_string(), LocalKind::Var);
        assert!(result.is_err());
    }

    #[test]
    fn test_scope_implicit_bindings_may_be_shadowed() {
        let mut scope = Scope::new();
        scope.begin_scope();
        let implicit = scope
            .declare("arguments".to_string(), LocalKind::Implicit)
            .unwrap();
        let shadow = scope
            .declare("arguments".to_string(), LocalKind::Let)
            .unwrap();
        assert_ne!(implicit, shadow);
        assert_eq!(scope.resolve("arguments"), Some(shadow));
        assert!(
            scope
                .declare("arguments".to_string(), LocalKind::Var)
                .is_err()
        );
    }

    #[test]
    fn test_scope_lexical_declarations_are_found_through_depths() {
        let mut scope = Scope::new();
        scope.begin_scope();
        scope.declare("v".to_string(), LocalKind::Var).unwrap();
        scope.declare("c".to_string(), LocalKind::Catch).unwrap();
        scope.begin_scope();
        let slot = scope.declare("l".to_string(), LocalKind::Let).unwrap();
        scope
            .declare("f".to_string(), LocalKind::BlockFunction)
            .unwrap();
        scope.begin_scope();
        assert!(scope.lexically_declared("l"));
        assert!(scope.lexically_declared("f"));
        assert!(!scope.lexically_declared("v"));
        assert!(!scope.lexically_declared("c"));
        assert!(!scope.lexically_declared("missing"));
        scope.set_always_check(slot);
        assert!(scope.resolve_local("l").unwrap().always_check);
        assert!(LocalKind::Const.has_tdz() && !LocalKind::BlockFunction.has_tdz());
    }
}
