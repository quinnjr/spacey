// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Destructuring (ES2015 12.14.5, 13.3.3), `for`-`of` (13.7.5) and spread
//! elements and arguments (12.2.5, 12.3.6).
//!
//! An iterator lives on the operand stack as two slots, `[iterator,
//! next]`. The code that may leave while it is open (a `for`-`of` body, or
//! the elements of an array pattern) is a protected region whose cleanup,
//! `IteratorCloseCompletion; EndFinally`, closes the iterator as the
//! completion record that reached it asks (ES2015 7.4.6). A `for`-`of`
//! loop is a statement, whose stack height the compiler knows; an array
//! pattern may sit in the middle of an expression, so its region's height
//! is saved in a hidden local as it is entered (`SaveDepth`).
//!
//! ```text
//! for-of:                       array pattern:   [value]
//!       right; GetIterator            GetIterator; SaveDepth d
//! top:  IteratorNext done       start:  elements, each IteratorValue k
//! start: bind; body                     NormalCompletion
//! cont: Jump top                cleanup: IteratorCloseCompletion
//! brk:  IteratorClose; Jump end         EndFinally
//! cleanup: IteratorCloseCompletion
//!       EndFinally
//! done: Pop; Pop
//! end:
//! ```

use super::*;

/// How the names of a pattern are bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PatternMode {
    /// `var` names, hoisted: PutValue by name.
    Var,
    /// Initializes bindings declared in the current scope: `let` and
    /// `const`, destructuring parameters, catch parameters.
    Init,
    /// An assignment pattern: PutValue to each target.
    Assign,
}

/// What a destructuring element's target reference left on the stack: a
/// member expression's object, and its key when computed.
enum TargetReference<'a> {
    /// The target is a name or a nested pattern: nothing yet.
    None,
    /// `[obj]`, for `SetProperty(name)`.
    Named(&'a str),
    /// `[obj, key]`, for a computed `SetProperty`.
    Computed,
    /// `[this, key, base]`, for `SuperSet`.
    Super,
    /// `[base]`: the `with` object `WithBase` found to have the name, or
    /// `undefined` for the binding (ES2015 13.3.3.6 step 2 resolves the
    /// binding before the value is read).
    WithName(&'a str),
}

impl Compiler<'_> {
    /// Binds or assigns the names of `pattern` from the value on top of
    /// the stack: `[value] -> []`.
    pub(super) fn compile_pattern(
        &mut self,
        pattern: &Pattern,
        mode: PatternMode,
    ) -> Result<(), Error> {
        self.guard_stack()?;
        match pattern {
            Pattern::Identifier(id) => self.store_pattern_name(&id.name, mode),
            Pattern::Expression(_) => {
                // A member target: the reference comes first.
                let element = PatternElement {
                    target: pattern.clone(),
                    default: None,
                };
                self.compile_pattern_element(&element, mode, &mut |this, above| {
                    // [value, ...ref] -> [value, ...ref, value]; the value
                    // under the reference is dropped after the store.
                    this.emit_pick(above)
                })?;
                self.emit(Instruction::simple(OpCode::Pop));
                Ok(())
            }
            Pattern::Object(object) => self.compile_object_pattern(object, mode),
            Pattern::Array(array) => self.compile_array_pattern(array, mode),
        }
    }

    /// Binds one name of a pattern: `[value] -> []`.
    fn store_pattern_name(&mut self, name: &str, mode: PatternMode) -> Result<(), Error> {
        match mode {
            PatternMode::Var => {
                self.check_var_hoisting(name)?;
                self.emit_store_name(name)
            }
            PatternMode::Assign => self.emit_store_name(name),
            PatternMode::Init => {
                if self.emit_top_level_init(name) {
                    return Ok(());
                }
                let slot = self
                    .scope
                    .declared_here_local(name)
                    .map(|local| local.slot)
                    .ok_or_else(|| {
                        Error::InternalError(format!("'{name}' was not declared for its pattern"))
                    })?;
                self.emit(Instruction::with_operand(
                    OpCode::StoreLocal,
                    Operand::Local(slot as u16),
                ));
                self.scope.mark_initialized(slot);
                Ok(())
            }
        }
    }

    /// `Pick(n)`: copies the slot `n` under the top.
    fn emit_pick(&mut self, n: usize) -> Result<(), Error> {
        let n = u32::try_from(n).map_err(|_| Error::SyntaxError("pattern too deep".into()))?;
        self.emit(Instruction::with_operand(
            OpCode::Pick,
            Operand::ArgCount(n),
        ));
        Ok(())
    }

    /// One element of a pattern (ES2015 12.14.5.3-4, 13.3.3.6-7): evaluates
    /// a member target's reference, then `fetch` pushes the value (it is
    /// told how many slots the reference took), then the default value
    /// replaces `undefined`, then the value goes to the target. The stack
    /// is as it was before.
    fn compile_pattern_element(
        &mut self,
        element: &PatternElement,
        mode: PatternMode,
        fetch: &mut dyn FnMut(&mut Self, usize) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let reference = self.pattern_reference(&element.target, mode)?;
        let above = match reference {
            TargetReference::None => 0,
            TargetReference::Named(_) | TargetReference::WithName(..) => 1,
            TargetReference::Computed => 2,
            TargetReference::Super => 3,
        };
        fetch(self, above)?;
        if let Some(default) = &element.default {
            self.emit(Instruction::simple(OpCode::Dup));
            self.emit(Instruction::simple(OpCode::LoadUndefined));
            self.emit(Instruction::simple(OpCode::StrictEq));
            let given = self.emit(Instruction::with_operand(
                OpCode::JumpIfFalse,
                Operand::Jump(0),
            ));
            self.emit(Instruction::simple(OpCode::Pop));
            // An anonymous function default takes a name target's name.
            let name = element.target.as_identifier().map(|id| id.name.as_str());
            self.compile_value_named(default, name)?;
            self.patch_jump_here(given);
        }
        match reference {
            TargetReference::None => self.compile_pattern(&element.target, mode),
            TargetReference::Named(name) => {
                // [obj, value] -> [value] -> []
                let idx = self.string_constant(name);
                self.emit(Instruction::with_operand(
                    OpCode::SetProperty,
                    Operand::Property(idx),
                ));
                self.emit(Instruction::simple(OpCode::Pop));
                Ok(())
            }
            TargetReference::Computed => {
                // [obj, key, value] -> [obj, value, key] -> [value] -> []
                self.emit(Instruction::simple(OpCode::Swap));
                self.emit(Instruction::simple(OpCode::SetProperty));
                self.emit(Instruction::simple(OpCode::Pop));
                Ok(())
            }
            TargetReference::Super => {
                // [this, key, base, value] -> [value] -> []
                self.emit(Instruction::simple(OpCode::SuperSet));
                self.emit(Instruction::simple(OpCode::Pop));
                Ok(())
            }
            TargetReference::WithName(name) => self.store_with_name(name),
        }
    }

    /// The reference of a pattern element's member target, evaluated
    /// before its value is fetched (see `compile_pattern_element`).
    #[inline(never)]
    fn compile_target_reference<'p>(
        &mut self,
        target: &'p Pattern,
    ) -> Result<TargetReference<'p>, Error> {
        let Pattern::Expression(target) = target else {
            return Ok(TargetReference::None);
        };
        let Expression::Member(member) = target.as_ref() else {
            return Err(Error::SyntaxError(
                "Invalid destructuring assignment target".into(),
            ));
        };
        if matches!(member.object.as_ref(), Expression::Super) {
            // A super reference converts a computed key at once, as the
            // other super references do.
            self.compile_super_reference(&member.property)?;
            return Ok(TargetReference::Super);
        }
        self.compile_expression(&member.object)?;
        Ok(match &member.property {
            MemberProperty::Identifier(id) => TargetReference::Named(&id.name),
            // The key becomes a property key when the value is stored,
            // after it is fetched (as Test262 has it).
            MemberProperty::Expression(key) => {
                self.compile_expression(key)?;
                TargetReference::Computed
            }
        })
    }

    /// The reference of a pattern element's target: a member target's
    /// (see [`Compiler::compile_target_reference`]) or a name's that a
    /// `with` object may shadow (see [`Compiler::with_name_reference`]).
    #[inline(never)]
    fn pattern_reference<'p>(
        &mut self,
        target: &'p Pattern,
        mode: PatternMode,
    ) -> Result<TargetReference<'p>, Error> {
        match target {
            Pattern::Identifier(id) if mode != PatternMode::Init => {
                self.with_name_reference(&id.name, mode)
            }
            _ => self.compile_target_reference(target),
        }
    }

    /// The reference of a name target that a `with` object may shadow:
    /// `WithBase` before the value is read (`[] -> [base]`), or nothing
    /// when no `with` encloses it. Kept out of line so the recursive
    /// pattern functions keep small frames.
    #[inline(never)]
    fn with_name_reference<'p>(
        &mut self,
        name: &'p str,
        mode: PatternMode,
    ) -> Result<TargetReference<'p>, Error> {
        if mode == PatternMode::Var {
            self.check_var_hoisting(name)?;
        }
        self.check_strict_assignment(name)?;
        let (_, withs) = self.resolve(name)?;
        if withs == 0 {
            return Ok(TargetReference::None);
        }
        let idx = self.string_constant(name);
        self.emit(Instruction::with_operand(
            OpCode::WithBase,
            Operand::With {
                name: idx,
                count: withs,
            },
        ));
        Ok(TargetReference::WithName(name))
    }

    /// `[base, value] -> []`: stores a name target's value through the
    /// reference [`Compiler::with_name_reference`] made.
    #[inline(never)]
    fn store_with_name(&mut self, name: &str) -> Result<(), Error> {
        // The scope is the one the reference was made in: the same binding.
        let (binding, _) = self.resolve(name)?;
        self.emit_store_to_with_base(binding, name)?;
        self.emit(Instruction::simple(OpCode::Pop));
        Ok(())
    }

    /// An object pattern (ES2015 12.14.5.2, 13.3.3.5): `[value] -> []`.
    /// Each property's key is evaluated, then its target's reference, then
    /// the property is read.
    fn compile_object_pattern(
        &mut self,
        object: &ObjectPattern,
        mode: PatternMode,
    ) -> Result<(), Error> {
        self.emit(Instruction::simple(OpCode::RequireObjectCoercible));
        for property in &object.properties {
            let name = match &property.key {
                PropertyKey::Computed(key) => {
                    self.compile_expression(key)?;
                    self.emit(Instruction::simple(OpCode::ToPropertyKey));
                    None
                }
                PropertyKey::Literal(Literal::StringUnits(units)) => {
                    self.emit_units_constant(units.clone());
                    None
                }
                key => Some(static_key_name(key).ok_or_else(|| {
                    Error::InternalError("a static pattern key has a name".into())
                })?),
            };
            match name {
                Some(name) => {
                    self.compile_pattern_element(&property.value, mode, &mut |this, above| {
                        // [value, ...ref] -> [value, ...ref, property]
                        this.emit_pick(above)?;
                        this.emit_get_named(&name);
                        Ok(())
                    })?;
                }
                None => {
                    self.compile_pattern_element(&property.value, mode, &mut |this, above| {
                        // [value, key, ...ref] -> [.., value, key] -> [.., property]
                        this.emit_pick(above + 1)?;
                        this.emit_pick(above + 1)?;
                        this.emit(Instruction::simple(OpCode::GetProperty));
                        Ok(())
                    })?;
                    self.emit(Instruction::simple(OpCode::Pop));
                }
            }
        }
        self.emit(Instruction::simple(OpCode::Pop));
        Ok(())
    }

    /// An array pattern (ES2015 12.14.5.2, 13.3.3.5): `[value] -> []`. The
    /// elements are a protected region that closes the iterator unless it
    /// is done.
    fn compile_array_pattern(
        &mut self,
        array: &ArrayPattern,
        mode: PatternMode,
    ) -> Result<(), Error> {
        self.emit(Instruction::simple(OpCode::GetIterator));
        let depth_local = self.pattern_depth_slot()?;
        self.emit(Instruction::with_operand(
            OpCode::SaveDepth,
            Operand::Local(depth_local),
        ));
        self.state.pattern_nesting += 1;
        let start = self.bytecode.instructions.len();
        let result = self.compile_array_pattern_elements(array, mode);
        self.state.pattern_nesting -= 1;
        result?;
        self.emit(Instruction::simple(OpCode::NormalCompletion));
        let cleanup = self.bytecode.instructions.len();
        self.emit(Instruction::simple(OpCode::IteratorCloseCompletion));
        self.emit(Instruction::simple(OpCode::EndFinally));
        self.bytecode.handlers.push(Handler {
            start: start as u32,
            end: cleanup as u32,
            catch_target: None,
            finally_target: Some(cleanup as u32),
            stack_depth: 0,
            depth_local: Some(depth_local),
        });
        Ok(())
    }

    /// The elements of [`Compiler::compile_array_pattern`], with the
    /// iterator record on top of the stack.
    fn compile_array_pattern_elements(
        &mut self,
        array: &ArrayPattern,
        mode: PatternMode,
    ) -> Result<(), Error> {
        let mut step = |this: &mut Self, above: usize| {
            let above =
                u32::try_from(above).map_err(|_| Error::SyntaxError("pattern too deep".into()))?;
            this.emit(Instruction::with_operand(
                OpCode::IteratorValue,
                Operand::ArgCount(above),
            ));
            Ok(())
        };
        for element in &array.elements {
            match element {
                None => {
                    step(self, 0)?;
                    self.emit(Instruction::simple(OpCode::Pop));
                }
                Some(element) => self.compile_pattern_element(element, mode, &mut step)?,
            }
        }
        if let Some(rest) = &array.rest {
            let element = PatternElement {
                target: (**rest).clone(),
                default: None,
            };
            self.compile_pattern_element(&element, mode, &mut |this, above| {
                let above = u32::try_from(above)
                    .map_err(|_| Error::SyntaxError("pattern too deep".into()))?;
                this.emit(Instruction::with_operand(
                    OpCode::IteratorRest,
                    Operand::ArgCount(above),
                ));
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The hidden local that holds the stack height of the array pattern
    /// being compiled: one per level of nesting, reused by later patterns
    /// of the function.
    fn pattern_depth_slot(&mut self) -> Result<u16, Error> {
        let level = self.state.pattern_nesting;
        if let Some(&slot) = self.state.pattern_depth_slots.get(level) {
            return Ok(slot);
        }
        let slot = self.scope.declare_hidden()? as u16;
        self.state.pattern_depth_slots.push(slot);
        Ok(slot)
    }

    /// The rarer expressions, out of line, keeping `compile_expression`'s
    /// frame small: a spread element, which is an error where
    /// `compile_expression` meets one, a destructuring assignment and a
    /// YieldExpression.
    #[inline(never)]
    pub(super) fn compile_pattern_expression(&mut self, expr: &Expression) -> Result<(), Error> {
        match expr {
            Expression::DestructuringAssignment(assignment) => {
                self.compile_destructuring_assignment(assignment)
            }
            Expression::Yield(y) => self.compile_yield(y),
            Expression::Await(argument) => self.compile_await(argument),
            _ => Err(Error::SyntaxError("Unexpected token '...'".into())),
        }
    }

    /// A `for`-`in` or `for`-`of` statement. Out of line, keeping
    /// `compile_statement`'s frame small.
    #[inline(never)]
    pub(super) fn compile_for_in_or_of(&mut self, stmt: &Statement) -> Result<(), Error> {
        match stmt {
            Statement::ForIn(s) => self.compile_for_in_like(&s.left, &s.right, &s.body, s.line),
            Statement::ForOf(s) => self.compile_for_of(s),
            _ => Err(Error::InternalError(
                "not a for-in or for-of statement".into(),
            )),
        }
    }

    /// A destructuring assignment expression: `[] -> [value]`.
    pub(super) fn compile_destructuring_assignment(
        &mut self,
        assignment: &DestructuringAssignment,
    ) -> Result<(), Error> {
        self.compile_expression(&assignment.value)?;
        self.emit(Instruction::simple(OpCode::Dup));
        self.compile_pattern(&assignment.pattern, PatternMode::Assign)
    }

    /// Binds the value on top of the stack to the left-hand side of a
    /// `for`-`in`/`of` statement: `[value] -> []`. A `let` or `const`
    /// head's bindings, in `lexical_slots`, are fresh for each iteration.
    pub(super) fn compile_for_binding(
        &mut self,
        left: &ForInLeft,
        lexical_slots: &[usize],
    ) -> Result<(), Error> {
        match left {
            ForInLeft::Declaration(decl) => {
                let Some(declarator) = decl.declarations.first() else {
                    self.emit(Instruction::simple(OpCode::Pop));
                    return Ok(());
                };
                if decl.kind == VariableKind::Var {
                    return self.compile_pattern(&declarator.id, PatternMode::Var);
                }
                for &slot in lexical_slots {
                    // A fresh binding for this iteration.
                    self.emit(Instruction::with_operand(
                        OpCode::ResetLexical,
                        Operand::Local(slot as u16),
                    ));
                    self.scope.mark_uninitialized(slot);
                }
                self.compile_pattern(&declarator.id, PatternMode::Init)
            }
            ForInLeft::Pattern(pattern) => self.compile_pattern(pattern, PatternMode::Assign),
            ForInLeft::Expression(Expression::Identifier(id)) => self.emit_store_name(&id.name),
            ForInLeft::Expression(Expression::Member(_)) => {
                let ForInLeft::Expression(target) = left else {
                    unreachable!("matched as an expression");
                };
                self.compile_pattern(
                    &Pattern::Expression(Box::new(target.clone())),
                    PatternMode::Assign,
                )
            }
            ForInLeft::Expression(target) => self.compile_for_call_target(target),
        }
    }

    /// Checks the declaration of a `for`-`in`/`of` head: one declarator,
    /// and an initializer only for Annex B.3.6's `for (var name = init in
    /// o)` in non-strict code.
    pub(super) fn check_for_declaration(
        &self,
        decl: &VariableDeclaration,
        of: bool,
    ) -> Result<(), Error> {
        let statement = if of { "for-of" } else { "for-in" };
        if decl.declarations.len() != 1 {
            return Err(Error::SyntaxError(format!(
                "Invalid left-hand side in {statement}: expected one declaration"
            )));
        }
        let declarator = &decl.declarations[0];
        if declarator.init.is_some()
            && (of
                || decl.kind != VariableKind::Var
                || self.state.strict
                || declarator.id.as_identifier().is_none())
        {
            return Err(Error::SyntaxError(format!(
                "{statement} loop variable declaration may not have an initializer"
            )));
        }
        Ok(())
    }

    /// Compiles `for (left of right) body` (ES2015 13.7.5). A `let` or
    /// `const` head has a scope of its own, as for `for`-`in`.
    pub(super) fn compile_for_of(&mut self, stmt: &ForOfStatement) -> Result<(), Error> {
        if stmt.is_await {
            return Err(Error::SyntaxError("for await is not supported".into()));
        }
        let lexical =
            matches!(&stmt.left, ForInLeft::Declaration(decl) if decl.kind != VariableKind::Var);
        if !lexical {
            return self.compile_for_of_loop(stmt);
        }
        self.scope.begin_scope();
        let result = self.compile_for_of_loop(stmt);
        self.scope.end_scope();
        result
    }

    /// The loop of [`Compiler::compile_for_of`], in the head's scope.
    fn compile_for_of_loop(&mut self, stmt: &ForOfStatement) -> Result<(), Error> {
        let lexical_slots = match &stmt.left {
            ForInLeft::Declaration(decl) => {
                self.check_for_declaration(decl, true)?;
                if decl.kind == VariableKind::Var {
                    Vec::new()
                } else {
                    // In their dead zone while `right` runs (ES2015
                    // 13.7.5.12 step 2).
                    self.declare_lexical(decl, false)?
                }
            }
            _ => Vec::new(),
        };

        let held = self.held_plus(2)?;
        // The loop's own `break` and `continue` stay inside the region, so
        // they need no `Leave`; one to an outer statement leaves through
        // the cleanup.
        self.state.cleanups += 1;
        self.enter_loop(JumpScope::Loop, held, held);
        let result = self.compile_for_of_parts(stmt, &lexical_slots, held);
        self.state.cleanups -= 1;
        let (top, brk) = result?;
        self.exit_loop(brk, Some(top));
        Ok(())
    }

    /// The code of [`Compiler::compile_for_of_loop`], inside its jump
    /// scope; returns the `continue` and `break` targets.
    fn compile_for_of_parts(
        &mut self,
        stmt: &ForOfStatement,
        lexical_slots: &[usize],
        held: u16,
    ) -> Result<(usize, usize), Error> {
        self.compile_expression(&stmt.right)?;
        self.emit(Instruction::simple(OpCode::GetIterator));
        self.state.held = held;

        let top = self.bytecode.instructions.len();
        let next = self.emit(Instruction::with_operand(
            OpCode::IteratorNext,
            Operand::Jump(0),
        ));
        let start = self.bytecode.instructions.len();
        self.compile_for_binding(&stmt.left, lexical_slots)?;
        self.compile_substatement(&stmt.body, Substatement::Loop)?;
        let cont = self.emit(Instruction::with_operand(
            OpCode::Jump,
            Operand::Jump(top as i32),
        ));
        let brk = self.emit(Instruction::simple(OpCode::IteratorClose));
        let after_close = self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));
        let cleanup = self.bytecode.instructions.len();
        self.emit(Instruction::simple(OpCode::IteratorCloseCompletion));
        self.emit(Instruction::simple(OpCode::EndFinally));
        let done = self.bytecode.instructions.len();
        self.patch_jump(next, done);
        self.emit(Instruction::simple(OpCode::Pop));
        self.emit(Instruction::simple(OpCode::Pop));
        self.patch_jump_here(after_close);
        self.state.held = held - 2;

        self.bytecode.handlers.push(Handler {
            start: start as u32,
            end: cleanup as u32,
            catch_target: None,
            finally_target: Some(cleanup as u32),
            stack_depth: held,
            depth_local: None,
        });
        Ok((cont, brk))
    }

    /// An array literal with a spread element, built element by element
    /// (ES2015 12.2.5.2): `[] -> [array]`.
    #[inline(never)]
    pub(super) fn compile_spread_array(&mut self, array: &ArrayExpression) -> Result<(), Error> {
        self.emit(Instruction::with_operand(
            OpCode::NewArray,
            Operand::ArgCount(0),
        ));
        for element in &array.elements {
            self.compile_array_element(element.as_ref())?;
        }
        Ok(())
    }

    /// The rest of `new C(...args)` after the callee: `[callee] ->
    /// [object]`.
    #[inline(never)]
    pub(super) fn compile_spread_new(&mut self, arguments: &[Expression]) -> Result<(), Error> {
        self.compile_spread_arguments(arguments)?;
        self.emit(Instruction::simple(OpCode::NewSpread));
        Ok(())
    }

    /// Whether any of `elements` is a spread element.
    #[inline(never)]
    pub(super) fn has_spread(elements: &[Expression]) -> bool {
        elements.iter().any(|e| matches!(e, Expression::Spread(_)))
    }

    /// Builds an array of the arguments `arguments`, spreading each spread
    /// element: `[] -> [array]`.
    pub(super) fn compile_spread_arguments(
        &mut self,
        arguments: &[Expression],
    ) -> Result<(), Error> {
        self.emit(Instruction::with_operand(
            OpCode::NewArray,
            Operand::ArgCount(0),
        ));
        for argument in arguments {
            self.compile_array_element(Some(argument))?;
        }
        Ok(())
    }

    /// Appends one element of an array literal with a spread element, or
    /// of a spread argument list, to the array on top of the stack: a
    /// value, every value of a spread iterable, or a hole.
    pub(super) fn compile_array_element(
        &mut self,
        element: Option<&Expression>,
    ) -> Result<(), Error> {
        match element {
            None => {
                self.emit(Instruction::simple(OpCode::AppendHole));
            }
            Some(Expression::Spread(iterable)) => {
                self.compile_expression(iterable)?;
                self.emit(Instruction::simple(OpCode::AppendSpread));
            }
            Some(value) => {
                self.compile_expression(value)?;
                self.emit(Instruction::simple(OpCode::AppendElement));
            }
        }
        Ok(())
    }

    /// The `for`-`in`/`of` target `target`, which is no reference, `[value]
    /// -> []`: a call in non-strict code (see
    /// [`Compiler::compile_call_target`]), the value staying under it.
    #[inline(never)]
    fn compile_for_call_target(&mut self, target: &Expression) -> Result<(), Error> {
        self.compile_call_assignment(target, "Invalid left-hand side in for-in or for-of")?;
        // Never reached: the store takes the value.
        self.emit(Instruction::simple(OpCode::Pop));
        Ok(())
    }
}
