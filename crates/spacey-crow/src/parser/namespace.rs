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

use std::collections::{HashMap, HashSet};

use crate::Error;
use crate::ast::*;
use crate::stack_budget::{self, InterruptPoll};

use super::parser::NESTING_TOO_DEEP;

/// Rewrites references to exported names as members of the namespace.
pub(super) struct ExportQualifier<'a, 'i> {
    /// The namespaces whose exports are rewritten, innermost first: each
    /// one's object, and its exported names as the union of the sets. A
    /// name goes to the first namespace that exports it.
    layers: Vec<(&'a Identifier, &'a [&'a HashSet<String>])>,
    /// The names declared by each enclosing scope, innermost last.
    scopes: Vec<HashSet<String>>,
    /// Stack bytes the rewrite may use, as the parser's (see
    /// [`crate::stack_budget`]).
    stack_budget: usize,
    /// The parser's interrupt check, polled as the rewrite goes.
    interrupt: &'a mut InterruptPoll<'i>,
    /// Names to rewrite as other names, rather than as members: each name
    /// and the variable that stands for it.
    renames: Option<&'a HashMap<String, Identifier>>,
}

impl<'a, 'i> ExportQualifier<'a, 'i> {
    pub(super) fn new(
        namespace: &'a Identifier,
        exports: &'a [&'a HashSet<String>],
        stack_budget: usize,
        interrupt: &'a mut InterruptPoll<'i>,
    ) -> Self {
        Self {
            layers: vec![(namespace, exports)],
            scopes: Vec::new(),
            stack_budget,
            interrupt,
            renames: None,
        }
    }

    /// A rewrite of each of the names in `renames` as the variable that
    /// stands for it: the enums a block declares (see
    /// [`ExportQualifier::qualify_block`]).
    pub(super) fn renaming(
        renames: &'a HashMap<String, Identifier>,
        stack_budget: usize,
        interrupt: &'a mut InterruptPoll<'i>,
    ) -> Self {
        Self {
            layers: Vec::new(),
            scopes: Vec::new(),
            stack_budget,
            interrupt,
            renames: Some(renames),
        }
    }

    /// Rewrites the statements of a block, whose own `let` and `const`
    /// declarations shadow the names.
    ///
    /// # Errors
    ///
    /// A `SyntaxError` when the block nests deeper than the stack budget.
    pub(super) fn qualify_block(&mut self, body: &mut [Statement]) -> Result<(), Error> {
        self.block(body)
    }

    /// Adds a namespace enclosing the ones already added, whose object is
    /// `namespace`, and whose exports, the union of `exports`, are
    /// rewritten when no inner namespace exports the name: the outer
    /// names of a dotted declaration, `namespace A.B { ... }`.
    pub(super) fn add_outer(
        &mut self,
        namespace: &'a Identifier,
        exports: &'a [&'a HashSet<String>],
    ) {
        self.layers.push((namespace, exports));
    }

    /// Qualifies the statements of a namespace body, whose own local
    /// declarations shadow the exports.
    ///
    /// # Errors
    ///
    /// A `SyntaxError` when the body nests deeper than the stack budget.
    #[cfg(test)]
    pub(super) fn qualify_body(&mut self, body: &mut [Statement]) -> Result<(), Error> {
        self.qualify_body_with_locals(body, &HashSet::new())
    }

    /// [`ExportQualifier::qualify_body`], with `locals` shadowing the
    /// exports in this body as its declarations do: the names an `export
    /// declare` declares other than variables, which `tsc` leaves bare.
    ///
    /// # Errors
    ///
    /// A `SyntaxError` when the body nests deeper than the stack budget.
    pub(super) fn qualify_body_with_locals(
        &mut self,
        body: &mut [Statement],
        locals: &HashSet<String>,
    ) -> Result<(), Error> {
        if self
            .layers
            .iter()
            .all(|(_, exports)| exports.iter().all(|set| set.is_empty()))
        {
            return Ok(());
        }
        // The namespace object is the parameter of the body's function.
        let namespace = self.layers[0].0.clone();
        let mut scope: HashSet<String> = locals.clone();
        scope.insert(namespace.name.clone());
        hoisted_names(body, &mut scope);
        lexical_names(body, &mut scope);
        self.scoped(scope, |this| this.statements(body))
    }

    /// Qualifies an expression outside any function, such as the value of
    /// an enum member, in which a member's name refers to the member.
    ///
    /// # Errors
    ///
    /// A `SyntaxError` when the expression nests deeper than the stack
    /// budget.
    pub(super) fn qualify_expression(&mut self, expression: &mut Expression) -> Result<(), Error> {
        self.expression(expression)
    }

    fn guard_stack(&mut self) -> Result<(), Error> {
        self.interrupt.poll()?;
        if stack_budget::exceeds(self.stack_budget) {
            return Err(Error::SyntaxError(NESTING_TOO_DEEP.into()));
        }
        Ok(())
    }

    fn function(&mut self, params: &[Identifier], body: &mut [Statement]) -> Result<(), Error> {
        let scope: HashSet<String> = params.iter().map(|p| p.name.clone()).collect();
        self.scoped(scope, |this| {
            // The default values do not see the body's declarations.
            for statement in body.iter_mut() {
                if let Statement::ParameterDefault(default) = statement {
                    this.expression(&mut default.value)?;
                }
            }
            let mut scope = HashSet::new();
            hoisted_names(body, &mut scope);
            lexical_names(body, &mut scope);
            this.scoped(scope, |this| this.statements(body))
        })
    }

    fn block(&mut self, body: &mut [Statement]) -> Result<(), Error> {
        let mut scope = HashSet::new();
        lexical_names(body, &mut scope);
        self.scoped(scope, |this| this.statements(body))
    }

    /// Runs `f` with `scope` as the innermost scope.
    fn scoped(
        &mut self,
        scope: HashSet<String>,
        f: impl FnOnce(&mut Self) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.scopes.push(scope);
        let result = f(self);
        self.scopes.pop();
        result
    }

    /// The variable that stands for `name`, unless a local declaration
    /// shadows it.
    fn renamed(&self, name: &str) -> Option<&'a Identifier> {
        let renames: &'a HashMap<String, Identifier> = self.renames?;
        let variable = renames.get(name)?;
        if self.scopes.iter().any(|scope| scope.contains(name)) {
            return None;
        }
        Some(variable)
    }

    /// The object of the namespace that exports `name`, unless a local
    /// declaration shadows it.
    fn exporter(&self, name: &str) -> Option<&'a Identifier> {
        if self.scopes.iter().any(|scope| scope.contains(name)) {
            return None;
        }
        self.layers
            .iter()
            .find(|(_, exports)| exports.iter().any(|set| set.contains(name)))
            .map(|(namespace, _)| *namespace)
    }

    fn statements(&mut self, statements: &mut [Statement]) -> Result<(), Error> {
        for statement in statements {
            self.statement(statement)?;
        }
        Ok(())
    }

    fn statement(&mut self, statement: &mut Statement) -> Result<(), Error> {
        self.guard_stack()?;
        match statement {
            Statement::VariableDeclaration(declaration) => self.declaration(declaration),
            Statement::FunctionDeclaration(function) => {
                self.function(&function.params, &mut function.body)
            }
            Statement::Expression(statement) => self.expression(&mut statement.expression),
            Statement::Block(block) => self.block(&mut block.body),
            Statement::If(statement) => {
                self.expression(&mut statement.test)?;
                self.statement(&mut statement.consequent)?;
                if let Some(alternate) = &mut statement.alternate {
                    self.statement(alternate)?;
                }
                Ok(())
            }
            Statement::Switch(statement) => {
                self.expression(&mut statement.discriminant)?;
                // The cases share one block scope.
                let mut scope = HashSet::new();
                for case in &statement.cases {
                    lexical_names(&case.consequent, &mut scope);
                }
                self.scoped(scope, |this| {
                    for case in &mut statement.cases {
                        if let Some(test) = &mut case.test {
                            this.expression(test)?;
                        }
                        this.statements(&mut case.consequent)?;
                    }
                    Ok(())
                })
            }
            Statement::While(statement) => {
                self.expression(&mut statement.test)?;
                self.statement(&mut statement.body)
            }
            Statement::DoWhile(statement) => {
                self.statement(&mut statement.body)?;
                self.expression(&mut statement.test)
            }
            Statement::For(statement) => {
                let mut scope = HashSet::new();
                if let Some(ForInit::Declaration(declaration)) = &statement.init
                    && declaration.kind != VariableKind::Var
                {
                    declared_names(declaration, &mut scope);
                }
                self.scoped(scope, |this| {
                    match &mut statement.init {
                        Some(ForInit::Declaration(declaration)) => this.declaration(declaration)?,
                        Some(ForInit::Expression(expression)) => this.expression(expression)?,
                        None => {}
                    }
                    if let Some(test) = &mut statement.test {
                        this.expression(test)?;
                    }
                    if let Some(update) = &mut statement.update {
                        this.expression(update)?;
                    }
                    this.statement(&mut statement.body)
                })
            }
            Statement::ForIn(statement) => self.for_in(
                &mut statement.left,
                &mut statement.right,
                &mut statement.body,
            ),
            Statement::ForOf(statement) => self.for_in(
                &mut statement.left,
                &mut statement.right,
                &mut statement.body,
            ),
            Statement::Return(statement) => match &mut statement.argument {
                Some(argument) => self.expression(argument),
                None => Ok(()),
            },
            Statement::Throw(statement) => self.expression(&mut statement.argument),
            // Visited before the body (see `function`).
            Statement::ParameterDefault(_) => Ok(()),
            Statement::Try(statement) => {
                self.block(&mut statement.block.body)?;
                if let Some(handler) = &mut statement.handler {
                    let mut scope = HashSet::new();
                    if let Some(param) = &handler.param {
                        scope.insert(param.name.clone());
                    }
                    self.scoped(scope, |this| this.block(&mut handler.body.body))?;
                }
                if let Some(finalizer) = &mut statement.finalizer {
                    self.block(&mut finalizer.body)?;
                }
                Ok(())
            }
            Statement::With(statement) => {
                self.expression(&mut statement.object)?;
                self.statement(&mut statement.body)
            }
            Statement::Labeled(statement) => self.statement(&mut statement.body),
            Statement::Break
            | Statement::BreakLabel(_)
            | Statement::Continue
            | Statement::ContinueLabel(_)
            | Statement::Debugger
            | Statement::Empty => Ok(()),
        }
    }

    fn for_in(
        &mut self,
        left: &mut ForInLeft,
        right: &mut Expression,
        body: &mut Statement,
    ) -> Result<(), Error> {
        let mut scope = HashSet::new();
        if let ForInLeft::Declaration(declaration) = &left
            && declaration.kind != VariableKind::Var
        {
            declared_names(declaration, &mut scope);
        }
        self.scoped(scope, |this| {
            match left {
                ForInLeft::Declaration(declaration) => this.declaration(declaration)?,
                ForInLeft::Expression(expression) => this.expression(expression)?,
            }
            this.expression(right)?;
            this.statement(body)
        })
    }

    fn declaration(&mut self, declaration: &mut VariableDeclaration) -> Result<(), Error> {
        for declarator in &mut declaration.declarations {
            if let Some(init) = &mut declarator.init {
                self.expression(init)?;
            }
        }
        Ok(())
    }

    /// Qualifies an expression. The left-leaning chains the parser builds
    /// without recursing (`a + b + c`, `a.b.c`, `f()()`) are walked down
    /// their spine in a loop, so they cost no stack either.
    fn expression(&mut self, mut expression: &mut Expression) -> Result<(), Error> {
        self.guard_stack()?;
        loop {
            if let Expression::Identifier(id) = &*expression {
                if let Some(variable) = self.renamed(&id.name) {
                    *expression = Expression::Identifier(variable.clone());
                    return Ok(());
                }
                if let Some(namespace) = self.exporter(&id.name) {
                    let property = id.clone();
                    *expression = Expression::Member(MemberExpression {
                        object: Box::new(Expression::Identifier(namespace.clone())),
                        property: MemberProperty::Identifier(property),
                        computed: false,
                    });
                }
                return Ok(());
            }
            match expression {
                Expression::Binary(binary) => {
                    self.expression(&mut binary.right)?;
                    expression = &mut binary.left;
                }
                Expression::Member(member) => {
                    if let MemberProperty::Expression(property) = &mut member.property {
                        self.expression(property)?;
                    }
                    expression = &mut member.object;
                }
                Expression::Call(call) => {
                    self.expressions(&mut call.arguments)?;
                    expression = &mut call.callee;
                }
                other => return self.compound_expression(other),
            }
        }
    }

    fn compound_expression(&mut self, expression: &mut Expression) -> Result<(), Error> {
        match expression {
            Expression::Identifier(_)
            | Expression::Binary(_)
            | Expression::Member(_)
            | Expression::Call(_) => self.expression(expression),
            Expression::Literal(_) | Expression::This => Ok(()),
            Expression::Array(array) => {
                for element in array.elements.iter_mut().flatten() {
                    self.expression(element)?;
                }
                Ok(())
            }
            Expression::Object(object) => {
                for property in &mut object.properties {
                    if let PropertyKey::Computed(key) = &mut property.key {
                        self.expression(key)?;
                    }
                    self.expression(&mut property.value)?;
                }
                Ok(())
            }
            Expression::Unary(unary) => self.expression(&mut unary.argument),
            Expression::Assignment(assignment) => {
                self.expression(&mut assignment.left)?;
                self.expression(&mut assignment.right)
            }
            Expression::New(new) => {
                self.expression(&mut new.callee)?;
                self.expressions(&mut new.arguments)
            }
            Expression::Conditional(conditional) => {
                self.expression(&mut conditional.test)?;
                self.expression(&mut conditional.consequent)?;
                self.expression(&mut conditional.alternate)
            }
            Expression::Function(function) => {
                // A named function expression binds its name inside itself.
                let mut scope = HashSet::new();
                if let Some(id) = &function.id {
                    scope.insert(id.name.clone());
                }
                self.scoped(scope, |this| {
                    this.function(&function.params, &mut function.body)
                })
            }
            Expression::Arrow(arrow) => match &mut arrow.body {
                ArrowBody::Block(body) => self.function(&arrow.params, body),
                ArrowBody::Expression(body) => {
                    let scope = arrow.params.iter().map(|p| p.name.clone()).collect();
                    self.scoped(scope, |this| this.expression(body))
                }
            },
            Expression::Update(update) => self.expression(&mut update.argument),
            Expression::Sequence(sequence) => self.expressions(&mut sequence.expressions),
        }
    }

    fn expressions(&mut self, expressions: &mut [Expression]) -> Result<(), Error> {
        for expression in expressions {
            self.expression(expression)?;
        }
        Ok(())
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
        | Statement::ParameterDefault(_)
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
        let mut interrupt = InterruptPoll::default();
        ExportQualifier::new(&namespace, &[&exports], usize::MAX, &mut interrupt)
            .qualify_body(&mut body)
            .unwrap();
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
