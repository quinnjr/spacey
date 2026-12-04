//! Scope management for variable resolution during compilation.

use rustc_hash::FxHashMap;

use crate::Error;

/// The most local slots a function may have: slot numbers and
/// `local_count` are `u16` operands.
pub const MAX_LOCAL_SLOTS: usize = u16::MAX as usize;

/// A local variable in a scope.
#[derive(Debug, Clone)]
pub struct Local {
    /// The variable name
    pub name: String,
    /// The scope depth where this was declared
    pub depth: usize,
    /// Whether the variable is mutable (var/let vs const)
    pub mutable: bool,
    /// Whether the variable has been initialized
    pub initialized: bool,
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
    /// Current scope depth (0 = global)
    pub depth: usize,
    /// Number of slots handed out so far; slots are never reused, so this is
    /// the number of local slots a frame needs.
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
            depth: 0,
            slot_count: 0,
            with_depth: 0,
        }
    }

    /// Begin a new scope.
    pub fn begin_scope(&mut self) {
        self.depth += 1;
    }

    /// End the current scope and return the number of locals to pop.
    pub fn end_scope(&mut self) -> usize {
        let mut count = 0;
        while self
            .locals
            .last()
            .is_some_and(|local| local.depth == self.depth)
        {
            let local = self.locals.pop().expect("checked above");
            self.unindex(&local.name);
            count += 1;
        }
        self.depth -= 1;
        count
    }

    /// Declare a local variable, returning its slot.
    pub fn declare(&mut self, name: String, mutable: bool) -> Result<usize, Error> {
        // Check for duplicate in same scope
        if self.declared_here(&name) {
            return Err(Error::SyntaxError(format!(
                "Variable '{}' already declared in this scope",
                name
            )));
        }
        let slot = self.next_slot()?;
        self.push(self.local(name, mutable, slot, self.depth));
        Ok(slot)
    }

    /// Whether `name` is declared at the current depth.
    pub fn declared_here(&self, name: &str) -> bool {
        // Locals are ordered by depth and deeper ones are gone, so the
        // innermost declaration of `name` is at the current depth if any is.
        self.resolve_local(name)
            .is_some_and(|local| local.depth >= self.depth)
    }

    /// Appends `local`, the innermost declaration of its name.
    fn push(&mut self, local: Local) {
        let at = self.locals.len();
        self.by_name.entry(local.name.clone()).or_default().push(at);
        self.locals.push(local);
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
        self.push(self.local(name, true, slot, self.depth));
        Ok(slot)
    }

    /// Declare a binding one depth outside the current scope, returning its
    /// slot: the name of a named function expression, which anything the
    /// function body declares shadows.
    pub fn declare_outer(&mut self, name: String, mutable: bool) -> Result<usize, Error> {
        let slot = self.next_slot()?;
        let depth = self.depth.saturating_sub(1);
        // Keep the list ordered by depth.
        let at = self
            .locals
            .iter()
            .rposition(|local| local.depth <= depth)
            .map_or(0, |i| i + 1);
        let local = self.local(name, mutable, slot, depth);
        if at == self.locals.len() {
            self.push(local);
        } else {
            // Rare (once per named function expression, before its body):
            // rebuild the index, whose later positions all shift.
            self.locals.insert(at, local);
            self.by_name.clear();
            for (i, local) in self.locals.iter().enumerate() {
                self.by_name.entry(local.name.clone()).or_default().push(i);
            }
        }
        Ok(slot)
    }

    /// Allocates a slot that no name refers to, for the compiler's own use.
    pub fn declare_hidden(&mut self) -> Result<usize, Error> {
        self.next_slot()
    }

    /// Hands out the next slot, failing past [`MAX_LOCAL_SLOTS`].
    fn next_slot(&mut self) -> Result<usize, Error> {
        if self.slot_count >= MAX_LOCAL_SLOTS {
            return Err(Error::SyntaxError("too many local variables".into()));
        }
        let slot = self.slot_count;
        self.slot_count += 1;
        Ok(slot)
    }

    fn local(&self, name: String, mutable: bool, slot: usize, depth: usize) -> Local {
        Local {
            name,
            depth,
            mutable,
            initialized: false,
            slot,
            with_depth: self.with_depth,
        }
    }

    /// Mark the variable in `slot` as initialized.
    pub fn mark_initialized(&mut self, slot: usize) {
        if let Some(local) = self.locals.iter_mut().rev().find(|l| l.slot == slot) {
            local.initialized = true;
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
        scope.end_scope();
        assert_eq!(scope.depth, 0);
    }

    #[test]
    fn test_scope_declare() {
        let mut scope = Scope::new();
        scope.begin_scope();
        let idx = scope.declare("x".to_string(), true).unwrap();
        assert_eq!(idx, 0);
        assert_eq!(scope.locals.len(), 1);
    }

    #[test]
    fn test_scope_resolve() {
        let mut scope = Scope::new();
        scope.begin_scope();
        scope.declare("x".to_string(), true).unwrap();
        assert_eq!(scope.resolve("x"), Some(0));
        assert_eq!(scope.resolve("y"), None);
    }

    #[test]
    fn test_scope_slots_are_not_reused_after_end_scope() {
        let mut scope = Scope::new();
        scope.begin_scope();
        scope.begin_scope();
        assert_eq!(scope.declare("a".to_string(), true).unwrap(), 0);
        scope.mark_initialized(0);
        assert!(scope.locals[0].initialized);
        assert_eq!(scope.end_scope(), 1);
        assert_eq!(scope.resolve("a"), None);
        assert_eq!(scope.declare("b".to_string(), true).unwrap(), 1);
        assert_eq!(scope.resolve("b"), Some(1));
        assert_eq!(scope.slot_count, 2);
    }

    #[test]
    fn test_scope_records_with_depth_of_declaration() {
        let mut scope = Scope::new();
        scope.declare("a".to_string(), true).unwrap();
        scope.with_depth = 2;
        scope.declare("b".to_string(), true).unwrap();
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
        assert_eq!(scope.declare_outer("f".to_string(), false).unwrap(), 2);
        // The outer binding sorts before the parameters.
        assert_eq!(scope.locals[0].name, "f");
        assert!(!scope.declared_here("f"));
        assert!(scope.declared_here("a"));
        assert_eq!(scope.declare("f".to_string(), true).unwrap(), 3);
        assert_eq!(scope.resolve("f"), Some(3));
        // A duplicate is found even when an outer binding was declared
        // after it.
        assert!(scope.declare("a".to_string(), true).is_err());
    }

    #[test]
    fn test_scope_slots_are_limited_to_u16() {
        let mut scope = Scope::new();
        scope.slot_count = MAX_LOCAL_SLOTS - 1;
        assert_eq!(scope.declare_hidden().unwrap(), MAX_LOCAL_SLOTS - 1);
        for result in [
            scope.declare_hidden(),
            scope.declare("x".to_string(), true),
            scope.declare_param("p".to_string()),
            scope.declare_outer("o".to_string(), false),
        ] {
            assert!(matches!(result, Err(Error::SyntaxError(_))));
        }
    }

    #[test]
    fn test_scope_duplicate_error() {
        let mut scope = Scope::new();
        scope.begin_scope();
        scope.declare("x".to_string(), true).unwrap();
        let result = scope.declare("x".to_string(), true);
        assert!(result.is_err());
    }
}
