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
use crate::compiler::codegen::{declarations, has_use_strict};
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
    /// Whether the code being rewritten is strict, where a block's
    /// functions are its own.
    strict: bool,
}

impl<'a, 'i> ExportQualifier<'a, 'i> {
    pub(super) fn new(
        namespace: &'a Identifier,
        exports: &'a [&'a HashSet<String>],
        stack_budget: usize,
        strict: bool,
        interrupt: &'a mut InterruptPoll<'i>,
    ) -> Self {
        Self {
            layers: vec![(namespace, exports)],
            scopes: Vec::new(),
            stack_budget,
            interrupt,
            renames: None,
            strict,
        }
    }

    /// A rewrite of each of the names in `renames` as the variable that
    /// stands for it: the enums a block declares (see
    /// [`ExportQualifier::qualify_block`]).
    pub(super) fn renaming(
        renames: &'a HashMap<String, Identifier>,
        stack_budget: usize,
        strict: bool,
        interrupt: &'a mut InterruptPoll<'i>,
    ) -> Self {
        Self {
            layers: Vec::new(),
            scopes: Vec::new(),
            stack_budget,
            interrupt,
            renames: Some(renames),
            strict,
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
        body_names(body, self.strict, &mut scope);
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
        let mut scope: HashSet<String> = params.iter().map(|p| p.name.clone()).collect();
        for statement in body.iter() {
            if let Statement::ParameterPattern(p) = statement {
                scope.extend(p.pattern.bound_names().into_iter().map(|n| n.name.clone()));
            }
        }
        // Its directive makes its default values strict code too.
        let outer_strict = self.strict;
        self.strict |= has_use_strict(body);
        let result = self.scoped(scope, |this| {
            // The default values do not see the body's declarations.
            for statement in body.iter_mut() {
                match statement {
                    Statement::ParameterDefault(default) => this.expression(&mut default.value)?,
                    Statement::ParameterPattern(p) => this.pattern(&mut p.pattern)?,
                    _ => {}
                }
            }
            let mut scope = HashSet::new();
            body_names(body, this.strict, &mut scope);
            this.scoped(scope, |this| this.statements(body))
        });
        self.strict = outer_strict;
        result
    }

    fn block(&mut self, body: &mut [Statement]) -> Result<(), Error> {
        let mut scope = HashSet::new();
        block_names(body, &mut scope);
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
                self.branch(&mut statement.consequent)?;
                if let Some(alternate) = &mut statement.alternate {
                    self.branch(alternate)?;
                }
                Ok(())
            }
            Statement::Switch(statement) => {
                self.expression(&mut statement.discriminant)?;
                // The cases share one block scope.
                let mut scope = HashSet::new();
                for case in &statement.cases {
                    block_names(&case.consequent, &mut scope);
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
            Statement::ParameterDefault(_)
            | Statement::ParameterRest(_)
            | Statement::ParameterPattern(_) => Ok(()),
            Statement::Try(statement) => {
                self.block(&mut statement.block.body)?;
                if let Some(handler) = &mut statement.handler {
                    let mut scope = HashSet::new();
                    if let Some(param) = &handler.param {
                        scope.extend(param.bound_names().into_iter().map(|n| n.name.clone()));
                    }
                    // The pattern's defaults and keys see its own names,
                    // as a function's parameters do.
                    self.scoped(scope, |this| {
                        if let Some(param) = &mut handler.param {
                            this.pattern(param)?;
                        }
                        this.block(&mut handler.body.body)
                    })?;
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

    /// The branch of an `if`: a function declaration there is in a block
    /// of its own (Annex B.3.4).
    fn branch(&mut self, statement: &mut Statement) -> Result<(), Error> {
        if matches!(statement, Statement::FunctionDeclaration(_)) {
            self.block(std::slice::from_mut(statement))
        } else {
            self.statement(statement)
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
                ForInLeft::Pattern(pattern) => this.pattern_of(pattern, false)?,
            }
            this.expression(right)?;
            this.statement(body)
        })
    }

    fn declaration(&mut self, declaration: &mut VariableDeclaration) -> Result<(), Error> {
        for declarator in &mut declaration.declarations {
            self.pattern(&mut declarator.id)?;
            if let Some(init) = &mut declarator.init {
                self.expression(init)?;
            }
        }
        Ok(())
    }

    /// Qualifies the expressions of a destructuring binding pattern: its
    /// computed keys and default values, but not the names it declares.
    fn pattern(&mut self, pattern: &mut Pattern) -> Result<(), Error> {
        self.pattern_of(pattern, true)
    }

    /// Qualifies the expressions of a destructuring pattern; a name an
    /// assignment pattern (not `binding`) assigns to is qualified like any
    /// other reference.
    fn pattern_of(&mut self, pattern: &mut Pattern, binding: bool) -> Result<(), Error> {
        self.guard_stack()?;
        match pattern {
            Pattern::Identifier(_) if binding => Ok(()),
            Pattern::Identifier(id) => {
                let mut reference = Expression::Identifier(id.clone());
                self.expression(&mut reference)?;
                match reference {
                    Expression::Identifier(renamed) => *id = renamed,
                    other => *pattern = Pattern::Expression(Box::new(other)),
                }
                Ok(())
            }
            Pattern::Expression(expression) => self.expression(expression),
            Pattern::Object(object) => {
                for property in &mut object.properties {
                    if let PropertyKey::Computed(key) = &mut property.key {
                        self.expression(key)?;
                    }
                    self.pattern_of(&mut property.value.target, binding)?;
                    if let Some(default) = &mut property.value.default {
                        self.expression(default)?;
                    }
                }
                Ok(())
            }
            Pattern::Array(array) => {
                for element in array.elements.iter_mut().flatten() {
                    self.pattern_of(&mut element.target, binding)?;
                    if let Some(default) = &mut element.default {
                        self.expression(default)?;
                    }
                }
                if let Some(rest) = &mut array.rest {
                    self.pattern_of(rest, binding)?;
                }
                Ok(())
            }
        }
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
            Expression::Literal(_)
            | Expression::This
            | Expression::NewTarget
            | Expression::Super => Ok(()),
            Expression::SuperCall(arguments) => self.expressions(arguments),
            Expression::Class(class) => {
                if let Some(heritage) = &mut class.super_class {
                    self.expression(heritage)?;
                }
                // The class binds its name inside itself.
                let mut scope = HashSet::new();
                if let Some(id) = &class.id {
                    scope.insert(id.name.clone());
                }
                self.scoped(scope, |this| {
                    if let Some(constructor) = &mut class.constructor {
                        this.function(&constructor.params, &mut constructor.body)?;
                    }
                    for member in &mut class.members {
                        if let PropertyKey::Computed(key) = &mut member.key {
                            this.expression(key)?;
                        }
                        this.function(&member.value.params, &mut member.value.body)?;
                    }
                    for field in &mut class.static_fields {
                        this.expression(&mut field.value)?;
                    }
                    Ok(())
                })
            }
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
            Expression::TemplateLiteral(template) => self.expressions(&mut template.expressions),
            Expression::TaggedTemplate(tagged) => {
                self.expression(&mut tagged.tag)?;
                self.expressions(&mut tagged.quasi.expressions)
            }
            Expression::Spread(argument) => self.expression(argument),
            Expression::DestructuringAssignment(assignment) => {
                self.pattern_of(&mut assignment.pattern, false)?;
                self.expression(&mut assignment.value)
            }
            Expression::Yield(y) => match &mut y.argument {
                Some(argument) => self.expression(argument),
                None => Ok(()),
            },
            Expression::Await(argument) => self.expression(argument),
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
    names.extend(
        declaration
            .declarations
            .iter()
            .flat_map(|d| d.id.bound_names())
            .map(|n| n.name.clone()),
    );
}

/// Adds the names declared in the scope of the function body `body`,
/// which is strict code if `strict`: its `let`, `const`, `var` and function
/// declarations, and the block functions Annex B.3.3 gives a `var`.
fn body_names(body: &[Statement], strict: bool, names: &mut HashSet<String>) {
    names.extend(declarations::var_names(body));
    block_names(body, names);
    if !strict {
        let functions = declarations::annex_b_functions(body, &|_| false);
        names.extend(functions.into_iter().map(|f| f.id.name.clone()));
    }
}

/// Adds the names that the `let`, `const` and function declarations
/// directly in `body` declare in its block scope.
fn block_names(body: &[Statement], names: &mut HashSet<String>) {
    for declaration in declarations::lexical_declarations(body) {
        declared_names(declaration, names);
    }
    let functions = declarations::block_functions(body);
    names.extend(functions.into_iter().map(|f| f.id.name.clone()));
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
        ExportQualifier::new(&namespace, &[&exports], usize::MAX, false, &mut interrupt)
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
