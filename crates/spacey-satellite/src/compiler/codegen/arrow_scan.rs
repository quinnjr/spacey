// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Finds what the arrow functions of a body take from it. An arrow
//! function has no `this` or `arguments` of its own (ES2015 14.2.16): it
//! uses those of the function or script around it, which keeps them in
//! locals that the arrows capture (see `Compiler::compile_function_body`).

use crate::ast::{
    ArrowBody, Class, Expression, ForInLeft, ForInit, MemberProperty, Pattern, PropertyKey,
    Statement, VariableDeclaration,
};

/// What the arrow functions of a body, outside its nested functions, use
/// of the code around them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ArrowUses {
    /// `this`.
    pub(super) this: bool,
    /// The name `arguments`.
    pub(super) arguments: bool,
    /// An assignment to the name `arguments`, in the arrows or the body
    /// itself, outside its nested functions.
    pub(super) assigns_arguments: bool,
    /// `super.x` or `super[x]` in the arrows, or direct eval code
    /// anywhere, which may use the home object of the function around it.
    pub(super) super_property: bool,
    /// `super(...)` in the arrows, or direct eval code anywhere, which
    /// call the parent of the constructor around them.
    pub(super) super_call: bool,
    /// `super.x` or `super[x]` anywhere, or direct eval code: the function
    /// needs its `[[HomeObject]]`.
    pub(super) home: bool,
}

/// What the arrow functions in `body`, outside its nested functions, use.
pub(super) fn body_arrow_uses(body: &[Statement]) -> ArrowUses {
    let mut uses = ArrowUses::default();
    statements(body, false, &mut uses);
    uses
}

fn statements(body: &[Statement], in_arrow: bool, uses: &mut ArrowUses) {
    for stmt in body {
        statement(stmt, in_arrow, uses);
    }
}

fn declaration(decl: &VariableDeclaration, in_arrow: bool, uses: &mut ArrowUses) {
    for declarator in &decl.declarations {
        pattern(&declarator.id, in_arrow, uses);
        optional(declarator.init.as_ref(), in_arrow, uses);
    }
}

/// The expressions of a pattern; an assignment pattern may assign to
/// `arguments`.
fn pattern(target: &Pattern, in_arrow: bool, uses: &mut ArrowUses) {
    target.for_each_expression(&mut |e| expression(e, in_arrow, uses));
}

fn assignment_pattern(target: &Pattern, in_arrow: bool, uses: &mut ArrowUses) {
    uses.assigns_arguments |= target.bound_names().iter().any(|n| n.name == "arguments");
    pattern(target, in_arrow, uses);
}

fn optional(expr: Option<&Expression>, in_arrow: bool, uses: &mut ArrowUses) {
    if let Some(expr) = expr {
        expression(expr, in_arrow, uses);
    }
}

fn statement(stmt: &Statement, in_arrow: bool, uses: &mut ArrowUses) {
    match stmt {
        Statement::VariableDeclaration(decl) => declaration(decl, in_arrow, uses),
        Statement::FunctionDeclaration(_)
        | Statement::ParameterRest(_)
        | Statement::Break
        | Statement::BreakLabel(_)
        | Statement::Continue
        | Statement::ContinueLabel(_)
        | Statement::Debugger
        | Statement::Empty => {}
        Statement::Expression(e) => expression(&e.expression, in_arrow, uses),
        Statement::Block(block) => statements(&block.body, in_arrow, uses),
        Statement::If(s) => {
            expression(&s.test, in_arrow, uses);
            statement(&s.consequent, in_arrow, uses);
            if let Some(alternate) = &s.alternate {
                statement(alternate, in_arrow, uses);
            }
        }
        Statement::Switch(s) => {
            expression(&s.discriminant, in_arrow, uses);
            for case in &s.cases {
                optional(case.test.as_ref(), in_arrow, uses);
                statements(&case.consequent, in_arrow, uses);
            }
        }
        Statement::While(s) => {
            expression(&s.test, in_arrow, uses);
            statement(&s.body, in_arrow, uses);
        }
        Statement::DoWhile(s) => {
            statement(&s.body, in_arrow, uses);
            expression(&s.test, in_arrow, uses);
        }
        Statement::For(s) => {
            match &s.init {
                Some(ForInit::Declaration(decl)) => declaration(decl, in_arrow, uses),
                Some(ForInit::Expression(e)) => expression(e, in_arrow, uses),
                None => {}
            }
            optional(s.test.as_ref(), in_arrow, uses);
            optional(s.update.as_ref(), in_arrow, uses);
            statement(&s.body, in_arrow, uses);
        }
        Statement::ForIn(s) => {
            for_left(&s.left, in_arrow, uses);
            expression(&s.right, in_arrow, uses);
            statement(&s.body, in_arrow, uses);
        }
        Statement::ForOf(s) => {
            for_left(&s.left, in_arrow, uses);
            expression(&s.right, in_arrow, uses);
            statement(&s.body, in_arrow, uses);
        }
        Statement::ParameterDefault(s) => expression(&s.value, in_arrow, uses),
        Statement::ParameterPattern(s) => pattern(&s.pattern, in_arrow, uses),
        Statement::Return(s) => optional(s.argument.as_ref(), in_arrow, uses),
        Statement::Throw(s) => expression(&s.argument, in_arrow, uses),
        Statement::Try(s) => {
            statements(&s.block.body, in_arrow, uses);
            if let Some(handler) = &s.handler {
                if let Some(param) = &handler.param {
                    pattern(param, in_arrow, uses);
                }
                statements(&handler.body.body, in_arrow, uses);
            }
            if let Some(finalizer) = &s.finalizer {
                statements(&finalizer.body, in_arrow, uses);
            }
        }
        Statement::With(s) => {
            expression(&s.object, in_arrow, uses);
            statement(&s.body, in_arrow, uses);
        }
        Statement::Labeled(s) => statement(&s.body, in_arrow, uses),
    }
}

fn for_left(left: &ForInLeft, in_arrow: bool, uses: &mut ArrowUses) {
    match left {
        ForInLeft::Declaration(decl) => declaration(decl, in_arrow, uses),
        ForInLeft::Expression(e) => {
            // `for (arguments in o)` assigns it (ES5 12.6.4).
            uses.assigns_arguments |= is_arguments(e);
            expression(e, in_arrow, uses);
        }
        ForInLeft::Pattern(p) => assignment_pattern(p, in_arrow, uses),
    }
}

fn expression(expr: &Expression, in_arrow: bool, uses: &mut ArrowUses) {
    match expr {
        Expression::Literal(_)
        | Expression::Function(_)
        | Expression::NewTarget
        | Expression::Super => {}
        Expression::Class(class) => class_definition(class, in_arrow, uses),
        Expression::SuperCall(arguments) => {
            uses.super_call |= in_arrow;
            for argument in arguments {
                expression(argument, in_arrow, uses);
            }
        }
        Expression::This => uses.this |= in_arrow,
        Expression::Identifier(id) => uses.arguments |= in_arrow && id.name == "arguments",
        // An arrow's body, and those of the arrows in it, use the code
        // around them.
        Expression::Arrow(arrow) => match &arrow.body {
            ArrowBody::Expression(body) => expression(body, true, uses),
            ArrowBody::Block(body) => statements(body, true, uses),
        },
        Expression::Array(a) => {
            for element in &a.elements {
                optional(element.as_ref(), in_arrow, uses);
            }
        }
        Expression::Object(o) => {
            for property in &o.properties {
                if let PropertyKey::Computed(key) = &property.key {
                    expression(key, in_arrow, uses);
                }
                expression(&property.value, in_arrow, uses);
            }
        }
        Expression::Binary(b) => {
            expression(&b.left, in_arrow, uses);
            expression(&b.right, in_arrow, uses);
        }
        Expression::Unary(u) => expression(&u.argument, in_arrow, uses),
        Expression::Assignment(a) => {
            uses.assigns_arguments |= is_arguments(&a.left);
            expression(&a.left, in_arrow, uses);
            expression(&a.right, in_arrow, uses);
        }
        Expression::Call(c) => {
            if matches!(c.callee.as_ref(), Expression::Identifier(id) if id.name == "eval") {
                // Eval code called in an arrow may use either.
                if in_arrow {
                    uses.this = true;
                    uses.arguments = true;
                }
                // Eval code may use `super`, which it finds through the
                // function's locals, as arrows do.
                uses.super_property = true;
                uses.super_call = true;
                uses.home = true;
            }
            expression(&c.callee, in_arrow, uses);
            for argument in &c.arguments {
                expression(argument, in_arrow, uses);
            }
        }
        Expression::Member(m) => {
            if matches!(m.object.as_ref(), Expression::Super) {
                uses.home = true;
                uses.super_property |= in_arrow;
                // A derived constructor's arrow reads its `this` too.
                uses.this |= in_arrow;
            }
            expression(&m.object, in_arrow, uses);
            if let MemberProperty::Expression(property) = &m.property {
                expression(property, in_arrow, uses);
            }
        }
        Expression::Conditional(c) => {
            expression(&c.test, in_arrow, uses);
            expression(&c.consequent, in_arrow, uses);
            expression(&c.alternate, in_arrow, uses);
        }
        Expression::New(n) => {
            expression(&n.callee, in_arrow, uses);
            for argument in &n.arguments {
                expression(argument, in_arrow, uses);
            }
        }
        Expression::Update(u) => {
            uses.assigns_arguments |= is_arguments(&u.argument);
            expression(&u.argument, in_arrow, uses);
        }
        Expression::Sequence(s) => {
            for expression_ in &s.expressions {
                expression(expression_, in_arrow, uses);
            }
        }
        Expression::TemplateLiteral(t) => {
            for expression_ in &t.expressions {
                expression(expression_, in_arrow, uses);
            }
        }
        Expression::TaggedTemplate(t) => {
            expression(&t.tag, in_arrow, uses);
            for expression_ in &t.quasi.expressions {
                expression(expression_, in_arrow, uses);
            }
        }
        Expression::Spread(e) => expression(e, in_arrow, uses),
        Expression::DestructuringAssignment(d) => {
            assignment_pattern(&d.pattern, in_arrow, uses);
            expression(&d.value, in_arrow, uses);
        }
        Expression::Yield(y) => optional(y.argument.as_ref(), in_arrow, uses),
        Expression::Await(e) => expression(e, in_arrow, uses),
    }
}

/// The parts of a class evaluated in the code around it: the heritage and
/// the computed keys. Its methods are functions of their own.
fn class_definition(class: &Class, in_arrow: bool, uses: &mut ArrowUses) {
    if let Some(heritage) = &class.super_class {
        expression(heritage, in_arrow, uses);
    }
    for member in &class.members {
        if let PropertyKey::Computed(key) = &member.key {
            expression(key, in_arrow, uses);
        }
    }
}

/// Whether `expr` is the name `arguments`.
fn is_arguments(expr: &Expression) -> bool {
    matches!(expr, Expression::Identifier(id) if id.name == "arguments")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Parser;

    fn uses(src: &str) -> ArrowUses {
        body_arrow_uses(&Parser::new(src).parse_program().unwrap().body)
    }

    #[test]
    fn test_body_arrow_uses_finds_this_and_arguments_in_arrows() {
        assert_eq!(
            uses("var f = () => this;"),
            ArrowUses {
                this: true,
                ..ArrowUses::default()
            }
        );
        assert_eq!(
            uses("g(() => () => [arguments, { a: this }]);"),
            ArrowUses {
                this: true,
                arguments: true,
                ..ArrowUses::default()
            }
        );
        assert!(uses("if (x) { for (;;) { h(() => { return this.y; }); } }").this);
        assert_eq!(
            uses("var e = () => eval(s);"),
            ArrowUses {
                this: true,
                arguments: true,
                super_property: true,
                super_call: true,
                home: true,
                ..ArrowUses::default()
            }
        );
    }

    #[test]
    fn test_body_arrow_uses_finds_assignments_to_arguments() {
        for src in [
            "arguments = 1;",
            "arguments++;",
            "if (x) { --arguments; }",
            "f(() => arguments += 1);",
            "for (arguments in o);",
        ] {
            assert!(uses(src).assigns_arguments, "{src}");
        }
        assert!(!uses("function g() { arguments = 1; }").assigns_arguments);
    }

    #[test]
    fn test_body_arrow_uses_ignores_other_code() {
        for src in [
            "",
            "this; arguments;",
            "var f = function () { return () => this; };",
            "function g() { return () => arguments; }",
            "var h = () => function () { return this; };",
            "var o = { get a() { return this; } };",
        ] {
            assert_eq!(uses(src), ArrowUses::default(), "{src}");
        }
    }
}
