//! Classes (ES2015 14.5) and `super` (12.3.5). See
//! `docs/specs/2026-12-24-es2015-slice5-classes.md`.

use crate::Error;
use crate::ast::{
    Class, ClassField, ClassMember, Expression, FunctionExpression, Literal, MemberExpression,
    MemberProperty, PropertyKey, PropertyKind, ReturnStatement, Span, Statement,
};
use crate::compiler::bytecode::{Constant, Instruction, OpCode, Operand, TemplateKind};

use super::scope::LocalKind;
use super::{
    Binding, Compiler, FunctionBody, FunctionKind, FunctionSource, LEXICAL_THIS, static_key_name,
};

/// The local in which a method keeps its home object for the arrow
/// functions and eval code in it: a name no source code can spell.
pub(super) const HOME_OBJECT: &str = "#home";

/// The local in which a derived constructor keeps itself for the arrow
/// functions and eval code in it that call `super(...)`.
pub(super) const ACTIVE_FUNCTION: &str = "#fn";

impl Compiler<'_> {
    /// A class definition (ES2015 14.5.14): `[] -> [F]`. `inferred` is the
    /// name an anonymous class takes from where it is defined.
    #[inline(never)]
    pub(super) fn compile_class(
        &mut self,
        class: &Class,
        inferred: Option<&str>,
    ) -> Result<(), Error> {
        self.guard_stack()?;
        // All of a class is strict code (ES2015 10.2.1).
        let strict = std::mem::replace(&mut self.state.strict, true);
        self.scope.begin_scope();
        let result = self.compile_class_strict(class, inferred);
        self.scope.end_scope();
        self.state.strict = strict;
        result
    }

    fn compile_class_strict(&mut self, class: &Class, inferred: Option<&str>) -> Result<(), Error> {
        let name = class.id.as_ref().map(|id| id.name.as_str());
        // The class scope's immutable binding of the name, in its dead zone
        // until the class is defined (step 4).
        let inner = match name {
            Some(name) => {
                self.check_lexical_binding(name)?;
                let slot = self.scope.declare(name.to_owned(), LocalKind::Const)?;
                self.emit(Instruction::with_operand(
                    OpCode::ResetLexical,
                    Operand::Local(slot as u16),
                ));
                Some(slot)
            }
            None => None,
        };
        let derived = class.super_class.is_some();
        if let Some(heritage) = &class.super_class {
            self.compile_expression(heritage)?;
        }
        let kind = if derived {
            FunctionKind::DerivedConstructor
        } else {
            FunctionKind::BaseConstructor
        };
        let source = FunctionSource {
            span: class.span,
            generator: false,
            is_async: false,
        };
        let template = match &class.constructor {
            Some(constructor) => self.compile_function(
                name,
                inferred,
                &constructor.params,
                FunctionBody::Statements(&constructor.body),
                kind,
                source,
            )?,
            None => {
                // The default constructor (step 10): empty, or for a derived
                // class `super(...args)` with the arguments as they are.
                self.forward_super = derived;
                self.compile_function(
                    name,
                    inferred,
                    &[],
                    FunctionBody::Statements(&[]),
                    kind,
                    source,
                )?
            }
        };
        self.emit_closure(template);
        self.emit(Instruction::simple(if derived {
            OpCode::CreateDerivedClass
        } else {
            OpCode::CreateClass
        }));
        // [F, proto]
        for member in &class.members {
            self.compile_class_member(member)?;
        }
        if !class.static_fields.is_empty() {
            self.compile_static_fields(&class.static_fields)?;
        }
        self.emit(Instruction::simple(OpCode::Pop));
        if let Some(slot) = inner {
            self.emit(Instruction::simple(OpCode::Dup));
            self.emit(Instruction::with_operand(
                OpCode::StoreLocal,
                Operand::Local(slot as u16),
            ));
            self.scope.mark_initialized(slot);
        }
        Ok(())
    }

    /// Defines a method, getter or setter on the class's prototype or, if
    /// static, its constructor: `[F, proto] -> [F, proto]`.
    fn compile_class_member(&mut self, member: &ClassMember) -> Result<(), Error> {
        if member.is_static {
            self.emit(Instruction::with_operand(
                OpCode::Pick,
                Operand::ArgCount(1),
            ));
        } else {
            self.emit(Instruction::simple(OpCode::Dup));
        }
        let (define, prefix) = match member.kind {
            PropertyKind::Init => (OpCode::DefineMethod, None),
            PropertyKind::Get => (OpCode::DefineMethodGetter, Some("get")),
            PropertyKind::Set => (OpCode::DefineMethodSetter, Some("set")),
        };
        let home = needs_home(member);
        let runtime_key = match &member.key {
            PropertyKey::Computed(key) => {
                self.compile_expression(key)?;
                self.emit(Instruction::simple(OpCode::ToPropertyKey));
                true
            }
            PropertyKey::Literal(Literal::StringUnits(units)) => {
                let idx = self
                    .bytecode
                    .add_constant(Constant::StringUnits(units.clone()));
                self.emit(Instruction::with_operand(
                    OpCode::LoadConst,
                    Operand::Constant(idx),
                ));
                true
            }
            _ => false,
        };
        if runtime_key {
            // [home, key] -> [home, key, f] -> [home, f, key] -> [home]
            self.compile_function_expr(&member.value, None, FunctionKind::Method)?;
            if home {
                self.emit(Instruction::with_operand(
                    OpCode::SetHomeObject,
                    Operand::ArgCount(2),
                ));
            }
            let operand = prefix.map(|p| Operand::Property(self.string_constant(p)));
            self.emit(Instruction {
                opcode: OpCode::SetFunctionName,
                operand,
            });
            self.emit(Instruction::simple(OpCode::Swap));
            self.emit(Instruction::simple(define));
        } else {
            let key = static_key_name(&member.key)
                .ok_or_else(|| Error::SyntaxError("Invalid property key".into()))?;
            let name = match prefix {
                Some(prefix) => format!("{prefix} {key}"),
                None => key.clone(),
            };
            // [home] -> [home, f] -> [home]
            self.compile_function_expr(&member.value, Some(&name), FunctionKind::Method)?;
            if home {
                self.emit(Instruction::with_operand(
                    OpCode::SetHomeObject,
                    Operand::ArgCount(1),
                ));
            }
            let idx = self.string_constant(&key);
            self.emit(Instruction::with_operand(define, Operand::Property(idx)));
        }
        self.emit(Instruction::simple(OpCode::Pop));
        Ok(())
    }

    /// Assigns a TypeScript static field's value to the class, as `tsc`
    /// emits it for an ES2015 target, `C.key = value`, but with the value
    /// evaluated in a static method of its own, so that `this` and `super`
    /// mean what they do in the class's static methods: `[F, proto] -> [F,
    /// proto]`.
    #[inline(never)]
    fn compile_static_fields(&mut self, fields: &[ClassField]) -> Result<(), Error> {
        for field in fields {
            self.compile_static_field(field)?;
        }
        Ok(())
    }

    fn compile_static_field(&mut self, field: &ClassField) -> Result<(), Error> {
        let key = static_key_name(&field.key)
            .ok_or_else(|| Error::SyntaxError("Invalid property key".into()))?;
        let initializer = ClassMember {
            key: field.key.clone(),
            value: FunctionExpression {
                id: None,
                params: Vec::new(),
                body: vec![Statement::Return(ReturnStatement {
                    argument: Some(field.value.clone()),
                    line: 0,
                })],
                is_async: false,
                is_generator: false,
                span: Span::new(0, 0),
            },
            kind: PropertyKind::Init,
            is_static: true,
        };
        // [F, proto] -> [F, proto, F, F, f] -> [F, proto, F, value]
        //   -> [F, proto, value] -> [F, proto]
        self.emit(Instruction::with_operand(
            OpCode::Pick,
            Operand::ArgCount(1),
        ));
        self.emit(Instruction::simple(OpCode::Dup));
        self.compile_function_expr(&initializer.value, Some(&key), FunctionKind::Method)?;
        if needs_home(&initializer) {
            self.emit(Instruction::with_operand(
                OpCode::SetHomeObject,
                Operand::ArgCount(1),
            ));
        }
        self.emit(Instruction::with_operand(
            OpCode::CallMethod,
            Operand::ArgCount(0),
        ));
        let idx = self.string_constant(&key);
        self.emit(Instruction::with_operand(
            OpCode::SetProperty,
            Operand::Property(idx),
        ));
        self.emit(Instruction::simple(OpCode::Pop));
        Ok(())
    }

    /// Records where the function of `kind` being compiled lets `super`
    /// appear, and whether its `this` is a binding of its own.
    #[inline(never)]
    pub(super) fn set_super_flags(&mut self, kind: FunctionKind) {
        self.state.super_property = matches!(
            kind,
            FunctionKind::Method | FunctionKind::BaseConstructor | FunctionKind::DerivedConstructor
        );
        self.state.super_call = kind == FunctionKind::DerivedConstructor;
        self.state.this_from_local = kind == FunctionKind::DerivedConstructor;
    }

    /// Whether `super.x` (`call` false) or `super(...)` (`call` true) is
    /// allowed here: in the nearest function that is not an arrow, or for
    /// eval code at its call site (ES2015 14.5.1, 18.2.1.1).
    pub(super) fn super_allowed(&self, call: bool) -> bool {
        let states =
            std::iter::once(&self.state).chain(self.enclosing.iter().rev().map(|f| &f.state));
        for state in states {
            if state.kind == TemplateKind::Script {
                return self.eval_scope.as_ref().is_some_and(|scope| {
                    if call {
                        scope.super_call
                    } else {
                        scope.super_property
                    }
                });
            }
            if !state.is_arrow {
                return if call {
                    state.super_call
                } else {
                    state.super_property
                };
            }
        }
        false
    }

    /// `super(arguments)` (ES2015 12.3.5.1): `[] -> [this]`, binding the
    /// constructor's `this`.
    #[inline(never)]
    pub(super) fn compile_super_call(&mut self, arguments: &[Expression]) -> Result<(), Error> {
        if !self.super_allowed(true) {
            return Err(super_error());
        }
        if self.lexical_super() {
            let (binding, _) = self.resolve(ACTIVE_FUNCTION)?;
            self.emit_static_load(binding, ACTIVE_FUNCTION);
        } else {
            self.emit(Instruction::simple(OpCode::LoadCallee));
        }
        self.emit(Instruction::simple(OpCode::GetSuperConstructor));
        if Self::has_spread(arguments) {
            self.compile_spread_arguments(arguments)?;
            self.emit(Instruction::simple(OpCode::SuperCallSpread));
        } else {
            let argc = self.compile_arguments(arguments)?;
            self.emit(Instruction::with_operand(OpCode::SuperCall, argc));
        }
        self.emit_bind_this()
    }

    /// `[this] -> [this]`: binds the derived constructor's `this`, which
    /// `super()` may do only once (ES2015 8.1.1.3.1 BindThisValue).
    pub(super) fn emit_bind_this(&mut self) -> Result<(), Error> {
        let (binding, _) = self.resolve(LEXICAL_THIS)?;
        let (load, store) = match binding {
            Binding::Local(slot, _) => (
                Instruction::with_operand(OpCode::LoadLocal, Operand::Local(slot)),
                Instruction::with_operand(OpCode::StoreLocal, Operand::Local(slot)),
            ),
            Binding::Capture(index, _) => (
                Instruction::with_operand(OpCode::LoadUpvalue, Operand::Capture(index)),
                Instruction::with_operand(OpCode::StoreUpvalue, Operand::Capture(index)),
            ),
            Binding::Arguments | Binding::Global => return Err(super_error()),
        };
        self.emit(load);
        self.emit(Instruction::simple(OpCode::ThrowIfInitialized));
        self.emit(Instruction::simple(OpCode::Dup));
        self.emit(store);
        Ok(())
    }

    /// Whether this code reaches `super` through the locals of the function
    /// around it: an arrow function's, or eval code's.
    fn lexical_super(&self) -> bool {
        self.state.is_arrow || self.state.kind == TemplateKind::Script
    }

    /// A `super` property reference: `[] -> [this, key, base]` (ES2015
    /// 12.3.5.3 MakeSuperPropertyReference). `this` is read first, as
    /// Test262 has it, then the key, then the base.
    #[inline(never)]
    pub(super) fn compile_super_reference(
        &mut self,
        property: &MemberProperty,
    ) -> Result<(), Error> {
        if !self.super_allowed(false) {
            return Err(super_error());
        }
        self.compile_expression(&Expression::This)?;
        match property {
            MemberProperty::Identifier(id) => {
                let idx = self.string_constant(&id.name);
                self.emit(Instruction::with_operand(
                    OpCode::LoadConst,
                    Operand::Constant(idx),
                ));
            }
            MemberProperty::Expression(key) => {
                self.compile_expression(key)?;
                self.emit(Instruction::simple(OpCode::ToPropertyKey));
            }
        }
        if self.lexical_super() {
            let (binding, _) = self.resolve(HOME_OBJECT)?;
            self.emit_static_load(binding, HOME_OBJECT);
        } else {
            self.emit(Instruction::simple(OpCode::LoadHomeObject));
        }
        self.emit(Instruction::simple(OpCode::SuperBase));
        Ok(())
    }

    /// `super.x` or `super[x]` as a value: `[] -> [value]`.
    #[inline(never)]
    pub(super) fn compile_super_member(&mut self, member: &MemberExpression) -> Result<(), Error> {
        self.compile_super_reference(&member.property)?;
        self.emit(Instruction::simple(OpCode::SuperGet));
        Ok(())
    }

    /// `super.m` as a callee: `[] -> [this, method]`, called with
    /// `CallMethod`.
    #[inline(never)]
    pub(super) fn compile_super_callee(
        &mut self,
        member: &MemberExpression,
    ) -> Result<OpCode, Error> {
        self.compile_expression(&Expression::This)?;
        self.compile_super_member(member)?;
        Ok(OpCode::CallMethod)
    }

    /// A class, `super(...)`, or `super` alone, which is no expression.
    #[inline(never)]
    pub(super) fn compile_class_expression(&mut self, expr: &Expression) -> Result<(), Error> {
        match expr {
            Expression::Class(class) => self.compile_class(class, None),
            Expression::SuperCall(arguments) => self.compile_super_call(arguments),
            // Only a member's object; the member paths handle it.
            _ => Err(super_error()),
        }
    }

    /// `super.x = value`: `[] -> [value]`.
    #[inline(never)]
    pub(super) fn compile_super_assignment(
        &mut self,
        member: &MemberExpression,
        value: &Expression,
    ) -> Result<(), Error> {
        self.compile_super_reference(&member.property)?;
        self.compile_expression(value)?;
        self.emit(Instruction::simple(OpCode::SuperSet));
        Ok(())
    }

    /// A read-modify-write of `super.x` (see `Compiler::compile_modify`):
    /// `[] -> [(result,) new]`.
    #[inline(never)]
    pub(super) fn compile_super_modify(
        &mut self,
        member: &MemberExpression,
        modify: super::Modify<'_>,
    ) -> Result<(), Error> {
        // [this, key, base] -> [this, key, base, old]
        //   -> [(result,) this, key, base, new] -> [(result,) new]
        self.compile_super_reference(&member.property)?;
        self.emit(Instruction::simple(OpCode::Dup3));
        self.emit(Instruction::simple(OpCode::SuperGet));
        self.emit_modify(modify, 3)?;
        self.emit(Instruction::simple(OpCode::SuperSet));
        if let super::Modify::Postfix(_) = modify {
            // Drop the stored value, leaving the old one.
            self.emit(Instruction::simple(OpCode::Pop));
        }
        Ok(())
    }

    /// A method or accessor of an object literal, `[obj, (key,)] -> [obj,
    /// (key,) f]`, with the object as its [[HomeObject]] if it may use
    /// `super` (ES2015 14.3.8).
    #[inline(never)]
    pub(super) fn compile_method_value(
        &mut self,
        function: &crate::ast::FunctionExpression,
        name: Option<&str>,
        key: &PropertyKey,
    ) -> Result<(), Error> {
        self.compile_function_expr(function, name, FunctionKind::Method)?;
        if super::arrow_scan::body_arrow_uses(&function.body).home {
            let depth = if static_key_name(key).is_some() { 1 } else { 2 };
            self.emit(Instruction::with_operand(
                OpCode::SetHomeObject,
                Operand::ArgCount(depth),
            ));
        }
        Ok(())
    }

    /// `delete super.x`: evaluates the reference, then throws.
    #[inline(never)]
    pub(super) fn compile_super_delete(&mut self, member: &MemberExpression) -> Result<(), Error> {
        self.compile_super_reference(&member.property)?;
        self.emit(Instruction::simple(OpCode::DeleteSuper));
        Ok(())
    }

    /// The locals of a function's `this` and `super`: a derived
    /// constructor's `this` binding (and, for the default one, its
    /// `super(...args)`), or the [`LEXICAL_THIS`] that arrow functions use,
    /// and the locals through which arrow functions and eval code reach a
    /// method's or constructor's `super`.
    #[inline(never)]
    pub(super) fn declare_this_and_super(
        &mut self,
        uses: &super::arrow_scan::ArrowUses,
    ) -> Result<(), Error> {
        if self.state.this_from_local {
            self.state.this_slot = Some(self.declare_derived_this()?);
        } else if uses.this {
            self.declare_lexical_this()?;
        }
        self.declare_super_locals(
            uses.super_property && self.state.super_property,
            uses.super_call && self.state.super_call,
        )?;
        if std::mem::take(&mut self.forward_super) {
            self.emit_forward_super()?;
        }
        Ok(())
    }

    /// Declares the hidden locals through which the arrow functions and
    /// eval code of a method or constructor reach its `super`: its home
    /// object, and in a derived constructor the constructor itself.
    fn declare_super_locals(&mut self, property: bool, call: bool) -> Result<(), Error> {
        if property {
            let slot = self
                .scope
                .declare(HOME_OBJECT.to_owned(), LocalKind::Implicit)?;
            self.scope.mark_initialized(slot);
            self.emit(Instruction::simple(OpCode::LoadHomeObject));
            self.emit(Instruction::with_operand(
                OpCode::StoreLocal,
                Operand::Local(slot as u16),
            ));
        }
        if call {
            let slot = self
                .scope
                .declare(ACTIVE_FUNCTION.to_owned(), LocalKind::Implicit)?;
            self.scope.mark_initialized(slot);
            self.emit(Instruction::simple(OpCode::LoadCallee));
            self.emit(Instruction::with_operand(
                OpCode::StoreLocal,
                Operand::Local(slot as u16),
            ));
        }
        Ok(())
    }

    /// Declares a derived constructor's `this`, uninitialized until
    /// `super()` binds it: every read checks it (ES2015 8.1.1.3.4).
    fn declare_derived_this(&mut self) -> Result<u16, Error> {
        let slot = self
            .scope
            .declare(LEXICAL_THIS.to_owned(), LocalKind::Let)?;
        self.emit(Instruction::with_operand(
            OpCode::ResetLexical,
            Operand::Local(slot as u16),
        ));
        self.scope.set_always_check(slot);
        Ok(slot as u16)
    }

    /// The default derived constructor's body before its implicit return:
    /// `super(...args)` with its own arguments (ES2015 14.5.14 step 10.a,
    /// without iterating them, as later editions have it).
    fn emit_forward_super(&mut self) -> Result<(), Error> {
        self.emit(Instruction::simple(OpCode::LoadCallee));
        self.emit(Instruction::simple(OpCode::GetSuperConstructor));
        self.emit(Instruction::simple(OpCode::SuperCallForward));
        self.emit_bind_this()?;
        self.emit(Instruction::simple(OpCode::Pop));
        Ok(())
    }
}

/// Whether a class member's function needs its `[[HomeObject]]`: its body,
/// arrow functions or direct eval code may use `super`.
fn needs_home(member: &ClassMember) -> bool {
    super::arrow_scan::body_arrow_uses(&member.value.body).home
}

/// The `SyntaxError` of `super` where it is not allowed.
#[cold]
#[inline(never)]
pub(super) fn super_error() -> Error {
    Error::SyntaxError("'super' keyword unexpected here".into())
}
