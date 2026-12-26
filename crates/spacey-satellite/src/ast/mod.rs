//! Abstract Syntax Tree (AST) definitions for JavaScript.
//!
//! These structures are designed to be ESTree-compatible where possible.

pub use crate::lexer::Span;

/// A complete JavaScript program.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    /// The statements in the program
    pub body: Vec<Statement>,
}

/// A module (ES2015 15.2): its statements, with each `export` taken off
/// its declaration and each `import` removed, and the entries ParseModule
/// (15.2.1.16.1) records.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Module {
    /// The statements, in order. `export default` of an expression is a
    /// `let` of the hidden name [`DEFAULT_BINDING`]; of an anonymous
    /// function or class, a declaration of that name.
    pub body: Vec<Statement>,
    /// The module specifiers it requests, each once, in source order
    /// (`[[RequestedModules]]`).
    pub requests: Vec<String>,
    /// `[[ImportEntries]]`.
    pub imports: Vec<ImportEntry>,
    /// `[[LocalExportEntries]]`: exports of the module's own bindings.
    pub local_exports: Vec<ExportEntry>,
    /// `[[IndirectExportEntries]]`: names exported from another module.
    pub indirect_exports: Vec<ExportEntry>,
    /// `[[StarExportEntries]]`: `export * from` requests.
    pub star_exports: Vec<ExportEntry>,
}

/// The binding `export default` of an expression or an anonymous
/// function or class declares (ES2015 15.2.3.5): no code can name it.
pub const DEFAULT_BINDING: &str = "*default*";

/// What an import binds (ES2015 Table 39 `[[ImportName]]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportName {
    /// The export of this name.
    Name(String),
    /// The module's namespace object (`import * as ns`).
    Namespace,
}

/// An ImportEntry Record (ES2015 Table 39).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportEntry {
    /// The specifier of the module imported from.
    pub module_request: String,
    /// What is imported.
    pub import_name: ImportName,
    /// The local binding.
    pub local_name: String,
}

/// An ExportEntry Record (ES2015 Table 41).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportEntry {
    /// The name exported; `None` for `export *`.
    pub export_name: Option<String>,
    /// The module exported from; `None` for a local export.
    pub module_request: Option<String>,
    /// The name of the other module's export; `None` for a local export,
    /// for `export *`, and for an indirect export of the other module's
    /// namespace object (`export * as ns from`, or `import * as ns` then
    /// `export { ns }`; ES2020's `all`).
    pub import_name: Option<String>,
    /// The local binding exported; `None` for an indirect export.
    pub local_name: Option<String>,
}

/// An identifier.
#[derive(Debug, Clone, PartialEq)]
pub struct Identifier {
    /// The name of the identifier
    pub name: String,
}

/// A JavaScript statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    /// Variable declaration (var, let, const)
    VariableDeclaration(VariableDeclaration),
    /// Function declaration
    FunctionDeclaration(FunctionDeclaration),
    /// Expression statement
    Expression(ExpressionStatement),
    /// Block statement { ... }
    Block(BlockStatement),
    /// If statement
    If(IfStatement),
    /// Switch statement
    Switch(SwitchStatement),
    /// While statement
    While(WhileStatement),
    /// Do-while statement
    DoWhile(DoWhileStatement),
    /// For statement
    For(ForStatement),
    /// For-in statement
    ForIn(ForInStatement),
    /// For-of statement
    ForOf(ForOfStatement),
    /// Return statement
    Return(ReturnStatement),
    /// Break statement (with optional label)
    Break,
    /// Break with label
    BreakLabel(String),
    /// Continue statement
    Continue,
    /// Continue with label
    ContinueLabel(String),
    /// Throw statement
    Throw(ThrowStatement),
    /// Try statement
    Try(TryStatement),
    /// With statement (ES3, deprecated in strict mode)
    With(WithStatement),
    /// Labeled statement
    Labeled(LabeledStatement),
    /// A parameter's default value: among a function body's statements,
    /// but evaluated before the body, in the parameters' scope
    ParameterDefault(ParameterDefault),
    /// The rest parameter (ES2015 14.1): among a function body's
    /// statements, after the defaults, binding the last parameter to an
    /// array of the arguments from its position on
    ParameterRest(Identifier),
    /// A destructuring parameter (ES2015 14.1.19): among a function
    /// body's statements, in parameter order with the defaults, binding
    /// the names of a pattern from the parameter's hidden slot
    ParameterPattern(ParameterPattern),
    /// Debugger statement
    Debugger,
    /// Empty statement (;)
    Empty,
}

impl Statement {
    /// The 1-based line, relative to the start of the source, on which the
    /// statement starts; 0 when the statement carries no line (it has no
    /// expression of its own, or was built outside the parser).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::parser::Parser;
    ///
    /// let program = Parser::new("1;\n\nx = 2;").parse_program().unwrap();
    /// assert_eq!(program.body[0].line(), 1);
    /// assert_eq!(program.body[1].line(), 3);
    /// ```
    pub fn line(&self) -> u32 {
        match self {
            Statement::VariableDeclaration(s) => s.line,
            Statement::Expression(s) => s.line,
            Statement::If(s) => s.line,
            Statement::Switch(s) => s.line,
            Statement::While(s) => s.line,
            Statement::DoWhile(s) => s.line,
            Statement::For(s) => s.line,
            Statement::ForIn(s) => s.line,
            Statement::Return(s) => s.line,
            Statement::Throw(s) => s.line,
            Statement::With(s) => s.line,
            Statement::FunctionDeclaration(_)
            | Statement::Block(_)
            | Statement::ForOf(_)
            | Statement::Break
            | Statement::BreakLabel(_)
            | Statement::Continue
            | Statement::ContinueLabel(_)
            | Statement::Try(_)
            | Statement::Labeled(_)
            | Statement::ParameterDefault(_)
            | Statement::ParameterRest(_)
            | Statement::ParameterPattern(_)
            | Statement::Debugger
            | Statement::Empty => 0,
        }
    }

    /// The statement with its line set, if it carries one (see
    /// [`Statement::line`]).
    pub(crate) fn with_line(mut self, line: u32) -> Statement {
        match &mut self {
            Statement::VariableDeclaration(s) => s.line = line,
            Statement::Expression(s) => s.line = line,
            Statement::If(s) => s.line = line,
            Statement::Switch(s) => s.line = line,
            Statement::While(s) => s.line = line,
            Statement::DoWhile(s) => s.line = line,
            Statement::For(s) => s.line = line,
            Statement::ForIn(s) => s.line = line,
            Statement::Return(s) => s.line = line,
            Statement::Throw(s) => s.line = line,
            Statement::With(s) => s.line = line,
            _ => {}
        }
        self
    }
}

/// Variable declaration kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableKind {
    /// var declaration
    Var,
    /// let declaration
    Let,
    /// const declaration
    Const,
}

/// A variable declaration statement.
#[derive(Debug, Clone, PartialEq)]
pub struct VariableDeclaration {
    /// The kind of declaration
    pub kind: VariableKind,
    /// The declarators
    pub declarations: Vec<VariableDeclarator>,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// A single variable declarator.
#[derive(Debug, Clone, PartialEq)]
pub struct VariableDeclarator {
    /// The name or destructuring pattern being declared
    pub id: Pattern,
    /// Optional initializer expression
    pub init: Option<Expression>,
}

/// A function declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionDeclaration {
    /// The function name
    pub id: Identifier,
    /// The parameters
    pub params: Vec<Identifier>,
    /// The function body
    pub body: Vec<Statement>,
    /// Whether this is an async function
    pub is_async: bool,
    /// Whether this is a generator function
    pub is_generator: bool,
    /// The byte range of the function's source text, from the `function`
    /// keyword to the closing `}`.
    pub span: Span,
}

/// An expression statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpressionStatement {
    /// The expression
    pub expression: Expression,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
    /// When the statement is a lone string literal, and so may be a
    /// directive (ES5 14.1), the literal's source text between the quotes.
    /// Only an exact `use strict` here is a Use Strict Directive: one
    /// written with an escape sequence or line continuation is not.
    pub directive: Option<String>,
}

/// A block statement.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockStatement {
    /// The statements in the block
    pub body: Vec<Statement>,
}

/// An if statement.
#[derive(Debug, Clone, PartialEq)]
pub struct IfStatement {
    /// The condition
    pub test: Expression,
    /// The then branch
    pub consequent: Box<Statement>,
    /// The optional else branch
    pub alternate: Option<Box<Statement>>,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// A while statement.
#[derive(Debug, Clone, PartialEq)]
pub struct WhileStatement {
    /// The condition
    pub test: Expression,
    /// The loop body
    pub body: Box<Statement>,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// A for statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ForStatement {
    /// The initializer
    pub init: Option<ForInit>,
    /// The condition
    pub test: Option<Expression>,
    /// The update expression
    pub update: Option<Expression>,
    /// The loop body
    pub body: Box<Statement>,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// For loop initializer.
#[derive(Debug, Clone, PartialEq)]
pub enum ForInit {
    /// Variable declaration
    Declaration(Box<VariableDeclaration>),
    /// Expression
    Expression(Expression),
}

/// A switch statement.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchStatement {
    /// The discriminant expression
    pub discriminant: Expression,
    /// The case clauses
    pub cases: Vec<SwitchCase>,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// A switch case clause.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCase {
    /// The test expression (None for default)
    pub test: Option<Expression>,
    /// The consequent statements
    pub consequent: Vec<Statement>,
}

/// A do-while statement.
#[derive(Debug, Clone, PartialEq)]
pub struct DoWhileStatement {
    /// The loop body
    pub body: Box<Statement>,
    /// The condition
    pub test: Expression,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// A for-in statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ForInStatement {
    /// The left-hand side
    pub left: ForInLeft,
    /// The object to iterate over
    pub right: Expression,
    /// The loop body
    pub body: Box<Statement>,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// A for-of statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ForOfStatement {
    /// The left-hand side
    pub left: ForInLeft,
    /// The iterable
    pub right: Expression,
    /// The loop body
    pub body: Box<Statement>,
    /// Whether this is an async for-of
    pub is_await: bool,
}

/// Left-hand side of for-in/for-of.
#[derive(Debug, Clone, PartialEq)]
pub enum ForInLeft {
    /// Variable declaration
    Declaration(Box<VariableDeclaration>),
    /// Expression (identifier or member)
    Expression(Expression),
    /// A destructuring assignment pattern, `for ([a, b] of xs)`
    Pattern(Pattern),
}

/// A return statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ReturnStatement {
    /// The return value
    pub argument: Option<Expression>,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// A throw statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ThrowStatement {
    /// The thrown expression
    pub argument: Expression,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// A try statement.
#[derive(Debug, Clone, PartialEq)]
pub struct TryStatement {
    /// The try block
    pub block: BlockStatement,
    /// The catch clause
    pub handler: Option<CatchClause>,
    /// The finally block
    pub finalizer: Option<BlockStatement>,
}

/// A catch clause.
#[derive(Debug, Clone, PartialEq)]
pub struct CatchClause {
    /// The error parameter: a name or a destructuring pattern
    pub param: Option<Pattern>,
    /// The catch body
    pub body: BlockStatement,
}

/// A with statement (ES3 Section 12.10).
/// Note: Deprecated in ES5 strict mode but required for ES3 compatibility.
#[derive(Debug, Clone, PartialEq)]
pub struct WithStatement {
    /// The object expression
    pub object: Expression,
    /// The body statement
    pub body: Box<Statement>,
    /// The 1-based line, relative to the start of the source, on which
    /// the statement starts; 0 when unknown (built outside the parser).
    pub line: u32,
}

/// The default value of a parameter (ES2015 9.2.12): `name` gets `value`
/// when its argument is `undefined`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParameterDefault {
    /// The parameter
    pub name: Identifier,
    /// The value
    pub value: Expression,
}

/// A destructuring parameter (ES2015 14.1.19): the parameter's slot is
/// the hidden `name`, and `pattern` is bound from it.
#[derive(Debug, Clone, PartialEq)]
pub struct ParameterPattern {
    /// The hidden name of the parameter's slot
    pub name: Identifier,
    /// The pattern
    pub pattern: Pattern,
}

/// A destructuring target (ES2015 12.14.5, 13.3.3): a name, a member
/// expression (in assignment patterns only), or an object or array
/// pattern.
#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    /// A name
    Identifier(Identifier),
    /// An assignment target that is not a name, `[o.p] = xs`
    Expression(Box<Expression>),
    /// `{a, b: c = 1}`
    Object(ObjectPattern),
    /// `[a, , b = 1, ...rest]`
    Array(ArrayPattern),
}

/// An object pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectPattern {
    /// The properties, in order
    pub properties: Vec<PatternProperty>,
}

/// A property of an object pattern, `key: target = default`.
#[derive(Debug, Clone, PartialEq)]
pub struct PatternProperty {
    /// The property read
    pub key: PropertyKey,
    /// Where its value goes
    pub value: PatternElement,
    /// Whether the property was written as a bare name, `{a}`
    pub shorthand: bool,
}

/// An array pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayPattern {
    /// The elements; `None` is an elision
    pub elements: Vec<Option<PatternElement>>,
    /// The rest element, `...target`
    pub rest: Option<Box<Pattern>>,
}

/// A target with an optional default value, used when the value read is
/// `undefined`.
#[derive(Debug, Clone, PartialEq)]
pub struct PatternElement {
    /// The target
    pub target: Pattern,
    /// The default value
    pub default: Option<Expression>,
}

impl Pattern {
    /// The names the pattern binds, in source order (ES2015 13.3.3.1
    /// BoundNames).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::ast::Statement;
    /// use spacey_satellite::parser::Parser;
    ///
    /// let program = Parser::new("var [a, {b, c: [d]}, ...e] = x;").parse_program().unwrap();
    /// let Statement::VariableDeclaration(decl) = &program.body[0] else { panic!() };
    /// let names: Vec<&str> =
    ///     decl.declarations[0].id.bound_names().iter().map(|n| n.name.as_str()).collect();
    /// assert_eq!(names, ["a", "b", "d", "e"]);
    /// ```
    pub fn bound_names(&self) -> Vec<&Identifier> {
        let mut names = Vec::new();
        self.collect_names(&mut names);
        names
    }

    fn collect_names<'a>(&'a self, names: &mut Vec<&'a Identifier>) {
        match self {
            Pattern::Identifier(id) => names.push(id),
            Pattern::Expression(_) => {}
            Pattern::Object(object) => {
                for property in &object.properties {
                    property.value.target.collect_names(names);
                }
            }
            Pattern::Array(array) => {
                for element in array.elements.iter().flatten() {
                    element.target.collect_names(names);
                }
                if let Some(rest) = &array.rest {
                    rest.collect_names(names);
                }
            }
        }
    }

    /// The name, if the pattern is a lone name.
    pub fn as_identifier(&self) -> Option<&Identifier> {
        match self {
            Pattern::Identifier(id) => Some(id),
            _ => None,
        }
    }

    /// Calls `f` on each expression in the pattern, in source order: the
    /// computed keys, the default values and the member targets.
    pub fn for_each_expression<'a>(&'a self, f: &mut impl FnMut(&'a Expression)) {
        match self {
            Pattern::Identifier(_) => {}
            Pattern::Expression(e) => f(e),
            Pattern::Object(object) => {
                for property in &object.properties {
                    if let PropertyKey::Computed(key) = &property.key {
                        f(key);
                    }
                    property.value.for_each_expression(f);
                }
            }
            Pattern::Array(array) => {
                for element in array.elements.iter().flatten() {
                    element.for_each_expression(f);
                }
                if let Some(rest) = &array.rest {
                    rest.for_each_expression(f);
                }
            }
        }
    }

    /// Whether `f` holds for any expression in the pattern (see
    /// [`Pattern::for_each_expression`]).
    pub fn any_expression(&self, mut f: impl FnMut(&Expression) -> bool) -> bool {
        let mut found = false;
        self.for_each_expression(&mut |e| found = found || f(e));
        found
    }
}

impl PatternElement {
    fn for_each_expression<'a>(&'a self, f: &mut impl FnMut(&'a Expression)) {
        self.target.for_each_expression(f);
        if let Some(default) = &self.default {
            f(default);
        }
    }
}

/// A labeled statement (ES3 Section 12.12).
#[derive(Debug, Clone, PartialEq)]
pub struct LabeledStatement {
    /// The label identifier
    pub label: Identifier,
    /// The labeled body
    pub body: Box<Statement>,
}

/// A JavaScript expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expression {
    /// Literal value
    Literal(Literal),
    /// Identifier reference
    Identifier(Identifier),
    /// this keyword
    This,
    /// Array literal
    Array(ArrayExpression),
    /// Object literal
    Object(ObjectExpression),
    /// Binary expression
    Binary(BinaryExpression),
    /// Unary expression
    Unary(UnaryExpression),
    /// Assignment expression
    Assignment(AssignmentExpression),
    /// Call expression
    Call(CallExpression),
    /// Member access expression
    Member(MemberExpression),
    /// Conditional (ternary) expression
    Conditional(ConditionalExpression),
    /// Function expression
    Function(FunctionExpression),
    /// Arrow function expression
    Arrow(ArrowFunctionExpression),
    /// new expression
    New(NewExpression),
    /// Update expression (++/--)
    Update(UpdateExpression),
    /// Sequence expression (comma operator)
    Sequence(SequenceExpression),
    /// Template literal, `` `a${b}c` ``
    TemplateLiteral(TemplateLiteral),
    /// Tagged template, `` tag`a${b}c` ``
    TaggedTemplate(TaggedTemplateExpression),
    /// `new.target`
    NewTarget,
    /// A spread element, `...xs`, in an array literal or an argument list
    Spread(Box<Expression>),
    /// A destructuring assignment, `[a, b] = xs` (ES2015 12.14.5)
    DestructuringAssignment(Box<DestructuringAssignment>),
    /// `yield`, `yield value` or `yield* iterable` in a generator (ES2015
    /// 14.4)
    Yield(Box<YieldExpression>),
    /// `await value` in an async function (ES2017 14.6 AwaitExpression):
    /// the value the awaited promise fulfills with.
    Await(Box<Expression>),
    /// A class expression (ES2015 14.5)
    Class(Box<Class>),
    /// `super`, only as the object of a member expression: `super.x` or
    /// `super[x]` (ES2015 12.3.5)
    Super,
    /// `super(arguments)` in a derived constructor (ES2015 12.3.5.1); an
    /// argument may be a spread element
    SuperCall(Vec<Expression>),
}

/// A class declaration or expression (ES2015 14.5): all of it is strict
/// code.
#[derive(Debug, Clone, PartialEq)]
pub struct Class {
    /// The class's name: always present in a declaration
    pub id: Option<Identifier>,
    /// The heritage, `extends` this
    pub super_class: Option<Box<Expression>>,
    /// The explicit `constructor(...) { ... }`, if any
    pub constructor: Option<FunctionExpression>,
    /// The other methods, getters and setters, in source order
    pub members: Vec<ClassMember>,
    /// TypeScript's initialized static fields, `static x = value;`, which
    /// are assigned to the class after its members are defined, as `tsc`
    /// emits them for an ES2015 target. (Initialized instance fields and
    /// parameter properties become assignments in the constructor.)
    pub static_fields: Vec<ClassField>,
    /// The byte range of the class's source text, from `class` to the
    /// closing `}`
    pub span: Span,
}

/// A TypeScript initialized static field: `static key = value;`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassField {
    /// The field's name: never computed
    pub key: PropertyKey,
    /// The initializer, evaluated with `this` the class
    pub value: Expression,
}

/// A method, getter or setter of a class body.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassMember {
    /// The property key
    pub key: PropertyKey,
    /// The function; `is_generator` for `*m() {}`
    pub value: FunctionExpression,
    /// A method (`Init`), getter or setter
    pub kind: PropertyKind,
    /// Whether it is defined on the constructor rather than the prototype
    pub is_static: bool,
}

/// A YieldExpression: its value is what the generator is resumed with, or
/// for `yield*` the delegate's return value.
#[derive(Debug, Clone, PartialEq)]
pub struct YieldExpression {
    /// The value yielded, or for `yield*` the iterable delegated to;
    /// `None` for a bare `yield`.
    pub argument: Option<Expression>,
    /// Whether this is `yield*`.
    pub delegate: bool,
}

/// A destructuring assignment, whose value is the value assigned.
#[derive(Debug, Clone, PartialEq)]
pub struct DestructuringAssignment {
    /// The pattern
    pub pattern: Pattern,
    /// The value destructured
    pub value: Expression,
    /// Whether the assignment was written in parentheses (see
    /// [`AssignmentExpression::in_parens`])
    pub in_parens: bool,
}

/// A literal value.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    /// Numeric literal
    Number(f64),
    /// String literal
    String(String),
    /// String literal holding a lone surrogate, as UTF-16 code units; a
    /// well-formed string literal is a [`Literal::String`]
    StringUnits(Vec<u16>),
    /// Boolean literal
    Boolean(bool),
    /// null literal
    Null,
    /// undefined literal
    Undefined,
    /// BigInt literal
    BigInt(String),
    /// Regular expression literal
    #[allow(missing_docs)]
    RegExp { pattern: String, flags: String },
}

/// An array expression.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayExpression {
    /// The elements (None represents a hole)
    pub elements: Vec<Option<Expression>>,
    /// Whether the literal was written in parentheses, which rules it out
    /// as a nested destructuring pattern
    pub parenthesized: bool,
    /// Whether a comma follows the last element, which a destructuring
    /// pattern ending in a rest element may not have, `[...a,] = xs`
    pub trailing_comma: bool,
}

/// An object expression.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectExpression {
    /// The properties
    pub properties: Vec<Property>,
    /// Whether the literal was written in parentheses, which rules it out
    /// as a nested destructuring pattern
    pub parenthesized: bool,
    /// Whether `__proto__: v` appears twice, an early error for an object
    /// literal (ES2015 B.3.1) but not for a destructuring pattern
    pub duplicate_proto: bool,
}

impl ObjectExpression {
    /// Whether a property is a CoverInitializedName, `{a = 1}`, which only
    /// a destructuring pattern may have (ES2015 12.2.6.1).
    pub fn has_cover_initialized_name(&self) -> bool {
        self.properties
            .iter()
            .any(|p| p.shorthand && matches!(p.value, Expression::Assignment(_)))
    }
}

/// An object property.
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    /// The property key
    pub key: PropertyKey,
    /// The property value: for a getter or setter, the accessor function
    pub value: Expression,
    /// Whether this is shorthand syntax
    pub shorthand: bool,
    /// Whether this is a method definition, `m() {}`, whose function is
    /// not a constructor
    pub method: bool,
    /// Whether the property is a data property or an accessor
    pub kind: PropertyKind,
}

/// What an object literal property defines (ES5 11.1.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyKind {
    /// `name: value`, a data property
    Init,
    /// `get name() { ... }`, the getter of an accessor property
    Get,
    /// `set name(v) { ... }`, the setter of an accessor property
    Set,
}

/// A property key.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyKey {
    /// Identifier key
    Identifier(Identifier),
    /// Computed key
    Computed(Box<Expression>),
    /// Literal key (e.g., numeric or string)
    Literal(Literal),
}

/// A binary expression.
#[derive(Debug, Clone, PartialEq)]
pub struct BinaryExpression {
    /// The operator
    pub operator: BinaryOperator,
    /// The left operand
    pub left: Box<Expression>,
    /// The right operand
    pub right: Box<Expression>,
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum BinaryOperator {
    // Arithmetic
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Exponent,
    // Comparison
    Equal,
    NotEqual,
    StrictEqual,
    StrictNotEqual,
    LessThan,
    LessThanEqual,
    GreaterThan,
    GreaterThanEqual,
    // Logical
    LogicalAnd,
    LogicalOr,
    NullishCoalescing,
    // Bitwise
    BitwiseAnd,
    BitwiseOr,
    BitwiseXor,
    LeftShift,
    RightShift,
    UnsignedRightShift,
    // Other
    In,
    InstanceOf,
}

/// A unary expression.
#[derive(Debug, Clone, PartialEq)]
pub struct UnaryExpression {
    /// The operator
    pub operator: UnaryOperator,
    /// The operand
    pub argument: Box<Expression>,
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOperator {
    /// -
    Minus,
    /// +
    Plus,
    /// !
    LogicalNot,
    /// ~
    BitwiseNot,
    /// typeof
    Typeof,
    /// void
    Void,
    /// delete
    Delete,
}

/// An assignment expression.
#[derive(Debug, Clone, PartialEq)]
pub struct AssignmentExpression {
    /// The operator
    pub operator: AssignmentOperator,
    /// The left-hand side
    pub left: Box<Expression>,
    /// The right-hand side
    pub right: Box<Expression>,
    /// Whether the left-hand side is a parenthesized name, as in
    /// `(f) = function () {}`, whose anonymous function takes no name
    /// (ES2015 12.14.4 step 1.e: IsIdentifierRef of a parenthesized
    /// expression is false).
    pub parenthesized: bool,
    /// Whether the whole assignment was written in parentheses, `[(a =
    /// 1)] = xs`, which rules it out as a destructuring element with a
    /// default
    pub in_parens: bool,
}

/// Assignment operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AssignmentOperator {
    Assign,
    AddAssign,
    SubtractAssign,
    MultiplyAssign,
    DivideAssign,
    ModuloAssign,
    ExponentAssign,
    LeftShiftAssign,
    RightShiftAssign,
    UnsignedRightShiftAssign,
    BitwiseAndAssign,
    BitwiseOrAssign,
    BitwiseXorAssign,
    LogicalAndAssign,
    LogicalOrAssign,
    NullishCoalescingAssign,
}

/// A function call expression.
#[derive(Debug, Clone, PartialEq)]
pub struct CallExpression {
    /// The function being called
    pub callee: Box<Expression>,
    /// The arguments
    pub arguments: Vec<Expression>,
}

/// A member access expression.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberExpression {
    /// The object
    pub object: Box<Expression>,
    /// The property
    pub property: MemberProperty,
    /// Whether this is computed (bracket notation)
    pub computed: bool,
}

/// Member property.
#[derive(Debug, Clone, PartialEq)]
pub enum MemberProperty {
    /// Identifier property
    Identifier(Identifier),
    /// Computed property expression
    Expression(Box<Expression>),
}

/// A conditional (ternary) expression.
#[derive(Debug, Clone, PartialEq)]
pub struct ConditionalExpression {
    /// The condition
    pub test: Box<Expression>,
    /// The consequent (if true)
    pub consequent: Box<Expression>,
    /// The alternate (if false)
    pub alternate: Box<Expression>,
}

/// A function expression.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionExpression {
    /// Optional name
    pub id: Option<Identifier>,
    /// Parameters
    pub params: Vec<Identifier>,
    /// Body
    pub body: Vec<Statement>,
    /// Whether async
    pub is_async: bool,
    /// Whether generator
    pub is_generator: bool,
    /// The byte range of the function's source text, from the `function`
    /// keyword to the closing `}`.
    pub span: Span,
}

/// An arrow function expression.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrowFunctionExpression {
    /// Parameters
    pub params: Vec<Identifier>,
    /// Body (expression or block)
    pub body: ArrowBody,
    /// Whether async
    pub is_async: bool,
    /// The byte range of the function's source text, from its first token
    /// (`(` or the lone parameter) to the last token of its body.
    pub span: Span,
}

/// Arrow function body.
#[derive(Debug, Clone, PartialEq)]
pub enum ArrowBody {
    /// Expression body
    Expression(Box<Expression>),
    /// Block body
    Block(Vec<Statement>),
}

/// A new expression.
#[derive(Debug, Clone, PartialEq)]
pub struct NewExpression {
    /// The constructor
    pub callee: Box<Expression>,
    /// The arguments
    pub arguments: Vec<Expression>,
}

/// An update expression (++/--)
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateExpression {
    /// The operator
    pub operator: UpdateOperator,
    /// The operand
    pub argument: Box<Expression>,
    /// Whether prefix (++x) or postfix (x++)
    pub prefix: bool,
}

/// Update operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOperator {
    /// ++
    Increment,
    /// --
    Decrement,
}

/// A sequence expression (comma operator).
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceExpression {
    /// The expressions
    pub expressions: Vec<Expression>,
}

/// A template literal (ES2015 12.2.9).
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateLiteral {
    /// The strings, one more than the substitutions.
    pub quasis: Vec<TemplateElement>,
    /// The substitutions, each between two strings.
    pub expressions: Vec<Expression>,
}

/// A string of a template literal.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateElement {
    /// The value its characters and escapes stand for, as UTF-16 code
    /// units; `None` for an invalid escape, which only a tagged template
    /// may hold.
    pub cooked: Option<Vec<u16>>,
    /// Its source text, as UTF-16 code units, line terminators read as LF.
    pub raw: Vec<u16>,
}

/// A tagged template (ES2015 12.3.7): a call of `tag` with the template
/// object and the substitutions.
#[derive(Debug, Clone, PartialEq)]
pub struct TaggedTemplateExpression {
    /// The function called.
    pub tag: Box<Expression>,
    /// The template.
    pub quasi: TemplateLiteral,
}
