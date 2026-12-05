//! Qualifies references to a TypeScript namespace's exports.
//!
//! `tsc` keeps an exported variable of a namespace only as a property of
//! the namespace object, and rewrites every reference to it, and to any
//! name exported by another declaration of the same namespace, as a
//! property access: in `namespace N { export var x = 0; function f() {
//! x++; } }` the `x++` becomes `N.x++`. That keeps the namespace object
//! and the code inside it in agreement, and lets merged declarations of a
//! namespace see each other's exports. [`ExportQualifier`] does that
//! rewrite on the lowered body of a namespace, leaving alone the names
//! that a local declaration, parameter or catch clause shadows.

use std::collections::HashSet;

use crate::ast::*;

/// Rewrites references to exported names as members of the namespace.
pub(super) struct ExportQualifier<'a> {
    namespace: &'a Identifier,
    /// The exported names, as the union of these sets.
    exports: &'a [&'a HashSet<String>],
    /// The names declared by each enclosing scope, innermost last.
    scopes: Vec<HashSet<String>>,
}

impl<'a> ExportQualifier<'a> {
    pub(super) fn new(namespace: &'a Identifier, exports: &'a [&'a HashSet<String>]) -> Self {
        Self {
            namespace,
            exports,
            scopes: Vec::new(),
        }
    }

    /// Qualifies the statements of a namespace body, whose own local
    /// declarations shadow the exports.
    pub(super) fn qualify_body(&mut self, body: &mut [Statement]) {
        if self.exports.iter().all(|set| set.is_empty()) {
            return;
        }
        // The namespace object is the parameter of the body's function.
        let namespace = self.namespace.clone();
        self.function(std::slice::from_ref(&namespace), body);
    }

    /// Qualifies an expression outside any function, such as the value of
    /// an enum member, in which a member's name refers to the member.
    pub(super) fn qualify_expression(&mut self, expression: &mut Expression) {
        self.expression(expression);
    }

    fn function(&mut self, params: &[Identifier], body: &mut [Statement]) {
        let mut scope: HashSet<String> = params.iter().map(|p| p.name.clone()).collect();
        hoisted_names(body, &mut scope);
        lexical_names(body, &mut scope);
        self.scopes.push(scope);
        self.statements(body);
        self.scopes.pop();
    }

    fn block(&mut self, body: &mut [Statement]) {
        let mut scope = HashSet::new();
        lexical_names(body, &mut scope);
        self.scopes.push(scope);
        self.statements(body);
        self.scopes.pop();
    }

    fn is_export(&self, name: &str) -> bool {
        self.exports.iter().any(|set| set.contains(name))
            && !self.scopes.iter().any(|scope| scope.contains(name))
    }

    fn statements(&mut self, statements: &mut [Statement]) {
        for statement in statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &mut Statement) {
        match statement {
            Statement::VariableDeclaration(declaration) => self.declaration(declaration),
            Statement::FunctionDeclaration(function) => {
                self.function(&function.params, &mut function.body);
            }
            Statement::Expression(statement) => self.expression(&mut statement.expression),
            Statement::Block(block) => self.block(&mut block.body),
            Statement::If(statement) => {
                self.expression(&mut statement.test);
                self.statement(&mut statement.consequent);
                if let Some(alternate) = &mut statement.alternate {
                    self.statement(alternate);
                }
            }
            Statement::Switch(statement) => {
                self.expression(&mut statement.discriminant);
                // The cases share one block scope.
                let mut scope = HashSet::new();
                for case in &statement.cases {
                    lexical_names(&case.consequent, &mut scope);
                }
                self.scopes.push(scope);
                for case in &mut statement.cases {
                    if let Some(test) = &mut case.test {
                        self.expression(test);
                    }
                    self.statements(&mut case.consequent);
                }
                self.scopes.pop();
            }
            Statement::While(statement) => {
                self.expression(&mut statement.test);
                self.statement(&mut statement.body);
            }
            Statement::DoWhile(statement) => {
                self.statement(&mut statement.body);
                self.expression(&mut statement.test);
            }
            Statement::For(statement) => {
                let mut scope = HashSet::new();
                if let Some(ForInit::Declaration(declaration)) = &statement.init
                    && declaration.kind != VariableKind::Var
                {
                    declared_names(declaration, &mut scope);
                }
                self.scopes.push(scope);
                match &mut statement.init {
                    Some(ForInit::Declaration(declaration)) => self.declaration(declaration),
                    Some(ForInit::Expression(expression)) => self.expression(expression),
                    None => {}
                }
                if let Some(test) = &mut statement.test {
                    self.expression(test);
                }
                if let Some(update) = &mut statement.update {
                    self.expression(update);
                }
                self.statement(&mut statement.body);
                self.scopes.pop();
            }
            Statement::ForIn(statement) => {
                self.for_in(
                    &mut statement.left,
                    &mut statement.right,
                    &mut statement.body,
                );
            }
            Statement::ForOf(statement) => {
                self.for_in(
                    &mut statement.left,
                    &mut statement.right,
                    &mut statement.body,
                );
            }
            Statement::Return(statement) => {
                if let Some(argument) = &mut statement.argument {
                    self.expression(argument);
                }
            }
            Statement::Throw(statement) => self.expression(&mut statement.argument),
            Statement::Try(statement) => {
                self.block(&mut statement.block.body);
                if let Some(handler) = &mut statement.handler {
                    let mut scope = HashSet::new();
                    if let Some(param) = &handler.param {
                        scope.insert(param.name.clone());
                    }
                    self.scopes.push(scope);
                    self.block(&mut handler.body.body);
                    self.scopes.pop();
                }
                if let Some(finalizer) = &mut statement.finalizer {
                    self.block(&mut finalizer.body);
                }
            }
            Statement::With(statement) => {
                self.expression(&mut statement.object);
                self.statement(&mut statement.body);
            }
            Statement::Labeled(statement) => self.statement(&mut statement.body),
            Statement::Break
            | Statement::BreakLabel(_)
            | Statement::Continue
            | Statement::ContinueLabel(_)
            | Statement::Debugger
            | Statement::Empty => {}
        }
    }

    fn for_in(&mut self, left: &mut ForInLeft, right: &mut Expression, body: &mut Statement) {
        let mut scope = HashSet::new();
        if let ForInLeft::Declaration(declaration) = &left
            && declaration.kind != VariableKind::Var
        {
            declared_names(declaration, &mut scope);
        }
        self.scopes.push(scope);
        match left {
            ForInLeft::Declaration(declaration) => self.declaration(declaration),
            ForInLeft::Expression(expression) => self.expression(expression),
        }
        self.expression(right);
        self.statement(body);
        self.scopes.pop();
    }

    fn declaration(&mut self, declaration: &mut VariableDeclaration) {
        for declarator in &mut declaration.declarations {
            if let Some(init) = &mut declarator.init {
                self.expression(init);
            }
        }
    }

    fn expression(&mut self, expression: &mut Expression) {
        match expression {
            Expression::Identifier(id) => {
                if self.is_export(&id.name) {
                    let property = id.clone();
                    *expression = Expression::Member(MemberExpression {
                        object: Box::new(Expression::Identifier(self.namespace.clone())),
                        property: MemberProperty::Identifier(property),
                        computed: false,
                    });
                }
            }
            Expression::Literal(_) | Expression::This => {}
            Expression::Array(array) => {
                for element in array.elements.iter_mut().flatten() {
                    self.expression(element);
                }
            }
            Expression::Object(object) => {
                for property in &mut object.properties {
                    if let PropertyKey::Computed(key) = &mut property.key {
                        self.expression(key);
                    }
                    self.expression(&mut property.value);
                }
            }
            Expression::Binary(binary) => {
                self.expression(&mut binary.left);
                self.expression(&mut binary.right);
            }
            Expression::Unary(unary) => self.expression(&mut unary.argument),
            Expression::Assignment(assignment) => {
                self.expression(&mut assignment.left);
                self.expression(&mut assignment.right);
            }
            Expression::Call(call) => {
                self.expression(&mut call.callee);
                self.expressions(&mut call.arguments);
            }
            Expression::New(new) => {
                self.expression(&mut new.callee);
                self.expressions(&mut new.arguments);
            }
            Expression::Member(member) => {
                self.expression(&mut member.object);
                if let MemberProperty::Expression(property) = &mut member.property {
                    self.expression(property);
                }
            }
            Expression::Conditional(conditional) => {
                self.expression(&mut conditional.test);
                self.expression(&mut conditional.consequent);
                self.expression(&mut conditional.alternate);
            }
            Expression::Function(function) => {
                // A named function expression binds its name inside itself.
                let mut scope = HashSet::new();
                if let Some(id) = &function.id {
                    scope.insert(id.name.clone());
                }
                self.scopes.push(scope);
                self.function(&function.params, &mut function.body);
                self.scopes.pop();
            }
            Expression::Arrow(arrow) => match &mut arrow.body {
                ArrowBody::Block(body) => self.function(&arrow.params, body),
                ArrowBody::Expression(body) => {
                    self.scopes
                        .push(arrow.params.iter().map(|p| p.name.clone()).collect());
                    self.expression(body);
                    self.scopes.pop();
                }
            },
            Expression::Update(update) => self.expression(&mut update.argument),
            Expression::Sequence(sequence) => self.expressions(&mut sequence.expressions),
        }
    }

    fn expressions(&mut self, expressions: &mut [Expression]) {
        for expression in expressions {
            self.expression(expression);
        }
    }
}

/// Adds the names a declaration declares to `names`.
fn declared_names(declaration: &VariableDeclaration, names: &mut HashSet<String>) {
    names.extend(declaration.declarations.iter().map(|d| d.id.name.clone()));
}

/// Adds the names that `var` and function declarations in `body`, outside
/// nested functions, declare in the enclosing function scope.
fn hoisted_names(body: &[Statement], names: &mut HashSet<String>) {
    for statement in body {
        hoisted_names_of(statement, names);
    }
}

fn hoisted_names_of(statement: &Statement, names: &mut HashSet<String>) {
    match statement {
        Statement::VariableDeclaration(declaration) => {
            if declaration.kind == VariableKind::Var {
                declared_names(declaration, names);
            }
        }
        Statement::FunctionDeclaration(function) => {
            names.insert(function.id.name.clone());
        }
        Statement::Block(block) => hoisted_names(&block.body, names),
        Statement::If(statement) => {
            hoisted_names_of(&statement.consequent, names);
            if let Some(alternate) = &statement.alternate {
                hoisted_names_of(alternate, names);
            }
        }
        Statement::Switch(statement) => {
            for case in &statement.cases {
                hoisted_names(&case.consequent, names);
            }
        }
        Statement::While(statement) => hoisted_names_of(&statement.body, names),
        Statement::DoWhile(statement) => hoisted_names_of(&statement.body, names),
        Statement::For(statement) => {
            if let Some(ForInit::Declaration(declaration)) = &statement.init
                && declaration.kind == VariableKind::Var
            {
                declared_names(declaration, names);
            }
            hoisted_names_of(&statement.body, names);
        }
        Statement::ForIn(ForInStatement { left, body, .. })
        | Statement::ForOf(ForOfStatement { left, body, .. }) => {
            if let ForInLeft::Declaration(declaration) = left
                && declaration.kind == VariableKind::Var
            {
                declared_names(declaration, names);
            }
            hoisted_names_of(body, names);
        }
        Statement::Try(statement) => {
            hoisted_names(&statement.block.body, names);
            if let Some(handler) = &statement.handler {
                hoisted_names(&handler.body.body, names);
            }
            if let Some(finalizer) = &statement.finalizer {
                hoisted_names(&finalizer.body, names);
            }
        }
        Statement::With(statement) => hoisted_names_of(&statement.body, names),
        Statement::Labeled(statement) => hoisted_names_of(&statement.body, names),
        Statement::Expression(_)
        | Statement::Return(_)
        | Statement::Break
        | Statement::BreakLabel(_)
        | Statement::Continue
        | Statement::ContinueLabel(_)
        | Statement::Throw(_)
        | Statement::Debugger
        | Statement::Empty => {}
    }
}

/// Adds the names that `let` and `const` declarations directly in `body`
/// declare in its block scope.
fn lexical_names(body: &[Statement], names: &mut HashSet<String>) {
    for statement in body {
        if let Statement::VariableDeclaration(declaration) = statement
            && declaration.kind != VariableKind::Var
        {
            declared_names(declaration, names);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Parser;

    fn qualified(source: &str, exports: &[&str]) -> Vec<Statement> {
        let mut body = Parser::new(source).parse_program().unwrap().body;
        let namespace = Identifier { name: "N".into() };
        let exports: HashSet<String> = exports.iter().map(|name| (*name).to_owned()).collect();
        ExportQualifier::new(&namespace, &[&exports]).qualify_body(&mut body);
        body
    }

    fn expression(statement: &Statement) -> &Expression {
        match statement {
            Statement::Expression(statement) => &statement.expression,
            other => panic!("expected an expression statement, got {other:?}"),
        }
    }

    fn is_qualified(expression: &Expression, name: &str) -> bool {
        matches!(
            expression,
            Expression::Member(MemberExpression {
                object,
                property: MemberProperty::Identifier(property),
                computed: false,
            }) if matches!(&**object, Expression::Identifier(id) if id.name == "N")
                && property.name == name
        )
    }

    #[test]
    fn test_qualify_body_rewrites_exported_reference() {
        let body = qualified("x; y;", &["x"]);
        assert!(is_qualified(expression(&body[0]), "x"));
        assert!(matches!(expression(&body[1]), Expression::Identifier(id) if id.name == "y"));
    }

    #[test]
    fn test_qualify_body_leaves_shadowed_names() {
        let body = qualified("function f(x) { return x; } var y; y;", &["x", "y", "f"]);
        let Statement::FunctionDeclaration(function) = &body[0] else {
            panic!("expected a function");
        };
        let Statement::Return(ReturnStatement {
            argument: Some(argument),
            ..
        }) = &function.body[0]
        else {
            panic!("expected a return");
        };
        assert!(matches!(argument, Expression::Identifier(_)));
        assert!(matches!(expression(&body[2]), Expression::Identifier(_)));
    }

    #[test]
    fn test_qualify_body_leaves_namespace_parameter() {
        let body = qualified("N;", &["N"]);
        assert!(matches!(expression(&body[0]), Expression::Identifier(id) if id.name == "N"));
    }

    #[test]
    fn test_qualify_body_respects_block_scoped_declarations() {
        let body = qualified("{ let x = 1; x; } x;", &["x"]);
        let Statement::Block(block) = &body[0] else {
            panic!("expected a block");
        };
        assert!(matches!(
            expression(&block.body[1]),
            Expression::Identifier(_)
        ));
        assert!(is_qualified(expression(&body[1]), "x"));
    }

    #[test]
    fn test_qualify_body_without_exports_changes_nothing() {
        let body = qualified("x;", &[]);
        assert!(matches!(expression(&body[0]), Expression::Identifier(_)));
    }
}
