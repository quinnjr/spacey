// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Finds the direct `eval` calls of a function body (ES5 15.1.2.1.1): calls
//! whose callee is the identifier `eval`. Whether such a call is direct is
//! settled at run time (the callee must be the realm's `eval`), but the
//! compiler prepares every function that might make one: its variables must
//! be reachable by name.

use crate::ast::{
    Expression, ForInLeft, ForInit, MemberProperty, PropertyKey, Statement, VariableDeclaration,
};

/// Whether `body` calls `eval` by name outside its nested functions.
pub(super) fn body_calls_eval(body: &[Statement]) -> bool {
    body.iter().any(statement)
}

/// Whether the expression body of an arrow function calls `eval` by name.
pub(super) fn expression_calls_eval(expr: &Expression) -> bool {
    expression(expr)
}

fn declaration(decl: &VariableDeclaration) -> bool {
    decl.declarations
        .iter()
        .any(|d| d.id.any_expression(expression) || d.init.as_ref().is_some_and(expression))
}

fn optional(expr: Option<&Expression>) -> bool {
    expr.is_some_and(expression)
}

fn statement(stmt: &Statement) -> bool {
    match stmt {
        Statement::VariableDeclaration(decl) => declaration(decl),
        Statement::FunctionDeclaration(_)
        | Statement::ParameterRest(_)
        | Statement::Break
        | Statement::BreakLabel(_)
        | Statement::Continue
        | Statement::ContinueLabel(_)
        | Statement::Debugger
        | Statement::Empty => false,
        Statement::Expression(e) => expression(&e.expression),
        Statement::Block(block) => body_calls_eval(&block.body),
        Statement::If(s) => {
            expression(&s.test)
                || statement(&s.consequent)
                || s.alternate.as_deref().is_some_and(statement)
        }
        Statement::Switch(s) => {
            expression(&s.discriminant)
                || s.cases
                    .iter()
                    .any(|c| optional(c.test.as_ref()) || body_calls_eval(&c.consequent))
        }
        Statement::While(s) => expression(&s.test) || statement(&s.body),
        Statement::DoWhile(s) => expression(&s.test) || statement(&s.body),
        Statement::For(s) => {
            let init = match &s.init {
                Some(ForInit::Declaration(decl)) => declaration(decl),
                Some(ForInit::Expression(e)) => expression(e),
                None => false,
            };
            init || optional(s.test.as_ref()) || optional(s.update.as_ref()) || statement(&s.body)
        }
        Statement::ForIn(s) => for_left(&s.left) || expression(&s.right) || statement(&s.body),
        Statement::ForOf(s) => for_left(&s.left) || expression(&s.right) || statement(&s.body),
        Statement::ParameterDefault(s) => expression(&s.value),
        Statement::ParameterPattern(s) => s.pattern.any_expression(expression),
        Statement::Return(s) => optional(s.argument.as_ref()),
        Statement::Throw(s) => expression(&s.argument),
        Statement::Try(s) => {
            body_calls_eval(&s.block.body)
                || s.handler.as_ref().is_some_and(|h| {
                    h.param
                        .as_ref()
                        .is_some_and(|p| p.any_expression(expression))
                        || body_calls_eval(&h.body.body)
                })
                || s.finalizer
                    .as_ref()
                    .is_some_and(|f| body_calls_eval(&f.body))
        }
        Statement::With(s) => expression(&s.object) || statement(&s.body),
        Statement::Labeled(s) => statement(&s.body),
    }
}

/// Whether the parts of a class evaluated in the code around it, its
/// heritage and computed keys, call `eval`.
fn class_definition(class: &crate::ast::Class) -> bool {
    class.super_class.as_deref().is_some_and(expression)
        || class
            .members
            .iter()
            .any(|m| matches!(&m.key, PropertyKey::Computed(k) if expression(k)))
}

fn for_left(left: &ForInLeft) -> bool {
    match left {
        ForInLeft::Declaration(decl) => declaration(decl),
        ForInLeft::Expression(e) => expression(e),
        ForInLeft::Pattern(p) => p.any_expression(expression),
    }
}

fn expression(expr: &Expression) -> bool {
    match expr {
        Expression::Literal(_)
        | Expression::Identifier(_)
        | Expression::This
        | Expression::NewTarget
        | Expression::Function(_)
        | Expression::Arrow(_)
        | Expression::Super => false,
        Expression::Class(class) => class_definition(class),
        Expression::SuperCall(arguments) => arguments.iter().any(expression),
        Expression::Array(a) => a.elements.iter().any(|e| optional(e.as_ref())),
        Expression::Object(o) => o.properties.iter().any(|p| {
            matches!(&p.key, PropertyKey::Computed(k) if expression(k)) || expression(&p.value)
        }),
        Expression::Binary(b) => expression(&b.left) || expression(&b.right),
        Expression::Unary(u) => expression(&u.argument),
        Expression::Assignment(a) => expression(&a.left) || expression(&a.right),
        Expression::Call(c) => {
            matches!(c.callee.as_ref(), Expression::Identifier(id) if id.name == "eval")
                || expression(&c.callee)
                || c.arguments.iter().any(expression)
        }
        Expression::Member(m) => {
            expression(&m.object)
                || matches!(&m.property, MemberProperty::Expression(p) if expression(p))
        }
        Expression::Conditional(c) => {
            expression(&c.test) || expression(&c.consequent) || expression(&c.alternate)
        }
        Expression::New(n) => expression(&n.callee) || n.arguments.iter().any(expression),
        Expression::Update(u) => expression(&u.argument),
        Expression::Sequence(s) => s.expressions.iter().any(expression),
        Expression::TemplateLiteral(t) => t.expressions.iter().any(expression),
        // A tag named `eval` is no direct eval (ES2015 12.3.4.1).
        Expression::TaggedTemplate(t) => {
            expression(&t.tag) || t.quasi.expressions.iter().any(expression)
        }
        Expression::Spread(e) => expression(e),
        Expression::DestructuringAssignment(d) => {
            d.pattern.any_expression(expression) || expression(&d.value)
        }
        Expression::Yield(y) => y.argument.as_ref().is_some_and(expression),
        Expression::Await(e) => expression(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Parser;

    fn calls_eval(src: &str) -> bool {
        body_calls_eval(&Parser::new(src).parse_program().unwrap().body)
    }

    #[test]
    fn test_body_calls_eval_finds_calls_by_name() {
        for src in [
            "eval('1');",
            "var a = eval('1');",
            "if (x) { for (;;) { return [eval(s)]; } }",
            "try {} catch (e) {} finally { f(eval(s)); }",
            "switch (x) { case 1: eval(s); }",
            "with (o) eval(s);",
            "label: while (eval(s)) {}",
            "for (k in eval(s)) {}",
            "x = { a: eval(s) };",
            "new F(a ? b : eval(s));",
            "o[eval(s)]++;",
            "throw eval(s);",
            "do {} while (eval(s));",
        ] {
            assert!(calls_eval(src), "{src}");
        }
    }

    #[test]
    fn test_body_calls_eval_ignores_other_code() {
        for src in [
            "",
            "eval;",
            "o.eval(s);",
            "(0, eval)(s);",
            "function f() { eval(s); }",
            "var g = function () { eval(s); };",
            "var h = () => eval(s);",
            "evaluate(s);",
            "break_: ;",
        ] {
            assert!(!calls_eval(src), "{src}");
        }
    }

    #[test]
    fn test_expression_calls_eval() {
        let program = Parser::new("(() => eval(s));").parse_program().unwrap();
        let Statement::Expression(e) = &program.body[0] else {
            panic!("an expression statement");
        };
        let Expression::Arrow(arrow) = &e.expression else {
            panic!("an arrow");
        };
        let crate::ast::ArrowBody::Expression(body) = &arrow.body else {
            panic!("an expression body");
        };
        assert!(expression_calls_eval(body));
        assert!(!expression_calls_eval(&e.expression));
    }
}
