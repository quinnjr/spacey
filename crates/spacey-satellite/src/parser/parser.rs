//! The main parser implementation.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::Error;
use crate::ast::*;
use crate::lexer::{Scanner, TemplatePart, Token, TokenKind};

use super::namespace::ExportQualifier;

mod module;
use crate::stack_budget::{self, DEFAULT_STACK_BUDGET, InterruptPoll, StackScope};

/// The tallest expression chain the parser builds without recursing, such
/// as `a + b + c` or `a.b.c` (each operator adds one level).
///
/// Such chains are built in loops, so the stack budget does not see them,
/// but compiling and dropping the tree recurse once per level.
///
/// # Examples
///
/// ```
/// use spacey_satellite::parser::{MAX_CHAIN_HEIGHT, Parser};
///
/// let long = vec!["1"; MAX_CHAIN_HEIGHT + 2].join("+") + ";";
/// assert!(Parser::new(&long).parse_program().is_err());
/// ```
pub const MAX_CHAIN_HEIGHT: usize = 4_096;

/// The binary operator a token denotes and its precedence, from `||` (1) to
/// the multiplicative operators (10).
fn binary_operator(kind: &TokenKind) -> Option<(BinaryOperator, u8)> {
    Some(match kind {
        TokenKind::PipePipe => (BinaryOperator::LogicalOr, 1),
        TokenKind::AmpersandAmpersand => (BinaryOperator::LogicalAnd, 2),
        TokenKind::Pipe => (BinaryOperator::BitwiseOr, 3),
        TokenKind::Caret => (BinaryOperator::BitwiseXor, 4),
        TokenKind::Ampersand => (BinaryOperator::BitwiseAnd, 5),
        TokenKind::EqualEqual => (BinaryOperator::Equal, 6),
        TokenKind::NotEqual => (BinaryOperator::NotEqual, 6),
        TokenKind::StrictEqual => (BinaryOperator::StrictEqual, 6),
        TokenKind::StrictNotEqual => (BinaryOperator::StrictNotEqual, 6),
        TokenKind::LessThan => (BinaryOperator::LessThan, 7),
        TokenKind::LessThanEqual => (BinaryOperator::LessThanEqual, 7),
        TokenKind::GreaterThan => (BinaryOperator::GreaterThan, 7),
        TokenKind::GreaterThanEqual => (BinaryOperator::GreaterThanEqual, 7),
        TokenKind::In => (BinaryOperator::In, 7),
        TokenKind::Instanceof => (BinaryOperator::InstanceOf, 7),
        TokenKind::LeftShift => (BinaryOperator::LeftShift, 8),
        TokenKind::RightShift => (BinaryOperator::RightShift, 8),
        TokenKind::UnsignedRightShift => (BinaryOperator::UnsignedRightShift, 8),
        TokenKind::Plus => (BinaryOperator::Add, 9),
        TokenKind::Minus => (BinaryOperator::Subtract, 9),
        TokenKind::Star => (BinaryOperator::Multiply, 10),
        TokenKind::Slash => (BinaryOperator::Divide, 10),
        TokenKind::Percent => (BinaryOperator::Modulo, 10),
        _ => return None,
    })
}

/// The ES3 assignment operator a token denotes (ES3 11.13).
fn assignment_operator(kind: &TokenKind) -> Option<AssignmentOperator> {
    Some(match kind {
        TokenKind::Equal => AssignmentOperator::Assign,
        TokenKind::PlusEqual => AssignmentOperator::AddAssign,
        TokenKind::MinusEqual => AssignmentOperator::SubtractAssign,
        TokenKind::StarEqual => AssignmentOperator::MultiplyAssign,
        TokenKind::SlashEqual => AssignmentOperator::DivideAssign,
        TokenKind::PercentEqual => AssignmentOperator::ModuloAssign,
        TokenKind::LeftShiftEqual => AssignmentOperator::LeftShiftAssign,
        TokenKind::RightShiftEqual => AssignmentOperator::RightShiftAssign,
        TokenKind::UnsignedRightShiftEqual => AssignmentOperator::UnsignedRightShiftAssign,
        TokenKind::AmpersandEqual => AssignmentOperator::BitwiseAndAssign,
        TokenKind::PipeEqual => AssignmentOperator::BitwiseOrAssign,
        TokenKind::CaretEqual => AssignmentOperator::BitwiseXorAssign,
        _ => return None,
    })
}

/// Whether the source text of a string literal holds an octal escape:
/// `\1` to `\7`, or `\0` followed by a decimal digit (ES5 7.8.4 allows
/// only a lone `\0`; the rest are Annex B.1.2 and not allowed in strict
/// code).
fn has_octal_escape(raw: &str) -> bool {
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            continue;
        }
        match chars.next() {
            Some('1'..='7') => return true,
            Some('0') if chars.clone().next().is_some_and(|d| d.is_ascii_digit()) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// The next token of `scanner`, with `static`, `yield`, `async`, `await`
/// and `let` read as identifiers where they are ones.
///
/// `async` and `await` are not reserved in ES5 at all, and `static`,
/// `yield` and `let` only in strict code, which the compiler checks. All
/// but `let` start no syntax this parser knows, so they are always
/// identifiers here; `let`
/// starts a declaration when a name, `[` or `{` follows it (as the ES2015
/// lookahead restrictions have it), and is an identifier otherwise.
fn next_token(scanner: &mut Scanner<'_>) -> Token {
    let mut token = scanner.next_token();
    let name = match token.kind {
        TokenKind::Static => "static",
        TokenKind::Yield => "yield",
        TokenKind::Async => "async",
        TokenKind::Await => "await",
        TokenKind::Let => {
            // Any name but the operators `in` and `instanceof` (TypeScript
            // contextual keywords included) makes a declaration.
            let next = scanner.peek_token().kind;
            let declaration = match next {
                TokenKind::LeftBracket | TokenKind::LeftBrace => true,
                TokenKind::In | TokenKind::Instanceof => false,
                _ => next.identifier_name().is_some(),
            };
            if declaration {
                return token;
            }
            "let"
        }
        _ => return token,
    };
    token.kind = TokenKind::Identifier(name.to_owned());
    token
}

/// The most brackets that may nest in a declaration that is skipped (see
/// [`Parser::skip_declaration_tokens`]).
const MAX_SKIPPED_NESTING: usize = 1024;

/// The most type argument lists that may nest, `A<B<C>>`: deeper, `<` is
/// read as less-than.
const MAX_TYPE_ARGUMENT_DEPTH: usize = 64;

/// The most names a dotted name, `A.B.C` after `namespace` or in
/// `import X = A.B.C`, may have.
const MAX_DOTTED_NAMES: usize = 256;

/// The message of the error for nesting beyond the stack budget.
pub(super) const NESTING_TOO_DEEP: &str = "nesting too deep";

/// Whether an error met while trying one reading of ambiguous TypeScript
/// syntax ends the parse, rather than calling for another reading: an
/// interrupt. Running out of stack is not: another reading may need less.
fn is_decisive(error: &Error) -> bool {
    matches!(error, Error::Terminated)
}

/// The error for an octal escape in strict code.
fn octal_escape_error() -> Error {
    Error::SyntaxError("Octal escape sequences are not allowed in strict mode".into())
}

/// Parser state saved by [`Parser::snapshot`].
struct ParserSnapshot<'a> {
    scanner: Scanner<'a>,
    line_cursor: (usize, u32),
    current: Token,
    previous: Token,
    chain_height: usize,
    in_allowed: bool,
    in_conditional_consequent: bool,
    strict: bool,
    /// `function_flags` and `last_yield_end`, which a reading given up
    /// inside a function leaves as that function had them.
    generator: (u8, usize),
}

/// The `SyntaxError` of `super` where no `super` form may be.
#[cold]
#[inline(never)]
fn super_unexpected() -> Error {
    Error::SyntaxError("'super' keyword unexpected here".into())
}

/// What [`Parser::parse_class_element`] read.
enum ClassElement {
    /// The class's `constructor`
    Constructor(FunctionExpression),
    /// Any other method, getter or setter
    Member(ClassMember),
    /// TypeScript: a member with no method of its own (a field, which
    /// [`ClassAssignments`] keeps if initialized, an index signature, an
    /// overload or abstract signature)
    Skipped,
}

/// TypeScript: what a class body declares that becomes assignments (see
/// [`lower_class_assignments`]).
#[derive(Debug, Default)]
struct ClassAssignments {
    /// The constructor's parameter properties
    properties: Vec<Identifier>,
    /// How many statements the constructor's body starts with that are its
    /// directives and parameter initialization
    prologue: usize,
    /// The initialized instance fields, in order
    instance_fields: Vec<ClassField>,
    /// The initialized static fields, in order
    static_fields: Vec<ClassField>,
}

/// A function's parameter names, and the statements that apply their
/// default values and bind the rest parameter (see [`Parameters`]).
type FunctionParts = (Vec<Identifier>, Vec<Statement>);

/// What starts with `(` (see [`Parser::parse_parenthesized_or_arrow`]).
enum Parenthesized {
    /// A parenthesised expression.
    Expression(Expression),
    /// The parameter names, defaults and rest parameter of an arrow
    /// function, whose `=>` is next.
    ArrowParameters(Vec<Identifier>, Vec<Statement>),
}

/// A prefix operator (see [`Parser::parse_prefix_operation`]).
enum Prefix {
    Update(UpdateOperator),
    Unary(UnaryOperator),
}

/// What [`Parser::parse_typescript_postfix`] found after an expression.
enum TypescriptPostfix {
    /// Something erased, after which the chain goes on.
    Skipped,
    /// Type assertions, which end the chain.
    Ends,
    /// Nothing to erase, or type arguments before a call's `(`.
    None,
}

/// A parameter list.
struct Parameters {
    /// The parameters' names.
    names: Vec<Identifier>,
    /// A [`Statement::ParameterDefault`] for each parameter with a default
    /// value, for the start of the body (see [`with_parameter_defaults`]).
    defaults: Vec<Statement>,
    /// Whether the last parameter is a rest parameter, `...name`.
    rest: bool,
    /// The [`Statement::ParameterPattern`] of a destructuring rest
    /// parameter, `...[a, b]`, which comes after the rest is gathered
    /// (empty for a plain one).
    rest_pattern: Vec<Statement>,
}

impl Parameters {
    /// The names of the parameters of a function with a body, and the
    /// statements for the start of its body: a [`Statement::ParameterDefault`]
    /// for each default value, then a [`Statement::ParameterRest`] for the
    /// rest parameter.
    #[inline(never)]
    fn into_parts(self) -> Result<FunctionParts, Error> {
        let mut statements = self.defaults;
        if self.rest {
            let rest = self.names.last().expect("a rest parameter has a name");
            statements.push(Statement::ParameterRest(rest.clone()));
        }
        statements.extend(self.rest_pattern);
        // A list that is not simple may not repeat a name (ES2015 14.1.2).
        if !statements.is_empty() {
            reject_duplicate_names(&self.names, &statements)?;
        }
        Ok((self.names, statements))
    }
}

/// The parameters of a TypeScript arrow function read up to its `=>`.
struct TypedArrowHead {
    params: Vec<Identifier>,
    defaults: Vec<Statement>,
    has_return_type: bool,
}

/// A recursive descent parser for JavaScript.
pub struct Parser<'a> {
    scanner: Scanner<'a>,
    source: &'a str,
    /// A byte offset into `source` and the 1-based line it is on, so that
    /// [`Parser::line_at`] counts each line terminator about once.
    line_cursor: (usize, u32),
    current: Token,
    previous: Token,
    /// Stack bytes the parser may use (see [`crate::stack_budget`]).
    stack_budget: usize,
    /// The height of the chains built by the innermost chain loops so far
    /// (see [`MAX_CHAIN_HEIGHT`]).
    chain_height: usize,
    /// Whether the `in` operator may be parsed here: false at the top level
    /// of a `for` initialiser (ES3's *ExpressionNoIn*), true again inside
    /// brackets, arguments and functions.
    in_allowed: bool,
    /// Whether the code being parsed is strict (ES5 10.1.1), as far as the
    /// parser needs to know: strict code may not use octal escapes.
    strict: bool,
    /// Polled with the stack guard, to interrupt a long parse.
    interrupt: InterruptPoll<'a>,
    /// TypeScript: the byte offsets, with the `in_allowed` and
    /// `in_conditional_consequent` they were tried under, where reading a
    /// typed arrow function failed. Each is tried
    /// once, so nested parentheses (`(a = (a = (a = 1)))`) are not parsed
    /// over and over, exponentially, on the way back out.
    failed_typed_arrows: HashSet<(usize, bool, bool)>,
    /// Whether the parser is in the consequent of a conditional, `c ? here
    /// : d`, outside any brackets or function there.
    in_conditional_consequent: bool,
    /// What the innermost function being parsed is, in [`GENERATOR`] and
    /// [`ASYNC`] bits: in a generator `yield` starts a YieldExpression and
    /// is no identifier (ES2015 14.4), in an async function `await` starts
    /// an AwaitExpression (ES2017 14.6). [`GENERATOR_PARAMETERS`] and
    /// [`ASYNC_PARAMETERS`] mark its parameters, where those expressions
    /// are SyntaxErrors (ES2015 14.4.1, ES2017 14.6.1).
    function_flags: u8,
    /// Whether the function [`Parser::enter_function`] enters next is
    /// async: set by the `async` that starts it.
    async_next: bool,
    /// Where the `(` of the async arrow function whose parameters are
    /// being read starts (`usize::MAX` for none), which
    /// [`Parser::parse_arrow_function_body`] makes async.
    async_arrow_start: usize,
    /// Where the `)` after the trailing comma of the parenthesized
    /// expression read last starts, `(a, b,)`, which only arrow parameters
    /// may have (`usize::MAX` for none).
    trailing_comma_at: usize,
    /// Where the last YieldExpression or AwaitExpression read in the
    /// innermost function ends (0 for none), so that arrow parameters can
    /// tell whether they hold one (ES2015 14.2.1, ES2017 14.2.1): one ends
    /// after their `(`.
    last_yield_end: usize,
    /// Where the callee of the innermost `new` being read starts, which may
    /// not be `super(...)` (ES2015 12.3.3).
    new_callee_start: usize,
    /// Where the last arrow function read ends: an arrow is an
    /// AssignmentExpression, so no operator may follow it nor take it as
    /// an operand unless it is in parentheses (ES2015 14.2).
    arrow_end: usize,
    /// The `(` of each `async (...)` found to be an async arrow function's
    /// head, which is then read only as one, so that nested async arrows
    /// are read a number of times linear, not exponential, in their depth.
    async_arrow_heads: HashSet<usize>,
    /// TypeScript: whether the next parameter list read is a class
    /// constructor's, whose modified parameters are parameter properties.
    constructor_parameters_next: bool,
    /// TypeScript: whether the parameter list being read collects its
    /// parameter properties.
    collecting_parameter_properties: bool,
    /// TypeScript: the parameter properties of the constructor read last.
    parameter_properties: Vec<Identifier>,
    /// TypeScript: what the class body being read declares that becomes
    /// assignments, once it declares any.
    class_assignments: Option<Box<ClassAssignments>>,
    /// How many statements a method's body read last starts with that are
    /// its directives and parameter initialization, before its own.
    method_prologue: usize,
    /// TypeScript: the names of the namespaces being parsed, outermost
    /// first.
    namespace_path: Vec<String>,
    /// TypeScript: the names each namespace, by dotted path, has exported
    /// so far, which its later declarations see as members.
    namespace_exports: HashMap<String, HashSet<String>>,
    /// TypeScript: the offset of the innermost namespace declaration,
    /// function body or block being parsed, if any: same-named enums and
    /// namespaces that are not exported merge only within one of these.
    declaration_scope: Option<usize>,
    /// TypeScript: whether the type being skipped is the `extends` clause
    /// of a conditional type, where no conditional type starts (outside
    /// brackets) and `infer U extends C` always has a constraint.
    in_conditional_extends: bool,
    /// Whether the stack budget ran out at some point, perhaps while trying
    /// one reading of ambiguous TypeScript syntax that was then given up.
    ran_out_of_stack: bool,
    /// TypeScript: the members each enum, by its key (see
    /// [`Parser::declaration_key`]), has declared so far.
    enum_members: HashMap<String, HashSet<String>>,
    /// TypeScript: the constant values of each enum's members, by the
    /// enum's key, as far as known.
    enum_values: HashMap<String, HashMap<String, ConstValue>>,
    /// TypeScript: the scopes being parsed, innermost last, with the enums
    /// and other names each declares, to resolve an enum's name in another
    /// enum's member values (see [`resolve_entity`]).
    enum_scopes: Vec<EnumScope>,
    /// TypeScript: the parameters of the function whose body is parsed
    /// next, which its scope declares.
    pending_parameters: Vec<String>,
    /// TypeScript: the names that `var` and function declarations declare
    /// in each function, namespace body or the program, by the offset its
    /// body starts at (`usize::MAX` for the program), as found so far.
    hoisted_names: HashMap<usize, HashMap<String, Binding>>,
    /// TypeScript: [`Parser::hoisted_names`] as the first pass found them,
    /// so that a name declared further on hides an enum all the same.
    known_hoisted_names: HashMap<usize, HashMap<String, Binding>>,
    /// TypeScript: whether the enum being parsed is ambient, `declare enum`,
    /// whose members' values are known but which emits nothing.
    ambient_enum: bool,
    /// TypeScript: whether the ambient enum being parsed is a `const enum`,
    /// whose members without a value are numbered as usual; those of any
    /// other ambient enum have values that are not known.
    ambient_const_enum: bool,
    /// TypeScript: how many type argument lists are being read, one inside
    /// another.
    type_argument_depth: usize,
    /// TypeScript: the offsets of `<` from which type arguments could not
    /// be read, so a `<` is tried once (see [`Parser::skip_type_arguments`]).
    failed_type_arguments: HashSet<usize>,
    /// TypeScript: whether this is the first of the two parses of a program
    /// with namespaces, which only finds their exports.
    first_pass: bool,
    /// TypeScript: whether a namespace declaration has been parsed.
    needs_second_pass: bool,
    /// TypeScript: the names each namespace exports in the whole program,
    /// found by a first parse (see [`Parser::parse_program`]).
    known_namespace_exports: HashMap<String, HashSet<String>>,
    /// TypeScript: the import aliases namespaces export, by the alias's
    /// dotted key, `N.X` for `export import X = M.E` in `N`, with what
    /// they name, as found so far.
    namespace_aliases: HashMap<String, AliasTarget>,
    /// TypeScript: [`Parser::namespace_aliases`] as the first pass found
    /// them.
    known_namespace_aliases: HashMap<String, AliasTarget>,
    /// TypeScript: the constant values of the `const`s namespaces export,
    /// by key (`N.x`), as found so far (see [`Binding::Const`]).
    namespace_consts: HashMap<String, ConstValue>,
    /// TypeScript: [`Parser::namespace_consts`] as the first pass found
    /// them, for a function to use those declared further on.
    known_namespace_consts: HashMap<String, ConstValue>,
    /// TypeScript: the `let`, `const` and class names each scope declares
    /// (see [`EnumScope::lexical`]), with the constant values of the
    /// `const`s; and as the first pass found them, which a scope declares
    /// from its start, as one that runs later may use them.
    lexical_names: HashMap<ScopeKey, HashMap<String, Binding>>,
    known_lexical_names: HashMap<ScopeKey, HashMap<String, Binding>>,
    /// TypeScript: the bytes of string constants left to build (see
    /// [`ConstLimits`]).
    constant_string_bytes: Cell<usize>,
    /// TypeScript: how many type assertions (`x as T`, `<T>x`, `x!`) have
    /// been skipped; a `const` whose value has one has no constant value.
    type_assertions: usize,
    /// TypeScript: the enums the first pass found, with their members'
    /// values, so that an enum declared further on is known to be one, and
    /// a function can use its values before its declaration runs.
    known_enum_values: HashMap<String, HashMap<String, ConstValue>>,
    /// TypeScript: the keys of the namespaces that emit code, which have a
    /// value, as found so far.
    instantiated_namespaces: HashSet<String>,
    /// TypeScript: [`Parser::instantiated_namespaces`] as the first pass
    /// found them.
    known_instantiated_namespaces: HashSet<String>,
    /// TypeScript: the name and the dotted name of the import alias read
    /// last.
    last_import_alias: Option<(String, Vec<String>)>,
    /// TypeScript: the parameter holding the namespace object that the
    /// enum or namespace about to be parsed is exported from, which it
    /// binds through.
    export_parent: Option<Identifier>,
}

impl<'a> Parser<'a> {
    /// Creates a new parser for the given source code.
    pub fn new(source: &'a str) -> Self {
        let mut scanner = Scanner::new(source);
        let current = next_token(&mut scanner);
        Self {
            scanner,
            source,
            line_cursor: (0, 1),
            current,
            previous: Token::new(TokenKind::Eof, crate::lexer::Span::new(0, 0)),
            stack_budget: DEFAULT_STACK_BUDGET,
            chain_height: 0,
            in_allowed: true,
            strict: false,
            interrupt: InterruptPoll::default(),
            failed_typed_arrows: HashSet::new(),
            in_conditional_consequent: false,
            function_flags: 0,
            async_next: false,
            async_arrow_start: usize::MAX,
            trailing_comma_at: usize::MAX,
            last_yield_end: 0,
            new_callee_start: usize::MAX,
            arrow_end: usize::MAX,
            async_arrow_heads: HashSet::new(),
            constructor_parameters_next: false,
            collecting_parameter_properties: false,
            parameter_properties: Vec::new(),
            class_assignments: None,
            method_prologue: 0,
            namespace_path: Vec::new(),
            namespace_exports: HashMap::new(),
            declaration_scope: None,
            ran_out_of_stack: false,
            in_conditional_extends: false,
            enum_members: HashMap::new(),
            enum_values: HashMap::new(),
            enum_scopes: Vec::new(),
            pending_parameters: Vec::new(),
            hoisted_names: HashMap::new(),
            known_hoisted_names: HashMap::new(),
            ambient_enum: false,
            ambient_const_enum: false,
            failed_type_arguments: HashSet::new(),
            type_argument_depth: 0,
            first_pass: false,
            needs_second_pass: false,
            known_namespace_exports: HashMap::new(),
            namespace_aliases: HashMap::new(),
            known_namespace_aliases: HashMap::new(),
            namespace_consts: HashMap::new(),
            known_namespace_consts: HashMap::new(),
            lexical_names: HashMap::new(),
            known_lexical_names: HashMap::new(),
            constant_string_bytes: Cell::new(CONSTANT_STRING_BUDGET),
            type_assertions: 0,
            known_enum_values: HashMap::new(),
            instantiated_namespaces: HashSet::new(),
            known_instantiated_namespaces: HashSet::new(),
            last_import_alias: None,
            export_parent: None,
        }
    }

    /// Creates a new parser with TypeScript mode enabled.
    pub fn new_typescript(source: &'a str) -> Self {
        let mut scanner = Scanner::new_typescript(source);
        let current = next_token(&mut scanner);
        Self {
            scanner,
            source,
            line_cursor: (0, 1),
            current,
            previous: Token::new(TokenKind::Eof, crate::lexer::Span::new(0, 0)),
            stack_budget: DEFAULT_STACK_BUDGET,
            chain_height: 0,
            in_allowed: true,
            strict: false,
            interrupt: InterruptPoll::default(),
            failed_typed_arrows: HashSet::new(),
            in_conditional_consequent: false,
            function_flags: 0,
            async_next: false,
            async_arrow_start: usize::MAX,
            trailing_comma_at: usize::MAX,
            last_yield_end: 0,
            new_callee_start: usize::MAX,
            arrow_end: usize::MAX,
            async_arrow_heads: HashSet::new(),
            constructor_parameters_next: false,
            collecting_parameter_properties: false,
            parameter_properties: Vec::new(),
            class_assignments: None,
            method_prologue: 0,
            namespace_path: Vec::new(),
            namespace_exports: HashMap::new(),
            declaration_scope: None,
            ran_out_of_stack: false,
            in_conditional_extends: false,
            enum_members: HashMap::new(),
            enum_values: HashMap::new(),
            enum_scopes: Vec::new(),
            pending_parameters: Vec::new(),
            hoisted_names: HashMap::new(),
            known_hoisted_names: HashMap::new(),
            ambient_enum: false,
            ambient_const_enum: false,
            failed_type_arguments: HashSet::new(),
            type_argument_depth: 0,
            first_pass: false,
            needs_second_pass: false,
            known_namespace_exports: HashMap::new(),
            namespace_aliases: HashMap::new(),
            known_namespace_aliases: HashMap::new(),
            namespace_consts: HashMap::new(),
            known_namespace_consts: HashMap::new(),
            lexical_names: HashMap::new(),
            known_lexical_names: HashMap::new(),
            constant_string_bytes: Cell::new(CONSTANT_STRING_BUDGET),
            type_assertions: 0,
            known_enum_values: HashMap::new(),
            instantiated_namespaces: HashSet::new(),
            known_instantiated_namespaces: HashSet::new(),
            last_import_alias: None,
            export_parent: None,
        }
    }

    /// Makes the parser call `check` now and then while it works (see
    /// `InterruptPoll`); when it returns `false`, parsing fails with
    /// [`Error::Terminated`].
    pub(crate) fn set_interrupt_check(&mut self, check: &'a mut dyn FnMut() -> bool) {
        self.interrupt.set(check);
    }

    /// Sets how many bytes of Rust stack the parser may use, measured from
    /// the outermost engine entry on this thread (see
    /// [`crate::stack_budget`]). Nesting that needs more is a `SyntaxError`.
    /// The default is [`DEFAULT_STACK_BUDGET`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::parser::Parser;
    ///
    /// let src = format!("{}1{};", "(".repeat(40), ")".repeat(40));
    /// let mut parser = Parser::new(&src);
    /// parser.set_stack_budget(1024);
    /// assert!(parser.parse_program().is_err());
    /// ```
    pub fn set_stack_budget(&mut self, bytes: usize) {
        self.stack_budget = bytes;
    }

    /// Parses the program as strict code from its start, as eval code
    /// called from strict code is (ES5 10.1.1), so that the parser's own
    /// strict checks (octal literals and escapes) apply to it.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::parser::Parser;
    ///
    /// assert!(Parser::new("01;").parse_program().is_ok());
    ///
    /// let mut parser = Parser::new("01;");
    /// parser.set_strict(true);
    /// assert!(parser.parse_program().is_err());
    /// ```
    pub fn set_strict(&mut self, strict: bool) {
        self.strict = strict;
    }

    /// Fails with a `SyntaxError` once the stack budget is spent, and with
    /// [`Error::Terminated`] when the interrupt check says so; called at
    /// every recursive entry point.
    fn guard_stack(&mut self) -> Result<(), Error> {
        self.interrupt.poll()?;
        if stack_budget::exceeds(self.stack_budget) {
            self.ran_out_of_stack = true;
            return Err(Error::SyntaxError(NESTING_TOO_DEEP.into()));
        }
        Ok(())
    }

    /// Starts a loop that builds a chain; returns the height to restore.
    fn chain_start(&mut self) -> usize {
        std::mem::take(&mut self.chain_height)
    }

    /// Counts one more link of the chain being built.
    fn chain_link(&mut self) -> Result<(), Error> {
        self.chain_height += 1;
        if self.chain_height > MAX_CHAIN_HEIGHT {
            return Err(Error::SyntaxError("expression chain too long".into()));
        }
        Ok(())
    }

    /// Ends a chain loop started with [`Parser::chain_start`].
    fn chain_end(&mut self, saved: usize) {
        self.chain_height = self.chain_height.max(saved);
    }

    /// Runs `f` with the `in` operator allowed (`allowed`) or not, then
    /// restores the previous rule.
    fn with_in_allowed<T>(
        &mut self,
        allowed: bool,
        f: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        // Brackets and functions also end the consequent of a conditional.
        let saved = std::mem::replace(&mut self.in_allowed, allowed);
        let saved_consequent = std::mem::replace(&mut self.in_conditional_consequent, false);
        let result = f(self);
        self.in_allowed = saved;
        self.in_conditional_consequent = saved_consequent;
        result
    }

    /// Parses the source code into a Program AST node.
    ///
    /// In TypeScript a namespace may be declared several times, and each
    /// declaration sees the names the others export. So when a program
    /// declares namespaces, it is parsed twice: the first parse finds all
    /// the exports, and the second lowers each declaration knowing them.
    pub fn parse_program(&mut self) -> Result<Program, Error> {
        if self.is_typescript_mode() {
            return self.parse_typescript_program();
        }
        let _scope = StackScope::enter();
        self.parse_program_once()
    }

    /// [`Parser::parse_program`] for TypeScript, which parses a program
    /// that declares namespaces twice.
    #[inline(never)]
    fn parse_typescript_program(&mut self) -> Result<Program, Error> {
        let program = self.parse_typescript_program_twice();
        match program {
            Err(Error::Terminated) => Err(Error::Terminated),
            // The stack ran out while one reading was tried. Whatever the
            // reading tried instead made of it, the nesting decides: had
            // there been stack enough, the first might have been right.
            _ if self.ran_out_of_stack => Err(Error::SyntaxError(NESTING_TOO_DEEP.into())),
            program => program,
        }
    }

    fn parse_typescript_program_twice(&mut self) -> Result<Program, Error> {
        let start = self.snapshot();
        self.enter_program_enum_scope();
        let _scope = StackScope::enter();
        self.first_pass = true;
        let program = self.parse_program_once();
        self.first_pass = false;
        let program = program?;
        if !self.needs_second_pass {
            return Ok(program);
        }
        self.known_namespace_exports = std::mem::take(&mut self.namespace_exports);
        self.known_namespace_aliases = std::mem::take(&mut self.namespace_aliases);
        self.known_enum_values = self.enum_values.clone();
        self.known_instantiated_namespaces = std::mem::take(&mut self.instantiated_namespaces);
        self.enum_members.clear();
        self.enum_values.clear();
        self.known_namespace_consts = std::mem::take(&mut self.namespace_consts);
        self.constant_string_bytes.set(CONSTANT_STRING_BUDGET);
        self.known_lexical_names = std::mem::take(&mut self.lexical_names);
        self.known_hoisted_names = std::mem::take(&mut self.hoisted_names);
        self.enter_program_enum_scope();
        self.restore(start);
        self.parse_program_once()
    }

    #[inline(always)]
    fn parse_program_once(&mut self) -> Result<Program, Error> {
        let body = self.parse_body()?;
        if !self.is_at_end() {
            // `parse_body` stops at a `}` that closes nothing.
            return Err(Error::SyntaxError(format!(
                "Unexpected token {:?}",
                self.current.kind
            )));
        }
        Ok(Program { body })
    }

    /// Parses the statements of a program or function body, up to a `}`
    /// or the end: a directive prologue (ES5 14.1), whose Use Strict
    /// Directive makes the rest of the body strict, then the rest.
    fn parse_body(&mut self) -> Result<Vec<Statement>, Error> {
        let outer_strict = self.strict;
        let result = self.parse_body_statements();
        self.strict = outer_strict;
        result
    }

    fn parse_body_statements(&mut self) -> Result<Vec<Statement>, Error> {
        let mut body = Vec::new();
        let mut in_prologue = true;
        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            let statement = self.parse_statement()?;
            if in_prologue {
                match &statement {
                    Statement::Expression(ExpressionStatement {
                        directive: Some(raw),
                        ..
                    }) => {
                        if raw == "use strict" && !self.strict {
                            self.strict = true;
                            // The directives before it are strict code too.
                            let octal = body.iter().any(|s| {
                                matches!(s, Statement::Expression(ExpressionStatement {
                                    directive: Some(raw),
                                    ..
                                }) if has_octal_escape(raw))
                            });
                            if octal {
                                return Err(octal_escape_error());
                            }
                        }
                    }
                    _ => in_prologue = false,
                }
            }
            body.push(statement);
        }
        Ok(body)
    }

    /// Consumes the current string token, which in strict code must not
    /// hold an octal escape (ES5 7.8.4, Annex B.1.2, C).
    fn advance_string(&mut self) -> Result<(), Error> {
        if self.strict && has_octal_escape(self.token_text(&self.current)) {
            return Err(octal_escape_error());
        }
        self.advance();
        Ok(())
    }

    /// Consumes the current number token, which in strict code must not be
    /// a legacy octal literal or start with `0` and another digit (ES5
    /// 7.8.3, Annex B.1.1, C).
    fn advance_number(&mut self) -> Result<(), Error> {
        if self.strict {
            let span = self.current.span;
            let text = self.source.get(span.start..span.end).unwrap_or_default();
            let mut bytes = text.bytes();
            if bytes.next() == Some(b'0') && bytes.next().is_some_and(|b| b.is_ascii_digit()) {
                return Err(Error::SyntaxError(
                    "Octal literals are not allowed in strict mode".into(),
                ));
            }
        }
        self.advance();
        Ok(())
    }

    /// The source text of a string token between its quotes.
    fn token_text(&self, token: &Token) -> &'a str {
        let source: &'a str = self.source;
        source
            .get(token.span.start + 1..token.span.end.saturating_sub(1))
            .unwrap_or("")
    }

    /// The 1-based line on which byte `offset` of the source lies. Line
    /// terminators are LF, CR (alone or before LF), U+2028 and U+2029.
    fn line_at(&mut self, offset: usize) -> u32 {
        let (mut from, mut line) = self.line_cursor;
        if offset < from {
            (from, line) = (0, 1);
        }
        let mut chars = self.source[from..offset].chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' if chars.peek() == Some(&'\n') => {}
                '\n' | '\r' | '\u{2028}' | '\u{2029}' => line += 1,
                _ => {}
            }
        }
        self.line_cursor = (offset, line);
        line
    }

    /// Parses a single statement, recording the line it starts on.
    pub fn parse_statement(&mut self) -> Result<Statement, Error> {
        let line = self.line_at(self.current.span.start);
        Ok(self.parse_statement_at()?.with_line(line))
    }

    /// The statement that is the body of an `if`, a loop, a `with` or a
    /// label. No declaration may stand there, so `let` is an identifier
    /// unless `[` follows it (ES2015 13.5): `if (x) let` and `{}` on the
    /// next line are two statements.
    fn parse_substatement(&mut self) -> Result<Statement, Error> {
        if self.current.kind == TokenKind::Let
            && self.scanner.peek_token().kind != TokenKind::LeftBracket
        {
            self.current.kind = TokenKind::Identifier("let".to_owned());
        }
        self.parse_statement()
    }

    fn parse_statement_at(&mut self) -> Result<Statement, Error> {
        self.guard_stack()?;
        if self.is_typescript_mode() {
            return self.parse_statement_ts();
        }
        self.parse_javascript_statement()
    }

    /// TypeScript: [`Parser::parse_statement`], where declarations only
    /// TypeScript has may start. Kept out of line, so that plain
    /// JavaScript's frames stay as small as they were.
    #[inline(never)]
    fn parse_statement_ts(&mut self) -> Result<Statement, Error> {
        if let Some(statement) = self.parse_typescript_statement()? {
            return Ok(statement);
        }
        self.parse_javascript_statement()
    }

    /// A statement of JavaScript's own.
    #[inline(always)]
    fn parse_javascript_statement(&mut self) -> Result<Statement, Error> {
        match &self.current.kind {
            TokenKind::Var | TokenKind::Let | TokenKind::Const => self.parse_variable_declaration(),
            TokenKind::Function => self.parse_function_declaration(),
            TokenKind::Class => self.parse_class_declaration(),
            TokenKind::If => self.parse_if_statement(),
            TokenKind::Switch => self.parse_switch_statement(),
            TokenKind::While => self.parse_while_statement(),
            TokenKind::Do => self.parse_do_while_statement(),
            TokenKind::For => self.parse_for_statement(),
            TokenKind::Return => self.parse_return_statement(),
            TokenKind::Break => self.parse_break_statement(),
            TokenKind::Continue => self.parse_continue_statement(),
            TokenKind::Throw => self.parse_throw_statement(),
            TokenKind::Try => self.parse_try_statement(),
            TokenKind::With => self.parse_with_statement(),
            TokenKind::Debugger => {
                self.advance();
                self.consume_semicolon()?;
                Ok(Statement::Debugger)
            }
            TokenKind::LeftBrace => self.parse_block_statement(),
            TokenKind::Semicolon => {
                self.advance();
                Ok(Statement::Empty)
            }
            // TypeScript decorator
            TokenKind::At if self.is_typescript_mode() => {
                self.skip_decorators()?;
                self.parse_statement()
            }
            _ => self.parse_expression_statement(),
        }
    }

    /// Skip decorators: @decorator, @decorator(), @decorator.property
    fn skip_decorators(&mut self) -> Result<(), Error> {
        while self.check(&TokenKind::At) {
            self.advance(); // consume '@'

            // Decorator expression (identifier, member access, or call)
            self.expect_identifier()?;

            // Handle member access: @decorator.property
            while self.check(&TokenKind::Dot) {
                self.advance();
                self.expect_identifier()?;
            }

            // Handle decorator call: @decorator()
            if self.check(&TokenKind::LeftParen) {
                self.advance();
                // Skip arguments
                let mut paren_depth = 1;
                while paren_depth > 0 && !self.is_at_end() {
                    match &self.current.kind {
                        TokenKind::LeftParen => paren_depth += 1,
                        TokenKind::RightParen => paren_depth -= 1,
                        _ => {}
                    }
                    self.advance();
                }
            }
        }

        Ok(())
    }

    /// Parse break statement with optional label.
    fn parse_break_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'break'

        // A label must be on the same line (ES3 7.9.1 restricted production).
        if !self.newline_before() {
            self.ts_keyword_as_identifier();
        }
        if !self.newline_before()
            && let TokenKind::Identifier(label) = &self.current.kind
        {
            let label = label.clone();
            self.advance();
            self.consume_semicolon()?;
            return Ok(Statement::BreakLabel(label));
        }

        self.consume_semicolon()?;
        Ok(Statement::Break)
    }

    /// Parse continue statement with optional label.
    fn parse_continue_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'continue'

        // A label must be on the same line (ES3 7.9.1 restricted production).
        if !self.newline_before() {
            self.ts_keyword_as_identifier();
        }
        if !self.newline_before()
            && let TokenKind::Identifier(label) = &self.current.kind
        {
            let label = label.clone();
            self.advance();
            self.consume_semicolon()?;
            return Ok(Statement::ContinueLabel(label));
        }

        self.consume_semicolon()?;
        Ok(Statement::Continue)
    }

    /// Parse with statement (ES3 Section 12.10).
    fn parse_with_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'with'
        self.expect(&TokenKind::LeftParen)?;
        let object = self.parse_expression()?;
        self.expect(&TokenKind::RightParen)?;
        let body = self.parse_substatement()?;
        Ok(Statement::With(WithStatement {
            line: 0,
            object,
            body: Box::new(body),
        }))
    }

    fn parse_variable_declaration(&mut self) -> Result<Statement, Error> {
        let decl = self.parse_variable_declaration_no_semi()?;
        require_pattern_initializers(&decl)?;
        self.consume_semicolon()?;
        Ok(Statement::VariableDeclaration(decl))
    }

    /// A binding target (ES2015 13.3.3): a name, or an object or array
    /// binding pattern, whose names the code that binds them checks.
    #[inline(never)]
    fn parse_binding_target(&mut self) -> Result<Pattern, Error> {
        self.guard_stack()?;
        match self.current.kind {
            TokenKind::LeftBracket => self.parse_array_binding_pattern(),
            TokenKind::LeftBrace => self.parse_object_binding_pattern(),
            // `var let of x`: `let` before a name reads as the keyword
            // (see `next_token`), but is a name here; the compiler rejects
            // it where it may not be one.
            TokenKind::Let => {
                self.advance();
                Ok(Pattern::Identifier(Identifier { name: "let".into() }))
            }
            _ => Ok(Pattern::Identifier(self.expect_identifier()?)),
        }
    }

    /// A binding target and its default value, `target = value` (ES2015
    /// 13.3.3 BindingElement).
    fn parse_binding_element(&mut self) -> Result<PatternElement, Error> {
        let target = self.parse_binding_target()?;
        let default = if self.check(&TokenKind::Equal) {
            self.advance();
            Some(self.with_in_allowed(true, Self::parse_assignment)?)
        } else {
            None
        };
        Ok(PatternElement { target, default })
    }

    /// `[a, , b = 1, ...rest]` (ES2015 13.3.3 ArrayBindingPattern).
    fn parse_array_binding_pattern(&mut self) -> Result<Pattern, Error> {
        self.advance(); // `[`
        let mut elements = Vec::new();
        let mut rest = None;
        while !self.check(&TokenKind::RightBracket) {
            if self.check(&TokenKind::Comma) {
                self.advance();
                elements.push(None);
                continue;
            }
            if self.check(&TokenKind::Ellipsis) {
                self.advance();
                rest = Some(Box::new(self.parse_binding_target()?));
                if !self.check(&TokenKind::RightBracket) {
                    return Err(Error::SyntaxError(
                        "Rest element must be last element".into(),
                    ));
                }
                break;
            }
            elements.push(Some(self.parse_binding_element()?));
            if !self.check(&TokenKind::RightBracket) {
                self.expect(&TokenKind::Comma)?;
            }
        }
        self.expect(&TokenKind::RightBracket)?;
        Ok(Pattern::Array(ArrayPattern { elements, rest }))
    }

    /// `{a, b: c, d = 1}` (ES2015 13.3.3 ObjectBindingPattern).
    fn parse_object_binding_pattern(&mut self) -> Result<Pattern, Error> {
        self.advance(); // `{`
        let mut properties = Vec::new();
        while !self.check(&TokenKind::RightBrace) {
            if self.is_typescript_mode() {
                self.ts_keyword_as_identifier();
            }
            // Only an identifier may stand for itself.
            let identifier = matches!(self.current.kind, TokenKind::Identifier(_));
            let key = self.parse_property_name()?;
            let (value, shorthand) = if self.check(&TokenKind::Colon) {
                self.advance();
                (self.parse_binding_element()?, false)
            } else {
                let PropertyKey::Identifier(id) = &key else {
                    return Err(Error::SyntaxError(format!(
                        "Expected Colon, found {:?}",
                        self.current.kind
                    )));
                };
                if !identifier {
                    return Err(Error::SyntaxError(format!(
                        "Unexpected keyword '{}'",
                        id.name
                    )));
                }
                // SingleNameBinding's BindingIdentifier[?Yield, ?Await]
                // (ES2015 13.3.3), however `yield` or `await` is spelled.
                if self.reserved_in_function(id) {
                    return Err(self.reserved_name_error());
                }
                let target = Pattern::Identifier(id.clone());
                let default = if self.check(&TokenKind::Equal) {
                    self.advance();
                    Some(self.with_in_allowed(true, Self::parse_assignment)?)
                } else {
                    None
                };
                (PatternElement { target, default }, true)
            };
            properties.push(PatternProperty {
                key,
                value,
                shorthand,
            });
            if !self.check(&TokenKind::RightBrace) {
                self.expect(&TokenKind::Comma)?;
            }
        }
        self.expect(&TokenKind::RightBrace)?;
        Ok(Pattern::Object(ObjectPattern { properties }))
    }

    fn parse_function_declaration(&mut self) -> Result<Statement, Error> {
        let start = self.current.span.start;
        self.advance(); // consume 'function'
        let generator = self.eat_star();

        // TypeScript: skip type parameters (<T, U>)
        self.skip_type_parameters()?;

        // The name is read as the code around it reads `yield`.
        let id = self.expect_identifier()?;
        self.in_function(generator, |this| {
            this.parse_function_declaration_rest(start, id, generator)
        })
    }

    /// The rest of a function declaration after its name.
    fn parse_function_declaration_rest(
        &mut self,
        start: usize,
        id: Identifier,
        generator: bool,
    ) -> Result<Statement, Error> {
        // TypeScript: skip type parameters after name
        self.skip_type_parameters()?;

        let Some((params, defaults)) = self.parse_function_signature()? else {
            // TypeScript: an overload signature has no body, and is erased.
            return Ok(Statement::Empty);
        };
        if self.is_typescript_mode() {
            self.note_declared_name(&id, true);
            // In a block it is also the block's own, as a `let` is.
            if self
                .enum_scopes
                .last()
                .is_some_and(|scope| scope.hoisting.is_none())
            {
                self.note_declared_name(&id, false);
            }
            self.note_parameters(&params);
        }

        self.expect(&TokenKind::LeftBrace)?;

        let body = with_parameter_defaults(
            self.parse_function_body()?,
            defaults,
            self.is_typescript_mode(),
        )?;

        self.expect(&TokenKind::RightBrace)?;

        Ok(Statement::FunctionDeclaration(FunctionDeclaration {
            id,
            params,
            body,
            is_async: false,
            is_generator: generator,
            span: self.span_from(start),
        }))
    }

    /// `async function name(params) { body }` (ES2017 14.6), at the
    /// `async`.
    #[inline(never)]
    pub(crate) fn parse_async_function_declaration(&mut self) -> Result<Statement, Error> {
        let start = self.current.span.start;
        self.advance(); // `async`
        self.reject_async_generator()?;
        self.async_next = true;
        let statement = self.parse_function_declaration();
        self.async_next = false;
        let mut statement = statement?;
        if let Statement::FunctionDeclaration(f) = &mut statement {
            f.span.start = start;
            f.is_async = true;
        }
        Ok(statement)
    }

    /// At the `function` after `async`: async generators (ES2018) are not
    /// part of the subset Spacey implements.
    pub(crate) fn reject_async_generator(&self) -> Result<(), Error> {
        if self.scanner.peek_token().kind == TokenKind::Star {
            return Err(async_generator_error());
        }
        Ok(())
    }

    /// An async function expression or async arrow function, or a call of
    /// a function named `async`, at an `async` that
    /// [`Parser::at_async_head`] accepts (ES2017 14.6, 14.7).
    #[inline(never)]
    fn parse_async_primary(&mut self) -> Result<Expression, Error> {
        let start = self.current.span.start;
        let next = self.scanner.peek_token().kind;
        if next == TokenKind::LeftParen {
            return self.parse_async_arrow_or_call(start);
        }
        self.advance(); // `async`
        if next == TokenKind::Function {
            self.reject_async_generator()?;
            self.async_next = true;
            let function = self.with_in_allowed(true, Self::parse_function_expression);
            self.async_next = false;
            let mut function = function?;
            if let Expression::Function(f) = &mut function {
                f.span.start = start;
                f.is_async = true;
            }
            return Ok(function);
        }
        // `async x => body`: AsyncArrowBindingIdentifier[?Yield], in which
        // `await` is no name.
        let flags = self.function_flags;
        self.function_flags = (flags & GENERATOR) | ASYNC | ASYNC_PARAMETERS;
        let id = self.expect_identifier();
        self.function_flags = flags;
        let id = id?;
        if !self.check(&TokenKind::Arrow) {
            return Err(Error::SyntaxError(
                "Expected '=>' after async arrow parameter".into(),
            ));
        }
        // The awaits of its body are not the outer function's.
        let last_yield_end = self.last_yield_end;
        let arrow = self.parse_arrow_function_body(start, vec![id], Vec::new(), true);
        self.last_yield_end = last_yield_end;
        arrow
    }

    /// `async (...)` starting at byte `start`: an async arrow function's
    /// head when `=>` follows, a call of `async` otherwise (ES2017 14.7
    /// CoverCallExpressionAndAsyncArrowHead). It is read as a call, and
    /// read again as the parameters of an async arrow function when it is
    /// one, so that `await` is no name in them.
    #[inline(never)]
    fn parse_async_arrow_or_call(&mut self, start: usize) -> Result<Expression, Error> {
        let snapshot = self.snapshot();
        self.advance(); // `async`
        let paren = self.current.span.start;
        if !self.known_async_arrow_head(paren) {
            self.advance(); // `(`
            let arguments = self.parse_arguments()?;
            self.expect(&TokenKind::RightParen)?;
            if !self.check(&TokenKind::Arrow) {
                return Ok(Expression::Call(CallExpression {
                    callee: Box::new(Expression::Identifier(Identifier {
                        name: "async".to_owned(),
                    })),
                    arguments,
                }));
            }
            // No YieldExpression (in a generator) or AwaitExpression (in an
            // async function) in the cover (ES2017 14.7.1), which the
            // second reading, with neither, would take for names.
            if self.last_yield_end > paren {
                return Err(yield_in_arrow_parameters());
            }
            self.note_async_arrow_head(paren);
        }
        self.restore(snapshot);
        self.advance(); // `async`
        // ArrowFormalParameters[~Yield, +Await]; the awaits of its body are
        // not the outer function's.
        let (flags, last_yield_end) = (self.function_flags, self.last_yield_end);
        self.function_flags = ASYNC | ASYNC_PARAMETERS;
        let outer_start = std::mem::replace(&mut self.async_arrow_start, paren);
        let arrow = self.parse_parenthesized();
        self.async_arrow_start = outer_start;
        (self.function_flags, self.last_yield_end) = (flags, last_yield_end);
        let mut arrow = arrow?;
        if let Expression::Arrow(a) = &mut arrow {
            a.span.start = start;
            a.is_async = true;
        }
        Ok(arrow)
    }

    /// Whether the `(` at byte `paren` is known to start an async arrow
    /// function's parameters (see [`Parser::async_arrow_heads`]).
    #[inline(never)]
    fn known_async_arrow_head(&self, paren: usize) -> bool {
        self.async_arrow_heads.contains(&paren)
    }

    #[inline(never)]
    fn note_async_arrow_head(&mut self, paren: usize) {
        self.async_arrow_heads.insert(paren);
    }

    /// Whether the current token is an `async` that starts an async method,
    /// `async name(...)`, with no line break after it (ES2017 14.6): a name
    /// follows, not what would make `async` the name.
    #[inline(never)]
    fn at_async_method(&self) -> bool {
        self.check_contextual("async")
            && self.peek_on_same_line().is_some_and(|next| {
                !matches!(
                    next.kind,
                    TokenKind::LeftParen
                        | TokenKind::Colon
                        | TokenKind::Comma
                        | TokenKind::RightBrace
                        | TokenKind::Equal
                        | TokenKind::Semicolon
                        | TokenKind::LessThan
                        | TokenKind::Question
                        | TokenKind::Bang
                        | TokenKind::Eof
                )
            })
    }

    /// An async method of an object literal, `async name(params) { body }`,
    /// at the `async`, whose offset is `start`.
    #[inline(never)]
    fn parse_async_method(&mut self, start: usize) -> Result<Property, Error> {
        self.advance(); // `async`
        if self.check(&TokenKind::Star) {
            return Err(async_generator_error());
        }
        let key = self.parse_property_name()?;
        let value = self.parse_method_function_of(start, ASYNC)?;
        Ok(Property {
            key,
            value,
            shorthand: false,
            method: true,
            kind: PropertyKind::Init,
        })
    }

    /// Consumes a `*` if it comes next, as after `function` in a generator
    /// declaration or expression, or before a generator method's name.
    fn eat_star(&mut self) -> bool {
        let star = self.check(&TokenKind::Star);
        if star {
            self.advance();
        }
        star
    }

    /// TypeScript: a declaration that only TypeScript has, lowered or
    /// erased, or `None` when the current token starts an ordinary
    /// statement. The keywords are contextual: each starts a declaration
    /// only when the next token, on the same line, can continue one;
    /// otherwise it is an ordinary identifier.
    #[inline(never)]
    fn parse_typescript_statement(&mut self) -> Result<Option<Statement>, Error> {
        match &self.current.kind {
            TokenKind::Type if self.next_is_name_on_same_line() => {
                self.skip_type_alias()?;
                return Ok(Some(Statement::Empty));
            }
            TokenKind::Interface if self.next_is_name_on_same_line() => {
                self.skip_interface()?;
                return Ok(Some(Statement::Empty));
            }
            TokenKind::Declare if self.declares_const_enum() => {
                // `declare const enum`: `tsc` inlines its members where they
                // are used; the enum object does the same at run time.
                self.advance(); // `declare`
                self.advance(); // `const`
                return self.parse_enum_declaration().map(Some);
            }
            TokenKind::Declare if self.next_starts_ambient_declaration() => {
                self.skip_declare_statement()?;
                return Ok(Some(Statement::Empty));
            }
            TokenKind::Namespace if self.next_is_name_on_same_line() => {
                return self.parse_namespace_declaration().map(Some);
            }
            TokenKind::Abstract
                if self
                    .peek_on_same_line()
                    .is_some_and(|next| next.kind == TokenKind::Class) =>
            {
                // `abstract class`: the class is parsed as usual.
                self.advance();
            }
            TokenKind::Enum => {
                // Parse enum and convert to JavaScript
                return self.parse_enum_declaration().map(Some);
            }
            TokenKind::Const
                if self
                    .peek_on_same_line()
                    .is_some_and(|next| next.kind == TokenKind::Enum) =>
            {
                // `const enum`: lowered like any enum.
                self.advance();
                return self.parse_enum_declaration().map(Some);
            }
            TokenKind::Import if self.next_is_name_on_same_line() => {
                return self.parse_import_alias().map(Some);
            }
            TokenKind::Identifier(word) if word == "module" && self.next_is_name_on_same_line() => {
                return self.parse_namespace_declaration().map(Some);
            }
            _ => {}
        }
        self.ts_keyword_as_identifier();
        Ok(None)
    }

    /// Parses `(params): Type` of a function declaration, up to its body.
    /// Returns `None` for a TypeScript overload signature, which has no
    /// body. Kept out of line, so its locals are not on the stack while the
    /// body is parsed.
    #[inline(never)]
    fn parse_function_signature(&mut self) -> Result<Option<FunctionParts>, Error> {
        self.expect(&TokenKind::LeftParen)?;
        let parameters = self.parse_parameters()?;
        self.expect(&TokenKind::RightParen)?;

        // TypeScript: skip return type annotation
        self.skip_return_type()?;

        if self.is_typescript_mode() && !self.check(&TokenKind::LeftBrace) {
            self.consume_semicolon()?;
            return Ok(None);
        }
        parameters.into_parts().map(Some)
    }

    /// The span from byte `start` to the end of the token just consumed.
    fn span_from(&self, start: usize) -> Span {
        Span::new(start, self.previous.span.end)
    }

    /// Parses a parameter list, up to the `)`: see [`Parameters`]. A
    /// generator's may hold no YieldExpression (ES2015 14.4.1).
    fn parse_parameters(&mut self) -> Result<Parameters, Error> {
        let outer = self.function_flags;
        // GENERATOR_PARAMETERS and ASYNC_PARAMETERS are the bits after
        // GENERATOR and ASYNC.
        self.function_flags |= (self.function_flags & (GENERATOR | ASYNC)) << 1;
        // Only the constructor's own list collects parameter properties,
        // not one nested in its default values.
        let collect = std::mem::take(&mut self.constructor_parameters_next);
        let outer_collect = std::mem::replace(&mut self.collecting_parameter_properties, collect);
        let parameters = self.parse_parameter_list();
        self.function_flags = outer;
        self.collecting_parameter_properties = outer_collect;
        parameters
    }

    fn parse_parameter_list(&mut self) -> Result<Parameters, Error> {
        let mut params = Vec::new();
        let mut defaults = Vec::new();
        let mut rest = false;
        // The pattern statement of the parameter being read, if it
        // destructures, which follows its default value's.
        let mut pattern = Vec::new();

        if !self.check(&TokenKind::RightParen) {
            loop {
                // TypeScript: a `this: Type` parameter only types `this`.
                if self.is_typescript_mode() && self.check(&TokenKind::This) {
                    self.advance();
                    self.skip_optional_type_annotation()?;
                    if !self.check(&TokenKind::Comma) {
                        break;
                    }
                    self.advance();
                    continue;
                }

                // TypeScript: skip access modifiers in constructor params
                self.skip_access_modifiers()?;

                // A rest parameter, which must come last.
                if self.check(&TokenKind::Ellipsis) {
                    self.advance();
                    rest = true;
                }

                let name = self.parse_parameter_target(params.len(), &mut pattern)?;

                // TypeScript: skip optional marker and type annotation
                self.skip_optional_type_annotation()?;

                if rest {
                    if self.check(&TokenKind::Equal) {
                        return Err(Error::SyntaxError(
                            "Rest parameter may not have a default initializer".into(),
                        ));
                    }
                    params.push(name);
                    if self.check(&TokenKind::Comma) {
                        return Err(Error::SyntaxError(
                            "Rest parameter must be last formal parameter".into(),
                        ));
                    }
                    break;
                }

                if self.check(&TokenKind::Equal) {
                    self.advance();
                    let value = self.with_in_allowed(true, Self::parse_assignment)?;
                    defaults.push(Statement::ParameterDefault(ParameterDefault {
                        name: name.clone(),
                        value,
                    }));
                }
                defaults.append(&mut pattern);
                params.push(name);

                if !self.check(&TokenKind::Comma) {
                    break;
                }
                self.advance();
                // A trailing comma, `(a, b,)` (ES2017 14.1).
                if self.check(&TokenKind::RightParen) {
                    break;
                }
            }
        }

        Ok(Parameters {
            names: params,
            defaults,
            rest,
            rest_pattern: pattern,
        })
    }

    /// The target of parameter `index`: its name, or for a destructuring
    /// parameter, which binds its pattern from a hidden slot, the slot's
    /// name, with its [`Statement::ParameterPattern`] pushed to `pattern`.
    /// Out of line, keeping [`Parser::parse_parameters`]' frame small.
    #[inline(never)]
    fn parse_parameter_target(
        &mut self,
        index: usize,
        pattern: &mut Vec<Statement>,
    ) -> Result<Identifier, Error> {
        if !matches!(
            self.current.kind,
            TokenKind::LeftBrace | TokenKind::LeftBracket
        ) {
            return self.expect_identifier();
        }
        let target = self.parse_binding_target()?;
        Ok(parameter_pattern(index, target, pattern))
    }

    fn parse_function_body(&mut self) -> Result<Vec<Statement>, Error> {
        if self.is_typescript_mode() {
            return self.parse_function_body_ts();
        }
        self.parse_body()
    }

    /// TypeScript: [`Parser::parse_function_body`], a declaration scope
    /// (see [`Parser::declaration_scope`]).
    #[inline(never)]
    fn parse_function_body_ts(&mut self) -> Result<Vec<Statement>, Error> {
        let start = self.current.span.start;
        let outer_scope = self.declaration_scope.replace(start);
        self.enter_enum_scope(None, Some(start), (start, ScopeKind::Body));
        let body = self.parse_body();
        self.enum_scopes.pop();
        self.declaration_scope = outer_scope;
        body
    }

    /// TypeScript: how to find what an exported import alias names, the
    /// dotted name `path`, from where it is declared: the declarations of
    /// the scopes it is in are fixed, so a name one of them declares is
    /// found now; the members of the namespaces it is in may grow, so they
    /// are looked up when it is used (see [`AliasTarget`]).
    fn alias_target(&self, path: Vec<String>) -> AliasTarget {
        let members = self.namespace_members();
        let mut steps = Vec::new();
        for (depth, scope) in self.enum_scopes.iter().enumerate().rev() {
            match scope.names.get(&path[0]) {
                Some(Binding::Value | Binding::Const(_)) | None => {}
                Some(Binding::Entity(key)) => {
                    steps.push(AliasStep::Found(key.clone()));
                    break;
                }
                Some(Binding::Alias(target)) => {
                    let target: Vec<&str> = target.iter().map(String::as_str).collect();
                    let key = resolve_entity(
                        &self.enum_scopes[..=depth],
                        &self.enum_values,
                        &members,
                        &target,
                        true,
                    );
                    steps.push(AliasStep::Found(key));
                    break;
                }
            }
            if let Some(namespace) = &scope.namespace {
                steps.push(AliasStep::Namespace(namespace.clone()));
            }
        }
        AliasTarget { path, steps }
    }

    /// TypeScript: what the namespaces export, for [`resolve_entity`].
    fn namespace_members(&self) -> NamespaceMembers<'_> {
        NamespaceMembers {
            exports: [&self.known_namespace_exports, &self.namespace_exports],
            aliases: [&self.known_namespace_aliases, &self.namespace_aliases],
            enums: &self.known_enum_values,
            instantiated: [
                &self.known_instantiated_namespaces,
                &self.instantiated_namespaces,
            ],
        }
    }

    /// TypeScript: enters a scope for [`resolve_entity`], which declares the
    /// pending parameters; inside the namespace whose key is `namespace`.
    /// `hoisting` is the key of a function, namespace body or the program,
    /// whose `var` and function declarations, those further on included,
    /// it declares too; `None` for a block.
    fn enter_enum_scope(
        &mut self,
        namespace: Option<String>,
        hoisting: Option<usize>,
        start: ScopeKey,
    ) {
        let mut names: HashMap<String, Binding> = self
            .pending_parameters
            .drain(..)
            .map(|name| (name, Binding::Value))
            .collect();
        if let Some(hoisted) = hoisting.and_then(|key| self.known_hoisted_names.get(&key)) {
            for (name, binding) in hoisted {
                names.entry(name.clone()).or_insert_with(|| binding.clone());
            }
        }
        // Its `let`s and `const`s, which hide outer names from its start.
        if let Some(lexical) = self.known_lexical_names.get(&start) {
            for (name, binding) in lexical {
                names.entry(name.clone()).or_insert_with(|| binding.clone());
            }
        }
        self.enum_scopes.push(EnumScope {
            names,
            namespace,
            hoisting,
            lexical: Some(start),
            renamed: HashMap::new(),
        });
    }

    /// TypeScript: starts the scopes of a pass with the program's.
    fn enter_program_enum_scope(&mut self) {
        self.enum_scopes.clear();
        self.enter_enum_scope(None, Some(usize::MAX), (usize::MAX, ScopeKind::Body));
    }

    /// TypeScript: notes the parameters of the function whose body is
    /// parsed next, which shadow enums of the same names.
    fn note_parameters(&mut self, params: &[Identifier]) {
        if self.is_typescript_mode() {
            self.pending_parameters = params.iter().map(|p| p.name.clone()).collect();
        }
    }

    /// TypeScript: notes the namespace `name`, whose key is `key`, in the
    /// scope its declaration is in: it hides an outer enum of the same
    /// name, and `name.E.A` finds the members of its enum `E`. Its
    /// function's variable is hoisted, as `var`.
    fn note_namespace_name(&mut self, name: &Identifier, key: String) {
        let Some(scope) = self
            .enum_scopes
            .iter_mut()
            .rev()
            .find(|scope| scope.hoisting.is_some())
        else {
            return;
        };
        // Merged with an enum, it is the enum's: their keys are the same.
        match scope.names.get_mut(&name.name) {
            Some(Binding::Entity(Some(_))) => {}
            Some(entry) => *entry = Binding::Entity(Some(key.clone())),
            None => {
                scope
                    .names
                    .insert(name.name.clone(), Binding::Entity(Some(key.clone())));
            }
        }
        // Before its declaration, in the second pass, it is known all the
        // same: its key is the same in both, though the values of its enums
        // are known only once they are declared.
        if let Some(hoisting) = scope.hoisting {
            self.hoisted_names
                .entry(hoisting)
                .or_default()
                .insert(name.name.clone(), Binding::Entity(Some(key)));
        }
    }

    /// TypeScript: notes the alias `import name = path`, which stands for
    /// what `path` names, hoisted as `var`.
    fn note_import_alias(&mut self, name: &Identifier, path: &[Identifier]) {
        let binding = Binding::Alias(path.iter().map(|part| part.name.clone()).collect());
        let Some(scope) = self
            .enum_scopes
            .iter_mut()
            .rev()
            .find(|scope| scope.hoisting.is_some())
        else {
            return;
        };
        scope.names.insert(name.name.clone(), binding.clone());
        if let Some(hoisting) = scope.hoisting {
            self.hoisted_names
                .entry(hoisting)
                .or_default()
                .insert(name.name.clone(), binding);
        }
    }

    /// TypeScript: notes a name the current scope declares, which shadows
    /// an enum of the same name in an enclosing scope. A `var` or function
    /// declaration (`hoisted`) declares it in the enclosing function,
    /// namespace body or program, from its start.
    /// TypeScript: notes `const name = init`, without a type, when `init`
    /// has a constant value, as `tsc` finds it: in the scope it is
    /// declared in, or as what the namespace being parsed exports.
    fn note_constant(&mut self, name: &Identifier, init: &Expression, exported: bool) {
        if !self.is_typescript_mode() {
            return;
        }
        let Some(value) = self.constant_value(init) else {
            return;
        };
        if exported {
            let key = format!("{}.{}", self.namespace_path.join("."), name.name);
            self.namespace_consts.insert(key, value);
        } else if let Some(scope) = self.enum_scopes.last_mut() {
            scope
                .names
                .insert(name.name.clone(), Binding::Const(value.clone()));
            if let Some(start) = scope.lexical {
                self.lexical_names
                    .entry(start)
                    .or_default()
                    .insert(name.name.clone(), Binding::Const(value));
            }
        }
    }

    /// TypeScript: whether the code being parsed is in a function, which
    /// runs later than the declarations after it are made, so that it may
    /// use the `const`s of namespace declarations further on.
    fn in_deferred_code(&self) -> bool {
        self.enum_scopes.iter().any(|scope| {
            scope.namespace.is_none()
                && scope
                    .hoisting
                    .is_some_and(|hoisting| hoisting != usize::MAX)
        })
    }

    /// TypeScript: the constant value of an expression outside an enum, as
    /// `tsc` evaluates it (see [`evaluate_constant`]).
    fn constant_value(&self, value: &Expression) -> Option<ConstValue> {
        let members = self.namespace_members();
        let none = HashMap::new();
        let known_consts = if self.in_deferred_code() {
            &self.known_namespace_consts
        } else {
            &none
        };
        let others = |path: &[&str], member: &str, dotted: bool| {
            other_constant(
                &self.enum_scopes,
                &self.enum_values,
                &self.enum_members,
                [known_consts, &self.namespace_consts],
                &members,
                (path, member, dotted),
            )
        };
        let limits = ConstLimits {
            stack_budget: self.stack_budget,
            string_bytes: &self.constant_string_bytes,
        };
        evaluate_constant(value, &[], &HashMap::new(), &others, &limits)
    }

    fn note_declared_name(&mut self, name: &Identifier, hoisted: bool) {
        let scope = if hoisted {
            self.enum_scopes
                .iter_mut()
                .rev()
                .find(|scope| scope.hoisting.is_some())
        } else {
            self.enum_scopes.last_mut()
        };
        let Some(scope) = scope else {
            return;
        };
        if hoisted {
            scope
                .names
                .entry(name.name.clone())
                .or_insert(Binding::Value);
        } else {
            // A `let` or `const`: its value is noted after (see
            // `note_constant`).
            scope.names.insert(name.name.clone(), Binding::Value);
            if let Some(start) = scope.lexical {
                self.lexical_names
                    .entry(start)
                    .or_default()
                    .insert(name.name.clone(), Binding::Value);
            }
        }
        if hoisted && let Some(key) = scope.hoisting {
            self.hoisted_names
                .entry(key)
                .or_default()
                .entry(name.name.clone())
                .or_insert(Binding::Value);
        }
    }

    fn parse_if_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'if'
        self.expect(&TokenKind::LeftParen)?;
        let test = self.parse_expression()?;
        self.expect(&TokenKind::RightParen)?;
        let consequent = Box::new(self.parse_substatement()?);
        let alternate = if self.check(&TokenKind::Else) {
            self.advance();
            Some(Box::new(self.parse_substatement()?))
        } else {
            None
        };

        Ok(Statement::If(IfStatement {
            line: 0,
            test,
            consequent,
            alternate,
        }))
    }

    fn parse_switch_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'switch'
        self.expect(&TokenKind::LeftParen)?;
        let discriminant = self.parse_expression()?;
        self.expect(&TokenKind::RightParen)?;
        self.expect(&TokenKind::LeftBrace)?;

        let cases = if self.is_typescript_mode() {
            self.parse_switch_cases_ts()?
        } else {
            self.parse_switch_cases()?
        };

        self.expect(&TokenKind::RightBrace)?;

        Ok(Statement::Switch(SwitchStatement {
            line: 0,
            discriminant,
            cases,
        }))
    }

    /// TypeScript: [`Parser::parse_switch_cases`], which are a block (a
    /// declaration scope, see [`Parser::declaration_scope`]): their `let`,
    /// `const` and enum declarations its own, not the discriminant's.
    #[inline(never)]
    fn parse_switch_cases_ts(&mut self) -> Result<Vec<SwitchCase>, Error> {
        let start = self.current.span.start;
        let outer_scope = self.declaration_scope.replace(start);
        self.enter_enum_scope(None, None, (start, ScopeKind::Switch));
        let cases = self.parse_switch_cases();
        let scope = self.enum_scopes.pop();
        self.declaration_scope = outer_scope;
        let cases = cases?;
        let Some(scope) = scope.filter(|scope| !scope.renamed.is_empty()) else {
            return Ok(cases);
        };
        // The enums declared in the cases (see `block_enum_variable`),
        // renamed in the cases alone, which the qualifier scopes as one
        // block.
        let mut body = [Statement::Switch(SwitchStatement {
            line: 0,
            discriminant: Expression::Literal(Literal::Undefined),
            cases,
        })];
        ExportQualifier::renaming(
            &scope.renamed,
            self.stack_budget,
            self.strict,
            &mut self.interrupt,
        )
        .qualify_block(&mut body)?;
        let [Statement::Switch(switch)] = body else {
            unreachable!("the body is the switch statement built above");
        };
        Ok(switch.cases)
    }

    /// The case clauses of a switch statement, after its `{`.
    #[inline(always)]
    fn parse_switch_cases(&mut self) -> Result<Vec<SwitchCase>, Error> {
        let mut cases = Vec::new();
        let mut seen_default = false;

        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            let test = if self.check(&TokenKind::Case) {
                self.advance();
                let expr = self.parse_expression()?;
                self.expect(&TokenKind::Colon)?;
                Some(expr)
            } else if self.check(&TokenKind::Default) {
                // At most one default clause (ES5 12.11).
                if seen_default {
                    return Err(Error::SyntaxError(
                        "More than one default clause in switch statement".into(),
                    ));
                }
                seen_default = true;
                self.advance();
                self.expect(&TokenKind::Colon)?;
                None
            } else {
                return Err(Error::SyntaxError("Expected 'case' or 'default'".into()));
            };

            let mut consequent = Vec::new();
            while !self.check(&TokenKind::Case)
                && !self.check(&TokenKind::Default)
                && !self.check(&TokenKind::RightBrace)
                && !self.is_at_end()
            {
                consequent.push(self.parse_statement()?);
            }

            cases.push(SwitchCase { test, consequent });
        }
        Ok(cases)
    }

    fn parse_while_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'while'
        self.expect(&TokenKind::LeftParen)?;
        let test = self.parse_expression()?;
        self.expect(&TokenKind::RightParen)?;
        let body = Box::new(self.parse_substatement()?);

        Ok(Statement::While(WhileStatement {
            line: 0,
            test,
            body,
        }))
    }

    fn parse_do_while_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'do'
        let body = Box::new(self.parse_substatement()?);
        self.expect(&TokenKind::While)?;
        self.expect(&TokenKind::LeftParen)?;
        let test = self.parse_expression()?;
        self.expect(&TokenKind::RightParen)?;
        // As in ES2015 and every browser, a `;` is inserted after the `)`
        // of a do-while even without a line terminator.
        if self.check(&TokenKind::Semicolon) {
            self.advance();
        }

        Ok(Statement::DoWhile(DoWhileStatement {
            line: 0,
            body,
            test,
        }))
    }

    #[inline(always)]
    fn parse_for_statement(&mut self) -> Result<Statement, Error> {
        if self.is_typescript_mode() {
            return self.parse_for_statement_ts();
        }
        self.parse_for_statement_inner()
    }

    /// TypeScript: [`Parser::parse_for_statement`], whose `let` and
    /// `const` declarations are in a scope of their own.
    #[inline(never)]
    fn parse_for_statement_ts(&mut self) -> Result<Statement, Error> {
        let start = self.current.span.start;
        self.enter_enum_scope(None, None, (start, ScopeKind::For));
        let statement = self.parse_for_statement_inner();
        self.enum_scopes.pop();
        statement
    }

    fn parse_for_statement_inner(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'for'
        self.expect(&TokenKind::LeftParen)?;

        // Check for for-in/for-of with variable declaration
        if matches!(
            self.current.kind,
            TokenKind::Var | TokenKind::Let | TokenKind::Const
        ) {
            let annotated = self.is_typescript_mode() && {
                let mut scanner = self.scanner.clone();
                next_token(&mut scanner);
                next_token(&mut scanner).kind == TokenKind::Colon
            };
            let decl = self.with_in_allowed(false, Self::parse_variable_declaration_no_semi)?;

            // Check if this is for-in or for-of
            if self.check(&TokenKind::In) {
                if annotated {
                    return Err(Error::SyntaxError(
                        "The variable of a for-in statement cannot have a type annotation".into(),
                    ));
                }
                self.advance();
                let right = self.parse_expression()?;
                self.expect(&TokenKind::RightParen)?;
                let body = Box::new(self.parse_substatement()?);
                return Ok(Statement::ForIn(ForInStatement {
                    line: 0,
                    left: ForInLeft::Declaration(Box::new(decl)),
                    right,
                    body,
                }));
            } else if self.check_contextual("of") {
                self.advance();
                let right = self.with_in_allowed(true, Self::parse_assignment)?;
                self.expect(&TokenKind::RightParen)?;
                let body = Box::new(self.parse_substatement()?);
                return Ok(Statement::ForOf(ForOfStatement {
                    left: ForInLeft::Declaration(Box::new(decl)),
                    right,
                    body,
                    is_await: false,
                }));
            }

            // Regular for loop with declaration
            require_pattern_initializers(&decl)?;
            self.expect(&TokenKind::Semicolon)?;
            let test = if self.check(&TokenKind::Semicolon) {
                None
            } else {
                Some(self.parse_expression()?)
            };
            self.expect(&TokenKind::Semicolon)?;
            let update = if self.check(&TokenKind::RightParen) {
                None
            } else {
                Some(self.parse_expression()?)
            };
            self.expect(&TokenKind::RightParen)?;
            let body = Box::new(self.parse_substatement()?);

            return Ok(Statement::For(ForStatement {
                line: 0,
                init: Some(ForInit::Declaration(Box::new(decl))),
                test,
                update,
                body,
            }));
        }

        // Check for empty init or expression
        let init = if self.check(&TokenKind::Semicolon) {
            None
        } else {
            let starts_async = self.check_contextual("async");
            // `let` here is an identifier (a declaration would have been
            // read above), which may not start a for-of head (ES2015
            // 13.7.5's lookahead ∉ {let}); `for (let.x in o)` is fine.
            let starts_let = self.check_contextual("let");
            let expr = self.with_in_allowed(false, Self::parse_expression)?;
            if starts_let && self.check_contextual("of") {
                return Err(Error::SyntaxError(
                    "The left-hand side of a for-of loop may not start with 'let'".into(),
                ));
            }
            // `for (async of x)` would read as an async arrow head (ES2017
            // 13.7.5's lookahead ∉ {async of}); `for ((async) of x)` is fine.
            if starts_async
                && matches!(&expr, Expression::Identifier(id) if id.name == "async")
                && self.check_contextual("of")
            {
                return Err(Error::SyntaxError(
                    "The left-hand side of a for-of loop may not be 'async'".into(),
                ));
            }

            // Check if this is for-in or for-of with expression
            if self.check(&TokenKind::In) {
                self.advance();
                let left = for_in_left(expr)?;
                let right = self.parse_expression()?;
                self.expect(&TokenKind::RightParen)?;
                let body = Box::new(self.parse_substatement()?);
                return Ok(Statement::ForIn(ForInStatement {
                    line: 0,
                    left,
                    right,
                    body,
                }));
            } else if self.check_contextual("of") {
                self.advance();
                let left = for_in_left(expr)?;
                let right = self.with_in_allowed(true, Self::parse_assignment)?;
                self.expect(&TokenKind::RightParen)?;
                let body = Box::new(self.parse_substatement()?);
                return Ok(Statement::ForOf(ForOfStatement {
                    left,
                    right,
                    body,
                    is_await: false,
                }));
            }

            Some(ForInit::Expression(expr))
        };

        self.expect(&TokenKind::Semicolon)?;

        // Parse test
        let test = if self.check(&TokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect(&TokenKind::Semicolon)?;

        // Parse update
        let update = if self.check(&TokenKind::RightParen) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect(&TokenKind::RightParen)?;

        let body = Box::new(self.parse_substatement()?);

        Ok(Statement::For(ForStatement {
            line: 0,
            init,
            test,
            update,
            body,
        }))
    }

    fn parse_throw_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'throw'
        if self.newline_before() {
            return Err(Error::SyntaxError("Illegal newline after throw".into()));
        }
        let argument = self.parse_expression()?;
        self.consume_semicolon()?;
        Ok(Statement::Throw(ThrowStatement { line: 0, argument }))
    }

    fn parse_try_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'try'
        self.expect(&TokenKind::LeftBrace)?;
        let block = self.parse_block_body()?;

        let handler = if self.check(&TokenKind::Catch) {
            self.advance();
            let param = if self.check(&TokenKind::LeftParen) {
                self.advance();
                let param = self.parse_binding_target()?;
                // TypeScript: `catch (e: unknown)`.
                self.skip_type_annotation()?;
                self.expect(&TokenKind::RightParen)?;
                let names: Vec<Identifier> = param.bound_names().into_iter().cloned().collect();
                // ES2015 13.15.1: the names may not repeat.
                reject_duplicate_parameters(&names)?;
                self.note_parameters(&names);
                Some(param)
            } else {
                None
            };
            self.expect(&TokenKind::LeftBrace)?;
            let body = self.parse_block_body()?;
            Some(CatchClause { param, body })
        } else {
            None
        };

        let finalizer = if self.check(&TokenKind::Finally) {
            self.advance();
            self.expect(&TokenKind::LeftBrace)?;
            Some(self.parse_block_body()?)
        } else {
            None
        };

        if handler.is_none() && finalizer.is_none() {
            return Err(Error::SyntaxError(
                "Try statement must have catch or finally".into(),
            ));
        }

        Ok(Statement::Try(TryStatement {
            block,
            handler,
            finalizer,
        }))
    }

    fn parse_block_body(&mut self) -> Result<BlockStatement, Error> {
        let body = self.parse_block_statements()?;
        self.expect(&TokenKind::RightBrace)?;
        Ok(BlockStatement { body })
    }

    /// The statements of a block, up to its `}`.
    fn parse_block_statements(&mut self) -> Result<Vec<Statement>, Error> {
        if self.is_typescript_mode() {
            return self.parse_block_statements_ts();
        }
        self.parse_statement_list()
    }

    /// TypeScript: [`Parser::parse_block_statements`], a declaration scope
    /// (see [`Parser::declaration_scope`]).
    #[inline(never)]
    fn parse_block_statements_ts(&mut self) -> Result<Vec<Statement>, Error> {
        let start = self.current.span.start;
        let outer_scope = self.declaration_scope.replace(start);
        self.enter_enum_scope(None, None, (start, ScopeKind::Block));
        let body = self.parse_statement_list();
        let scope = self.enum_scopes.pop();
        self.declaration_scope = outer_scope;
        let mut body = body?;
        // The enums declared in the block are its own, held in variables
        // of their own (see `block_enum_variable`).
        if let Some(scope) = scope
            && !scope.renamed.is_empty()
        {
            ExportQualifier::renaming(
                &scope.renamed,
                self.stack_budget,
                self.strict,
                &mut self.interrupt,
            )
            .qualify_block(&mut body)?;
        }
        Ok(body)
    }

    /// Statements up to a `}` or the end.
    #[inline(always)]
    fn parse_statement_list(&mut self) -> Result<Vec<Statement>, Error> {
        let mut body = Vec::new();
        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            body.push(self.parse_statement()?);
        }
        Ok(body)
    }

    fn check_identifier(&self, name: &str) -> bool {
        matches!(&self.current.kind, TokenKind::Identifier(s) if s == name)
    }

    /// Whether the current token is the name `yield`, however spelled,
    /// in a generator, or `await` in an async function, where it is no
    /// name (ES2015 12.1.1, ES2017 12.1.1). Out of line, keeping the
    /// recursive callers' frames small.
    #[inline(never)]
    fn at_reserved_in_function(&self) -> bool {
        (self.function_flags & GENERATOR != 0 && self.check_identifier("yield"))
            || (self.function_flags & ASYNC != 0 && self.check_identifier("await"))
    }

    /// Whether `id` is `yield` in a generator or `await` in an async
    /// function, which is no name there.
    #[inline(never)]
    fn reserved_in_function(&self, id: &Identifier) -> bool {
        (self.function_flags & GENERATOR != 0 && id.name == "yield")
            || (self.function_flags & ASYNC != 0 && id.name == "await")
    }

    /// Whether `name`, a function expression's, is `yield` for a generator
    /// (ES2015 14.4.1) or `await` for an async function (ES2017 14.6.1),
    /// as `async_next` says.
    #[inline(never)]
    fn reserved_function_name(&self, name: &str, generator: bool) -> bool {
        (generator && name == "yield") || (self.async_next && name == "await")
    }

    /// Whether a trailing comma comes before the `)` just read, which only
    /// arrow parameters may have.
    #[inline(never)]
    fn after_trailing_comma(&self) -> bool {
        self.trailing_comma_at == self.previous.span.start
    }

    /// What starts a class element's method: `async` (read, giving
    /// [`ASYNC`]), `*` (read, giving [`GENERATOR`]) or neither (0); `async
    /// *`, an async generator, gives both.
    #[inline(never)]
    fn eat_method_prefix(&mut self) -> u8 {
        if self.eat_star() {
            return GENERATOR;
        }
        if !self.at_async_method() {
            return 0;
        }
        self.advance();
        if self.check(&TokenKind::Star) {
            return ASYNC | GENERATOR;
        }
        ASYNC
    }

    /// [`Parser::parse_method_function`] for a method that `prefix`, from
    /// [`Parser::eat_method_prefix`], makes a generator or async.
    #[inline(never)]
    fn parse_method_function_of(&mut self, start: usize, prefix: u8) -> Result<Expression, Error> {
        self.async_next = prefix == ASYNC;
        let method = self.parse_method_function(start, prefix == GENERATOR);
        self.async_next = false;
        let mut method = method?;
        if let Expression::Function(f) = &mut method {
            f.is_async = prefix == ASYNC;
        }
        Ok(method)
    }

    /// Sets the flags of an arrow function's body, async if `is_async` or
    /// if its parameters start at `start`, the `(` of an async arrow
    /// function's (see `async_arrow_start`), and returns the ones before.
    #[inline(never)]
    fn enter_arrow_body(&mut self, start: usize, is_async: bool) -> u8 {
        let is_async = is_async || start == self.async_arrow_start;
        std::mem::replace(&mut self.function_flags, if is_async { ASYNC } else { 0 })
    }

    /// The SyntaxError of `yield` in a generator or `await` in an async
    /// function used as a name, as the innermost function is one.
    #[cold]
    #[inline(never)]
    fn reserved_name_error(&self) -> Error {
        if self.function_flags & ASYNC != 0 {
            await_in_async_function()
        } else {
            yield_in_generator()
        }
    }

    /// Whether the current token starts an AwaitExpression: the name
    /// `await`, however spelled, in an async function.
    #[inline(never)]
    fn at_await(&self) -> bool {
        self.function_flags & ASYNC != 0 && self.check_identifier("await")
    }

    /// An AwaitExpression (ES2017 14.6), at the `await` of an async
    /// function: `await` and a UnaryExpression.
    #[inline(never)]
    fn parse_await(&mut self) -> Result<Expression, Error> {
        if !self.check_contextual("await") {
            return Err(Error::SyntaxError(
                "Keyword must not contain escaped characters".into(),
            ));
        }
        if self.function_flags & ASYNC_PARAMETERS != 0 {
            return Err(Error::SyntaxError(
                "Await expression not allowed in formal parameter".into(),
            ));
        }
        self.advance(); // `await`
        let argument = self.parse_unary()?;
        self.last_yield_end = self.previous.span.end;
        Ok(Expression::Await(Box::new(argument)))
    }

    /// Whether the current token is an `async` that starts an async
    /// function expression, `async function`, or an async arrow function,
    /// `async x =>` or `async (`, with no line break after it (ES2017
    /// 14.6, 14.7).
    #[inline(never)]
    fn at_async_head(&self) -> bool {
        // An arrow function is no MemberExpression, so `new async (...)`
        // constructs `async`; an async function expression is one.
        let new_callee = self.current.span.start == self.new_callee_start;
        self.check_contextual("async")
            && self
                .peek_on_same_line()
                .is_some_and(|next| match next.kind {
                    TokenKind::Function => true,
                    TokenKind::LeftParen | TokenKind::Identifier(_) => !new_callee,
                    _ => false,
                })
    }

    /// Whether the token just read ends an arrow function, which nothing
    /// may continue or take as an operand (see [`Parser::arrow_end`]).
    #[inline(never)]
    fn after_arrow(&self) -> bool {
        self.previous.span.end == self.arrow_end
    }

    /// `expression`, just read, unless it takes an arrow function as an
    /// operand: it ends where the arrow does but is not the arrow, as
    /// `typeof x => 1` or `1 + x => 1`. Out of line and the last call of
    /// [`Parser::parse_conditional`], whose frame every nested expression
    /// repeats.
    #[inline(never)]
    fn unless_arrow_operand(&self, expression: Expression) -> Result<Expression, Error> {
        if self.after_arrow() && !matches!(expression, Expression::Arrow(_)) {
            return Err(arrow_operand_error());
        }
        Ok(expression)
    }

    /// Whether the current token is an `async` that starts an async
    /// function declaration, `async function` with no line break between.
    #[inline(never)]
    fn at_async_function(&self) -> bool {
        self.check_contextual("async")
            && self
                .peek_on_same_line()
                .is_some_and(|next| next.kind == TokenKind::Function)
    }

    /// Whether the current token is the contextual keyword `name` spelled
    /// without escapes, which a keyword may not have (ES2015 11.6.2).
    fn check_contextual(&self, name: &str) -> bool {
        self.check_identifier(name) && self.current.span.end - self.current.span.start == name.len()
    }

    fn parse_variable_declaration_no_semi(&mut self) -> Result<VariableDeclaration, Error> {
        let kind = match &self.current.kind {
            TokenKind::Var => VariableKind::Var,
            TokenKind::Let => VariableKind::Let,
            TokenKind::Const => VariableKind::Const,
            _ => return Err(Error::SyntaxError("Expected variable keyword".into())),
        };
        self.advance();

        let mut declarations = Vec::new();

        loop {
            let id = self.parse_binding_target()?;
            if self.is_typescript_mode() {
                for name in id.bound_names() {
                    self.note_declared_name(name, kind == VariableKind::Var);
                }
            }

            // TypeScript: Skip type annotation
            self.skip_definite_assignment();
            let typed = self.check(&TokenKind::Colon);
            self.skip_type_annotation()?;

            let assertions = self.type_assertions;
            let init = if self.check(&TokenKind::Equal) {
                self.advance();
                Some(self.parse_assignment()?)
            } else {
                None
            };
            if kind == VariableKind::Const
                && !typed
                && assertions == self.type_assertions
                && let Some(init) = &init
                && let Pattern::Identifier(name) = &id
            {
                self.note_constant(name, init, false);
            }

            declarations.push(VariableDeclarator { id, init });

            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }

        Ok(VariableDeclaration {
            line: 0,
            kind,
            declarations,
        })
    }

    fn parse_return_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume 'return'
        // The expression must start on the same line (ES3 7.9.1).
        let argument = if self.check(&TokenKind::Semicolon)
            || self.check(&TokenKind::RightBrace)
            || self.is_at_end()
            || self.newline_before()
        {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.consume_semicolon()?;

        Ok(Statement::Return(ReturnStatement { line: 0, argument }))
    }

    fn parse_block_statement(&mut self) -> Result<Statement, Error> {
        self.advance(); // consume '{'
        let body = self.parse_block_statements()?;
        self.expect(&TokenKind::RightBrace)?;
        Ok(Statement::Block(BlockStatement { body }))
    }

    fn parse_expression_statement(&mut self) -> Result<Statement, Error> {
        // `async function` is a declaration (ES2017 14.6), which no
        // expression statement may start with.
        if self.at_async_function() {
            return self.parse_async_function_declaration();
        }
        // Check for labeled statement: identifier followed by colon
        if let TokenKind::Identifier(name) = &self.current.kind {
            let label_name = name.clone();
            // Peek ahead to see if next token is colon
            let next = self.scanner.peek_token();
            if next.kind == TokenKind::Colon {
                // This is a labeled statement; `yield` is no label in a
                // generator, nor `await` in an async function, however it
                // is spelled.
                if self.at_reserved_in_function() {
                    return Err(self.reserved_name_error());
                }
                self.advance(); // consume identifier
                self.advance(); // consume colon
                let body = self.parse_substatement()?;
                return Ok(Statement::Labeled(LabeledStatement {
                    label: Identifier { name: label_name },
                    body: Box::new(body),
                }));
            }
        }

        let first = matches!(
            self.current.kind,
            TokenKind::String(_) | TokenKind::StringUnits(_)
        )
        .then(|| self.token_text(&self.current).to_owned());
        let expression = self.parse_expression()?;
        self.consume_semicolon()?;
        // A string literal that is the whole expression: an expression
        // beginning with a string token parses to a string literal only
        // when nothing follows the token.
        let directive = first.filter(|_| {
            matches!(
                expression,
                Expression::Literal(Literal::String(_) | Literal::StringUnits(_))
            )
        });
        Ok(Statement::Expression(ExpressionStatement {
            line: 0,
            expression,
            directive,
        }))
    }

    /// Parses an expression: assignment expressions separated by the comma
    /// operator (ES3 11.14).
    pub fn parse_expression(&mut self) -> Result<Expression, Error> {
        let first = self.parse_assignment()?;
        if !self.check(&TokenKind::Comma) {
            return Ok(first);
        }
        let mut expressions = vec![first];
        while self.check(&TokenKind::Comma) {
            self.advance();
            expressions.push(self.parse_assignment()?);
        }
        Ok(Expression::Sequence(SequenceExpression { expressions }))
    }

    fn parse_assignment(&mut self) -> Result<Expression, Error> {
        self.guard_stack()?;
        // A name that starts with `(` is in parentheses.
        let opens_paren = self.check(&TokenKind::LeftParen);
        if self.function_flags & GENERATOR != 0 && self.check_contextual("yield") {
            return self.parse_yield();
        }
        let mut expr = self.parse_conditional()?;

        if self.check(&TokenKind::Equal) && is_pattern_literal(&expr) {
            // Out of line, and through the one exit below, keeping this
            // frame, which every nested expression repeats, small.
            return self.parse_destructuring_assignment(&mut expr);
        }
        if let Some(operator) = assignment_operator(&self.current.kind) {
            self.advance();
            let value = self.parse_assignment()?;
            return Ok(Expression::Assignment(AssignmentExpression {
                operator,
                parenthesized: opens_paren && matches!(expr, Expression::Identifier(_)),
                left: Box::new(expr),
                right: Box::new(value),
                in_parens: false,
            }));
        }

        Ok(expr)
    }

    /// An element of an array literal or an argument list: an assignment
    /// expression or a spread element, `...xs`.
    #[inline(always)]
    fn parse_element(&mut self) -> Result<Expression, Error> {
        if self.check(&TokenKind::Ellipsis) {
            return self.parse_spread();
        }
        self.parse_assignment()
    }

    /// `...xs` (ES2015 12.2.5 SpreadElement, 12.3 arguments).
    #[inline(never)]
    fn parse_spread(&mut self) -> Result<Expression, Error> {
        self.advance(); // `...`
        Ok(Expression::Spread(Box::new(self.parse_assignment()?)))
    }

    /// A YieldExpression (ES2015 14.4), at the `yield` of a generator:
    /// `yield`, `yield value` or `yield* iterable`. A line break after
    /// `yield` ends it, and so does a token that starts no expression. Out
    /// of line, keeping [`Parser::parse_assignment`]'s frame small.
    #[inline(never)]
    fn parse_yield(&mut self) -> Result<Expression, Error> {
        if self.function_flags & GENERATOR_PARAMETERS != 0 {
            return Err(Error::SyntaxError(
                "Yield expression not allowed in formal parameter".into(),
            ));
        }
        self.last_yield_end = self.current.span.end;
        self.advance(); // `yield`
        let delegate = !self.newline_before() && self.check(&TokenKind::Star);
        if delegate {
            self.advance();
        }
        let ends = self.newline_before()
            || matches!(
                self.current.kind,
                TokenKind::RightParen
                    | TokenKind::RightBracket
                    | TokenKind::RightBrace
                    | TokenKind::Comma
                    | TokenKind::Semicolon
                    | TokenKind::Colon
                    | TokenKind::Question
                    | TokenKind::In
                    | TokenKind::Eof
            );
        let argument = if delegate || !ends {
            Some(self.parse_assignment()?)
        } else {
            None
        };
        Ok(Expression::Yield(Box::new(YieldExpression {
            argument,
            delegate,
        })))
    }

    /// Runs `parse` for the parameters and body of a function, a generator
    /// if `generator`: `yield` is read as that function has it, and the
    /// YieldExpressions it holds are not counted as the outer function's.
    /// The outer state comes back however `parse` ends (a TypeScript
    /// reading that is given up also restores it from its snapshot).
    fn in_function<R>(
        &mut self,
        generator: bool,
        parse: impl FnOnce(&mut Self) -> Result<R, Error>,
    ) -> Result<R, Error> {
        let outer = self.enter_function(generator);
        let result = parse(self);
        self.leave_function(outer);
        result
    }

    /// Enters a function, a generator if `generator`, and async if the
    /// `async` that started it set `async_next`; returns the state
    /// [`Parser::leave_function`] restores.
    #[inline(always)]
    fn enter_function(&mut self, generator: bool) -> (u8, usize) {
        let outer = (self.function_flags, self.last_yield_end);
        self.function_flags = if generator { GENERATOR } else { 0 }
            | if std::mem::take(&mut self.async_next) {
                ASYNC
            } else {
                0
            };
        outer
    }

    /// Leaves the function [`Parser::enter_function`] entered.
    #[inline(always)]
    fn leave_function(&mut self, outer: (u8, usize)) {
        (self.function_flags, self.last_yield_end) = outer;
    }

    /// `pattern = value` where the object or array literal `target` (which
    /// is taken) is the pattern, at the `=` (ES2015 12.14.1). Out of line,
    /// and taking `target` by reference, keeping
    /// [`Parser::parse_assignment`]'s frame small.
    #[inline(never)]
    fn parse_destructuring_assignment(
        &mut self,
        target: &mut Expression,
    ) -> Result<Expression, Error> {
        self.advance(); // `=`
        let pattern = assignment_pattern(std::mem::replace(target, Expression::This))?;
        let value = self.parse_assignment()?;
        Ok(Expression::DestructuringAssignment(Box::new(
            DestructuringAssignment {
                pattern,
                value,
                in_parens: false,
            },
        )))
    }

    /// Parse conditional (ternary) expression: test ? consequent : alternate
    fn parse_conditional(&mut self) -> Result<Expression, Error> {
        let test = self.parse_binary(1)?;

        if self.check(&TokenKind::Question) && !self.after_arrow() {
            self.advance(); // consume '?'
            let consequent = self.with_in_allowed(true, Self::parse_consequent)?;
            self.expect(&TokenKind::Colon)?;
            let alternate = self.parse_assignment()?;

            return Ok(Expression::Conditional(ConditionalExpression {
                test: Box::new(test),
                consequent: Box::new(consequent),
                alternate: Box::new(alternate),
            }));
        }

        self.unless_arrow_operand(test)
    }

    /// The consequent of a conditional, `c ? here : d`.
    fn parse_consequent(&mut self) -> Result<Expression, Error> {
        self.in_conditional_consequent = true;
        self.parse_assignment()
    }

    /// Parses a binary expression whose operators bind at least as tightly
    /// as `min_precedence` (precedence climbing). One frame handles a whole
    /// run of operators, and a run of equal precedence is a left-leaning
    /// chain built in a loop, so nesting costs little stack.
    fn parse_binary(&mut self, min_precedence: u8) -> Result<Expression, Error> {
        let saved = self.chain_start();
        let mut left = self.parse_unary()?;
        while let Some((operator, precedence)) = binary_operator(&self.current.kind) {
            if precedence < min_precedence
                || (operator == BinaryOperator::In && !self.in_allowed)
                || self.after_arrow()
            {
                break;
            }
            self.advance();
            let right = self.parse_binary(precedence + 1)?;
            self.chain_link()?;
            left = Expression::Binary(BinaryExpression {
                operator,
                left: Box::new(left),
                right: Box::new(right),
            });
        }
        self.chain_end(saved);
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expression, Error> {
        self.guard_stack()?;
        if self.current.kind.is_prefix_operator() {
            return self.parse_prefix_operation();
        }
        if self.at_await() {
            return self.parse_await();
        }
        self.parse_call()
    }

    /// Prefix operations: `++x`, `--x`, `!x`, `-x`, `+x`, `typeof x`,
    /// `void x`, `delete x` or `~x`, any number of them in a row. They are
    /// read in a loop and applied to their operand in reverse, so a long
    /// run of them costs no stack, and their height is capped like a
    /// chain's. Kept out of line, so the frame of [`Parser::parse_unary`],
    /// which every nested expression passes through, stays small.
    #[inline(never)]
    fn parse_prefix_operation(&mut self) -> Result<Expression, Error> {
        let saved = self.chain_start();
        let mut operators = Vec::new();
        while self.current.kind.is_prefix_operator() {
            self.interrupt.poll()?;
            self.chain_link()?;
            let operator = match &self.current.kind {
                TokenKind::PlusPlus => Prefix::Update(UpdateOperator::Increment),
                TokenKind::MinusMinus => Prefix::Update(UpdateOperator::Decrement),
                TokenKind::Bang => Prefix::Unary(UnaryOperator::LogicalNot),
                TokenKind::Minus => Prefix::Unary(UnaryOperator::Minus),
                TokenKind::Plus => Prefix::Unary(UnaryOperator::Plus),
                TokenKind::Typeof => Prefix::Unary(UnaryOperator::Typeof),
                TokenKind::Void => Prefix::Unary(UnaryOperator::Void),
                TokenKind::Delete => Prefix::Unary(UnaryOperator::Delete),
                _ => Prefix::Unary(UnaryOperator::BitwiseNot),
            };
            operators.push(operator);
            self.advance();
        }
        let operand = if self.at_await() {
            self.parse_await()
        } else {
            self.parse_call()
        };
        self.chain_end(saved);
        let mut expression = operand?;
        for operator in operators.into_iter().rev() {
            let argument = Box::new(expression);
            expression = match operator {
                Prefix::Update(operator) => Expression::Update(UpdateExpression {
                    operator,
                    argument,
                    prefix: true,
                }),
                Prefix::Unary(operator) => {
                    Expression::Unary(UnaryExpression { operator, argument })
                }
            };
        }
        Ok(expression)
    }

    fn parse_call(&mut self) -> Result<Expression, Error> {
        let saved = self.chain_start();
        let mut expr = self.parse_primary()?;

        loop {
            if self.after_arrow() {
                break;
            }
            if self.is_typescript_mode() {
                match self.parse_typescript_postfix()? {
                    TypescriptPostfix::Skipped => continue,
                    TypescriptPostfix::Ends => break,
                    TypescriptPostfix::None => {}
                }
            }
            if self.check(&TokenKind::LeftParen) {
                self.advance();
                let arguments = self.parse_arguments()?;
                self.expect(&TokenKind::RightParen)?;
                self.chain_link()?;
                expr = Expression::Call(CallExpression {
                    callee: Box::new(expr),
                    arguments,
                });
            } else if self.check(&TokenKind::Dot) {
                self.advance();
                let property = self.expect_identifier_name()?;
                self.chain_link()?;
                expr = Expression::Member(MemberExpression {
                    object: Box::new(expr),
                    property: MemberProperty::Identifier(property),
                    computed: false,
                });
            } else if self.check(&TokenKind::LeftBracket) {
                self.advance();
                let property = self.with_in_allowed(true, Self::parse_expression)?;
                self.expect(&TokenKind::RightBracket)?;
                self.chain_link()?;
                expr = Expression::Member(MemberExpression {
                    object: Box::new(expr),
                    property: MemberProperty::Expression(Box::new(property)),
                    computed: true,
                });
            } else if matches!(self.current.kind, TokenKind::Template(_)) {
                // A tagged template, also after a line break.
                self.parse_tagged_template(&mut expr)?;
                self.chain_link()?;
            } else if self.check(&TokenKind::PlusPlus) && !self.newline_before() {
                // Postfix increment: x++ (not across a line terminator)
                self.advance();
                self.chain_link()?;
                expr = Expression::Update(UpdateExpression {
                    operator: UpdateOperator::Increment,
                    argument: Box::new(expr),
                    prefix: false,
                });
                // An UpdateExpression ends the chain: nothing, not even a
                // template, continues it.
                break;
            } else if self.check(&TokenKind::MinusMinus) && !self.newline_before() {
                // Postfix decrement: x-- (not across a line terminator)
                self.advance();
                self.chain_link()?;
                expr = Expression::Update(UpdateExpression {
                    operator: UpdateOperator::Decrement,
                    argument: Box::new(expr),
                    prefix: false,
                });
                break;
            } else {
                break;
            }
        }

        self.chain_end(saved);
        Ok(expr)
    }

    /// TypeScript: skips what may follow an expression in the chain of
    /// [`Parser::parse_call`] and is erased, leaving the expression as it
    /// is: the type arguments of a call, `f<T>(x)`, before the `(` of its
    /// arguments; a non-null assertion, `x!`; or type assertions, `x as T`,
    /// after which the chain ends. Kept out of line, so that plain
    /// JavaScript's frames stay as small as they were.
    #[inline(never)]
    fn parse_typescript_postfix(&mut self) -> Result<TypescriptPostfix, Error> {
        match self.current.kind {
            TokenKind::LessThan => {
                // `f<T>(x)`: the call follows.
                self.skip_call_type_arguments()?;
                Ok(TypescriptPostfix::None)
            }
            TokenKind::Bang if !self.newline_before() => {
                self.advance();
                self.type_assertions += 1;
                Ok(TypescriptPostfix::Skipped)
            }
            TokenKind::As | TokenKind::Satisfies if !self.newline_before() => {
                self.type_assertions += 1;
                // `x as Type`, `x satisfies Type`, `x as const`: only another
                // assertion may follow, and a `(` or `[` after it calls or
                // indexes nothing.
                self.skip_type_assertions()?;
                Ok(TypescriptPostfix::Ends)
            }
            _ => Ok(TypescriptPostfix::None),
        }
    }

    /// TypeScript: skips `as T`, `as const` and `satisfies T`, one after
    /// another, on the line of the expression they follow.
    #[inline(never)]
    fn skip_type_assertions(&mut self) -> Result<(), Error> {
        while (self.check(&TokenKind::As) || self.check(&TokenKind::Satisfies))
            && !self.newline_before()
        {
            let is_as = self.check(&TokenKind::As);
            self.advance();
            if is_as && self.check(&TokenKind::Const) {
                self.advance();
            } else {
                self.skip_type()?;
            }
        }
        Ok(())
    }

    fn parse_arguments(&mut self) -> Result<Vec<Expression>, Error> {
        self.with_in_allowed(true, Self::parse_argument_list)
    }

    fn parse_argument_list(&mut self) -> Result<Vec<Expression>, Error> {
        let mut args = Vec::new();

        if !self.check(&TokenKind::RightParen) {
            loop {
                args.push(self.parse_element()?);
                if !self.check(&TokenKind::Comma) {
                    break;
                }
                self.advance();
                // A trailing comma, `f(a, b,)` (ES2017 12.3).
                if self.check(&TokenKind::RightParen) {
                    break;
                }
            }
        }

        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<Expression, Error> {
        self.guard_stack()?;
        if self.is_typescript_mode()
            && (self.check(&TokenKind::LessThan) || self.current.kind.is_typescript_keyword())
        {
            return self.parse_primary_ts();
        }
        self.parse_javascript_primary()
    }

    /// TypeScript: a primary expression that starts with `<`, `<T>x` or a
    /// generic arrow function, or with a keyword of TypeScript's, which is
    /// a name here. Kept out of line, so that plain JavaScript's frames
    /// stay as small as they were.
    #[inline(never)]
    fn parse_primary_ts(&mut self) -> Result<Expression, Error> {
        if self.check(&TokenKind::LessThan) {
            return self.parse_angle_bracket_prefix();
        }
        self.convert_ts_keyword();
        self.parse_javascript_primary()
    }

    #[inline(always)]
    fn parse_javascript_primary(&mut self) -> Result<Expression, Error> {
        match &self.current.kind {
            TokenKind::Number(n) => {
                let value = *n;
                self.advance_number()?;
                Ok(Expression::Literal(Literal::Number(value)))
            }
            TokenKind::String(s) => {
                let value = s.clone();
                self.advance_string()?;
                Ok(Expression::Literal(Literal::String(value)))
            }
            TokenKind::StringUnits(units) => {
                let value = units.clone();
                self.advance_string()?;
                Ok(Expression::Literal(Literal::StringUnits(value)))
            }
            TokenKind::True => {
                self.advance();
                Ok(Expression::Literal(Literal::Boolean(true)))
            }
            TokenKind::False => {
                self.advance();
                Ok(Expression::Literal(Literal::Boolean(false)))
            }
            TokenKind::Null => {
                self.advance();
                Ok(Expression::Literal(Literal::Null))
            }
            TokenKind::Identifier(_) if self.at_async_head() => self.parse_async_primary(),
            TokenKind::Identifier(name) => {
                if self.at_reserved_in_function() {
                    return Err(self.reserved_name_error());
                }
                let id = Identifier { name: name.clone() };
                let start = self.current.span.start;
                self.advance();
                // Check for arrow function: identifier => ...
                if self.check(&TokenKind::Arrow) {
                    return self.parse_arrow_function_body(start, vec![id], Vec::new(), false);
                }
                Ok(Expression::Identifier(id))
            }
            TokenKind::This => {
                self.advance();
                Ok(Expression::This)
            }
            // `in` is allowed again inside brackets and functions.
            TokenKind::Function => self.with_in_allowed(true, Self::parse_function_expression),
            TokenKind::Class => self.with_in_allowed(true, Self::parse_class_expression),
            TokenKind::Super => self.parse_super(),
            TokenKind::LeftParen => self.parse_parenthesized(),
            TokenKind::LeftBracket => self.with_in_allowed(true, Self::parse_array_literal),
            TokenKind::LeftBrace => self.with_in_allowed(true, Self::parse_object_literal),
            TokenKind::New => self.parse_new_expression(),
            TokenKind::Template(_) => self.parse_untagged_template(),
            TokenKind::RegExp { pattern, flags } => {
                let p = pattern.clone();
                let f = flags.clone();
                self.advance();
                Ok(Expression::Literal(Literal::RegExp {
                    pattern: p,
                    flags: f,
                }))
            }
            TokenKind::Slash | TokenKind::SlashEqual => {
                // This could be a regex literal - rescan as regex, `/=/`
                // included
                let start = self.current.span.start;
                let regex_token = self.scanner.rescan_as_regex(start);
                let span = regex_token.span;
                match regex_token.kind {
                    TokenKind::RegExp { pattern, flags } => {
                        // Update current token to be after the regex
                        self.previous = Token::new(TokenKind::Slash, span);
                        self.current = next_token(&mut self.scanner);
                        Ok(Expression::Literal(Literal::RegExp { pattern, flags }))
                    }
                    _ => Err(Error::SyntaxError("Invalid regex literal".to_string())),
                }
            }
            _ => Err(Error::SyntaxError(format!(
                "Unexpected token: {:?}",
                self.current.kind
            ))),
        }
    }

    fn parse_function_expression(&mut self) -> Result<Expression, Error> {
        let start = self.current.span.start;
        self.advance(); // consume 'function'
        let generator = self.eat_star();

        // TypeScript: skip type parameters
        self.skip_type_parameters()?;

        // Optional function name; a generator expression's may not be
        // `yield` (ES2015 14.4.1), nor an async one's `await` (ES2017
        // 14.6.1).
        let id = if let TokenKind::Identifier(name) = &self.current.kind {
            if self.reserved_function_name(name, generator) {
                return Err(function_name_error(generator));
            }
            let id = Identifier { name: name.clone() };
            self.advance();
            Some(id)
        } else {
            None
        };

        // A reading given up inside the function restores the outer
        // state from its snapshot; any other error ends the parse.
        let outer = self.enter_function(generator);

        // TypeScript: skip type parameters after name
        self.skip_type_parameters()?;

        self.expect(&TokenKind::LeftParen)?;
        let (params, defaults) = self.parse_parameters()?.into_parts()?;
        self.expect(&TokenKind::RightParen)?;

        // TypeScript: skip return type annotation
        self.skip_return_type()?;

        self.expect(&TokenKind::LeftBrace)?;
        if self.is_typescript_mode() {
            let mut scope = params.clone();
            scope.extend(id.clone());
            self.note_parameters(&scope);
        }
        let body = with_parameter_defaults(
            self.parse_function_body()?,
            defaults,
            self.is_typescript_mode(),
        )?;
        self.expect(&TokenKind::RightBrace)?;
        self.leave_function(outer);

        Ok(Expression::Function(FunctionExpression {
            id,
            params,
            body,
            is_async: false,
            is_generator: generator,
            span: self.span_from(start),
        }))
    }

    /// Parses `( Expression )`, or the parameter list of an arrow function:
    /// the parenthesised expression is parsed first and, when `=>` follows,
    /// reinterpreted as parameters (an identifier or a comma-separated list
    /// of identifiers).
    #[inline(never)]
    fn parse_parenthesized_or_arrow_parameters(&mut self) -> Result<Parenthesized, Error> {
        self.advance(); // consume '('

        // Empty parentheses, or only a rest parameter: an arrow function.
        // Rest parameters are read out of line, keeping this frame, which
        // every level of nesting repeats, as small as it was.
        let (params, defaults) =
            if self.check(&TokenKind::RightParen) || self.check(&TokenKind::Ellipsis) {
                self.parse_empty_arrow_parameters()?
            } else {
                let (mut expr, parenthesized) = self.parse_parenthesized_elements()?;
                if !self.check(&TokenKind::Ellipsis) {
                    self.expect(&TokenKind::RightParen)?;
                    if !self.check(&TokenKind::Arrow) {
                        if self.after_trailing_comma() {
                            return Err(trailing_comma_error());
                        }
                        mark_parenthesized(&mut expr);
                        return Ok(Parenthesized::Expression(expr));
                    }
                }
                self.parse_arrow_parameters_from(&mut expr, parenthesized)?
            };
        Ok(Parenthesized::ArrowParameters(params, defaults))
    }

    /// The parameters of an arrow function whose parentheses held `expr`,
    /// and then either `)` (already read) or a rest parameter, `...name)`
    /// (ES2015 14.2.9). `expr` is taken.
    #[inline(never)]
    fn parse_arrow_parameters_from(
        &mut self,
        expr: &mut Expression,
        parenthesized: bool,
    ) -> Result<FunctionParts, Error> {
        // The elements stop at `, ...`; a `...` right after one, as in
        // `(a ...r)`, lacks its comma.
        if self.check(&TokenKind::Ellipsis) && !matches!(self.previous.kind, TokenKind::Comma) {
            return Err(Error::SyntaxError("Expected ',' before '...'".into()));
        }
        let expr = std::mem::replace(expr, Expression::This);
        let (params, defaults) = parenthesized_arrow_parameters(expr, parenthesized)?;
        if self.check(&TokenKind::Ellipsis) {
            // `(a, ...rest) =>`
            return self.parse_arrow_rest(params, defaults);
        }
        Ok((params, defaults))
    }

    /// Reads `...name)` ending an arrow function's parameter list, after
    /// the parameters `params` with the default values `defaults`; `=>`
    /// must follow.
    #[inline(never)]
    fn parse_arrow_rest(
        &mut self,
        mut params: Vec<Identifier>,
        mut defaults: Vec<Statement>,
    ) -> Result<FunctionParts, Error> {
        self.advance(); // `...`
        let target = self.parse_binding_target()?;
        if self.check(&TokenKind::Equal) {
            return Err(Error::SyntaxError(
                "Rest parameter may not have a default initializer".into(),
            ));
        }
        if !self.check(&TokenKind::RightParen) {
            return Err(Error::SyntaxError(
                "Rest parameter must be last formal parameter".into(),
            ));
        }
        self.advance();
        if !self.check(&TokenKind::Arrow) {
            return Err(Error::SyntaxError("Expected '=>'".into()));
        }
        let mut pattern = Vec::new();
        let rest = match target {
            Pattern::Identifier(id) => id,
            target => parameter_pattern(params.len(), target, &mut pattern),
        };
        params.push(rest.clone());
        defaults.push(Statement::ParameterRest(rest));
        defaults.append(&mut pattern);
        Ok((params, defaults))
    }

    /// TypeScript: the expression body of an arrow function, in a scope of
    /// its own (see [`Parser::enter_enum_scope`]).
    #[inline(never)]
    fn parse_arrow_expression_body_ts(&mut self) -> Result<Expression, Error> {
        // A body of its own, in which nothing is hoisted.
        let start = self.current.span.start;
        self.enter_enum_scope(None, Some(start), (start, ScopeKind::Body));
        let body = self.parse_assignment();
        self.enum_scopes.pop();
        body
    }

    /// Reads the `)` of `() => body`, or the `...name)` of `(...name) =>
    /// body`; `=>` must follow.
    #[inline(never)]
    fn parse_empty_arrow_parameters(&mut self) -> Result<FunctionParts, Error> {
        if self.check(&TokenKind::Ellipsis) {
            return self.parse_arrow_rest(Vec::new(), Vec::new());
        }
        self.advance();
        if !self.check(&TokenKind::Arrow) {
            return Err(Error::SyntaxError("Expected '=>'".into()));
        }
        Ok((Vec::new(), Vec::new()))
    }

    /// Parses what starts with `(`, where `in` is allowed again and the
    /// consequent of an enclosing conditional ends.
    #[inline(never)]
    fn parse_parenthesized(&mut self) -> Result<Expression, Error> {
        if self.is_typescript_mode() {
            return self.parse_parenthesized_ts();
        }
        let start = self.current.span.start;
        let in_allowed = std::mem::replace(&mut self.in_allowed, true);
        let in_consequent = std::mem::replace(&mut self.in_conditional_consequent, false);
        let head = self.parse_parenthesized_or_arrow_parameters();
        self.in_allowed = in_allowed;
        self.in_conditional_consequent = in_consequent;
        // An arrow's body is outside the parentheses: `in` is allowed in it
        // only where it is allowed around the arrow. The parameters are
        // read apart, so that their frame is gone while the body, which
        // may nest further, is parsed.
        match head? {
            Parenthesized::Expression(expression) => Ok(expression),
            Parenthesized::ArrowParameters(params, defaults) => {
                self.parse_arrow_function_body(start, params, defaults, false)
            }
        }
    }

    /// The expression inside parentheses, and whether one of its
    /// comma-separated elements starts with a `(` of its own, which rules
    /// it out as an arrow function's parameter list.
    #[inline(always)]
    fn parse_parenthesized_elements(&mut self) -> Result<(Expression, bool), Error> {
        let mut parenthesized = self.check(&TokenKind::LeftParen);
        let first = self.parse_assignment()?;
        if !self.check(&TokenKind::Comma) {
            return Ok((first, parenthesized));
        }
        let mut expressions = vec![first];
        while self.check(&TokenKind::Comma) {
            self.advance();
            // `(a, ...rest)`: the caller reads the rest parameter.
            if self.check(&TokenKind::Ellipsis) {
                break;
            }
            // `(a, b,)`, only an arrow function's parameters (ES2017 14.2).
            if self.check(&TokenKind::RightParen) {
                self.trailing_comma_at = self.current.span.start;
                break;
            }
            parenthesized |= self.check(&TokenKind::LeftParen);
            expressions.push(self.parse_assignment()?);
        }
        let expr = if expressions.len() == 1 {
            expressions.pop().expect("one expression")
        } else {
            Expression::Sequence(SequenceExpression { expressions })
        };
        Ok((expr, parenthesized))
    }

    /// TypeScript: [`Parser::parse_parenthesized_or_arrow`], after trying
    /// to read an arrow function whose parameters or return type are
    /// annotated, which is not an expression. Kept apart so that plain
    /// JavaScript's frames stay small.
    #[inline(never)]
    fn parse_parenthesized_ts(&mut self) -> Result<Expression, Error> {
        let start = self.current.span.start;
        let in_consequent = self.in_conditional_consequent;
        if let Some(arrow) = self.try_typed_arrow_once(start, in_consequent)? {
            return Ok(arrow);
        }
        let head = self.with_in_allowed(true, Self::parse_parenthesized_or_arrow_parameters)?;
        match head {
            Parenthesized::Expression(expression) => Ok(expression),
            Parenthesized::ArrowParameters(params, defaults) => {
                self.parse_arrow_body_outside_conditional(start, params, defaults)
            }
        }
    }

    /// TypeScript: parses `=> body` of an arrow function that starts at
    /// byte `start`, which is not in the consequent of a conditional even
    /// where the arrow is.
    fn parse_arrow_body_outside_conditional(
        &mut self,
        start: usize,
        params: Vec<Identifier>,
        defaults: Vec<Statement>,
    ) -> Result<Expression, Error> {
        let in_consequent = std::mem::replace(&mut self.in_conditional_consequent, false);
        let arrow = self.parse_arrow_function_body(start, params, defaults, false);
        self.in_conditional_consequent = in_consequent;
        arrow
    }

    /// TypeScript: tries to read a typed arrow function, `(a: T): U => a`
    /// or `<T>(a: T) => a`, at the current `(` or `<`, which starts at byte
    /// `start` and, if `in_consequent`, in the consequent of a conditional.
    /// On failure the parser is put back where it was and `None` is
    /// returned, and the same place is not tried again.
    ///
    /// Once the `=>` is found the parser is committed to the arrow function,
    /// so an error in its body is reported as it is. In the consequent of a
    /// conditional, an arrow function with a return type must be followed
    /// by the `:` of the conditional, as `tsc` requires: `c ? (a) : b => d`
    /// is `c ? a : (b => d)`.
    #[inline(never)]
    fn try_typed_arrow_once(
        &mut self,
        start: usize,
        in_consequent: bool,
    ) -> Result<Option<Expression>, Error> {
        let key = (start, self.in_allowed, in_consequent);
        if !self.is_typescript_mode() || self.failed_typed_arrows.contains(&key) {
            return Ok(None);
        }
        let snapshot = self.snapshot();
        let attempt = self
            .with_in_allowed(true, |parser| {
                parser.skip_type_parameters()?;
                if !parser.check(&TokenKind::LeftParen) {
                    return Ok(None);
                }
                parser.try_typed_arrow_head()
            })
            .map(|head| {
                // Past the `=>` it is an arrow function: errors are real.
                // Its body is outside the brackets, with the `in` rule
                // around it.
                head.map(|head| {
                    let body = self.parse_arrow_body_outside_conditional(
                        start,
                        head.params,
                        head.defaults,
                    );
                    (body, head.has_return_type)
                })
            });
        match attempt {
            Ok(Some((arrow, has_return_type))) => {
                let arrow = arrow?;
                if !(in_consequent && has_return_type) || self.check(&TokenKind::Colon) {
                    return Ok(Some(arrow));
                }
            }
            // Another reading would fail the same way, so these stand.
            Err(error) if is_decisive(&error) => return Err(error),
            Ok(None) | Err(_) => {}
        }
        self.restore(snapshot);
        self.failed_typed_arrows.insert(key);
        Ok(None)
    }

    /// Reads `(params): Type =>` with TypeScript annotations, from the `(`.
    /// Returns the parameters, and whether a return type was written, when
    /// `=>` follows them; otherwise `None`, with the parser moved, and the
    /// caller restores its snapshot.
    fn try_typed_arrow_head(&mut self) -> Result<Option<TypedArrowHead>, Error> {
        self.expect(&TokenKind::LeftParen)?;
        let (params, defaults) = self.parse_parameters()?.into_parts()?;
        self.expect(&TokenKind::RightParen)?;
        let has_return_type = self.check(&TokenKind::Colon);
        self.skip_return_type()?;
        if !self.check(&TokenKind::Arrow) {
            return Ok(None);
        }
        Ok(Some(TypedArrowHead {
            params,
            defaults,
            has_return_type,
        }))
    }

    /// TypeScript: at a `<` after an expression, skips the type arguments of
    /// a call, as in `f<T>(x)` or `new C<T>()`, and returns true when they
    /// are followed by the `(` of the arguments. Otherwise the `<` is the
    /// less-than operator, and the parser is left where it was. An
    /// interrupt is not swallowed.
    #[inline(never)]
    fn skip_call_type_arguments(&mut self) -> Result<bool, Error> {
        if !self.is_typescript_mode() {
            return Ok(false);
        }
        let snapshot = self.snapshot();
        match self.skip_type_arguments() {
            Ok(()) if self.check(&TokenKind::LeftParen) => return Ok(true),
            Err(error) if is_decisive(&error) => return Err(error),
            _ => {}
        }
        self.restore(snapshot);
        Ok(false)
    }

    /// TypeScript: [`Parser::skip_call_type_arguments`] after `new C`, where
    /// the arguments may be left out: `new C<T>;`. The type arguments are
    /// then followed by what cannot continue an expression: a line break,
    /// or a token that ends one.
    #[inline(never)]
    fn skip_new_type_arguments(&mut self) -> Result<bool, Error> {
        if !self.is_typescript_mode() {
            return Ok(false);
        }
        let snapshot = self.snapshot();
        match self.skip_type_arguments() {
            Ok(()) => {
                let ends = self.newline_before()
                    || self.is_at_end()
                    || matches!(
                        self.current.kind,
                        TokenKind::LeftParen
                            | TokenKind::Semicolon
                            | TokenKind::RightParen
                            | TokenKind::RightBracket
                            | TokenKind::RightBrace
                            | TokenKind::Comma
                            | TokenKind::Colon
                    );
                if ends {
                    return Ok(true);
                }
            }
            Err(error) if is_decisive(&error) => return Err(error),
            Err(_) => {}
        }
        self.restore(snapshot);
        Ok(false)
    }

    /// TypeScript: parses an expression that starts with `<`, either a
    /// generic arrow function (`<T,>(x: T) => x`) or a type assertion
    /// (`<number>x`); both erase to the expression after the `>`.
    #[inline(never)]
    fn parse_angle_bracket_prefix(&mut self) -> Result<Expression, Error> {
        let start = self.current.span.start;
        let in_consequent = self.in_conditional_consequent;
        if let Some(arrow) = self.try_typed_arrow_once(start, in_consequent)? {
            return Ok(arrow);
        }
        self.advance(); // consume '<'
        self.type_assertions += 1;
        if self.check(&TokenKind::Const) {
            // `<const>x`
            self.advance();
        } else {
            self.skip_type()?;
        }
        self.expect_type_close()?;
        self.parse_unary()
    }

    /// The parser state that [`Parser::restore`] goes back to, to try one
    /// reading of ambiguous TypeScript syntax and fall back to another.
    fn snapshot(&self) -> ParserSnapshot<'a> {
        ParserSnapshot {
            scanner: self.scanner.clone(),
            line_cursor: self.line_cursor,
            current: self.current.clone(),
            previous: self.previous.clone(),
            chain_height: self.chain_height,
            in_allowed: self.in_allowed,
            in_conditional_consequent: self.in_conditional_consequent,
            strict: self.strict,
            generator: (self.function_flags, self.last_yield_end),
        }
    }

    fn restore(&mut self, snapshot: ParserSnapshot<'a>) {
        self.scanner = snapshot.scanner;
        self.line_cursor = snapshot.line_cursor;
        self.current = snapshot.current;
        self.previous = snapshot.previous;
        self.chain_height = snapshot.chain_height;
        self.in_allowed = snapshot.in_allowed;
        self.in_conditional_consequent = snapshot.in_conditional_consequent;
        self.strict = snapshot.strict;
        self.leave_function(snapshot.generator);
        // An arrow read past the snapshot is read again, or not at all: its
        // end must not stop what is read before it is.
        if self.arrow_end > self.previous.span.end {
            self.arrow_end = usize::MAX;
        }
    }

    /// Parses `=> body` of an arrow function whose source starts at byte
    /// `start`.
    fn parse_arrow_function_body(
        &mut self,
        start: usize,
        params: Vec<Identifier>,
        defaults: Vec<Statement>,
        is_async: bool,
    ) -> Result<Expression, Error> {
        // ES2015 14.2.1, ES2017 14.2.1: no YieldExpression or
        // AwaitExpression in the parameters, which are all after `start`.
        if self.last_yield_end > start {
            return Err(yield_in_arrow_parameters());
        }
        // TypeScript: skip return type annotation before '=>'
        self.skip_return_type()?;
        reject_duplicate_names(&params, &defaults)?;
        // ArrowParameters [no LineTerminator here] => (ES2015 14.2).
        if self.newline_before() {
            return Err(Error::SyntaxError(
                "Line terminator not permitted before arrow".into(),
            ));
        }

        self.advance(); // consume '=>'
        self.note_parameters(&params);

        // An arrow is no generator, even in one (ES2015 14.2: its
        // ConciseBody has no [Yield] parameter), and async only if it says
        // so (ES2017 14.2, 14.7). Outside a generator or an async function
        // no YieldExpression or AwaitExpression is counted, nor are
        // parameters looked at, so only the flags are set aside.
        let in_generator = self.enter_arrow_body(start, is_async);
        let body = if self.check(&TokenKind::LeftBrace) {
            // Block body
            self.advance();
            // A function body starts afresh: `in` is allowed and it is not
            // in the consequent of an enclosing conditional.
            let in_allowed = std::mem::replace(&mut self.in_allowed, true);
            let in_consequent = std::mem::replace(&mut self.in_conditional_consequent, false);
            let stmts = self.parse_function_body();
            self.in_allowed = in_allowed;
            self.in_conditional_consequent = in_consequent;
            self.function_flags = in_generator;
            let stmts = stmts?;
            self.expect(&TokenKind::RightBrace)?;
            arrow_block_body(stmts, defaults, self.is_typescript_mode())?
        } else {
            // Expression body
            let expr = if self.is_typescript_mode() {
                self.parse_arrow_expression_body_ts()
            } else {
                self.parse_assignment()
            };
            self.function_flags = in_generator;
            arrow_expression_body(expr?, defaults)
        };

        self.arrow_end = self.previous.span.end;
        Ok(Expression::Arrow(ArrowFunctionExpression {
            params,
            body,
            is_async,
            span: self.span_from(start),
        }))
    }

    fn parse_new_expression(&mut self) -> Result<Expression, Error> {
        self.guard_stack()?;
        self.advance(); // consume 'new'

        // `new.target` (ES2015 12.3.8), with `target` unescaped.
        if self.check(&TokenKind::Dot) {
            self.advance();
            let span = self.current.span;
            if self.source.get(span.start..span.end) != Some("target") {
                return Err(Error::SyntaxError("Expected 'target' after 'new.'".into()));
            }
            self.advance();
            return Ok(Expression::NewTarget);
        }

        // Parse the callee - this should be a member expression without call
        // e.g., "new Foo()", "new a.b.c()", "new Foo.Bar()"
        let callee = Box::new(self.parse_new_callee()?);

        // Parse arguments (required for new expressions with parens)
        let arguments = if self.check(&TokenKind::LeftParen) {
            self.advance();
            let args = self.parse_arguments()?;
            self.expect(&TokenKind::RightParen)?;
            args
        } else {
            vec![]
        };

        Ok(Expression::New(NewExpression { callee, arguments }))
    }

    /// Parse the callee of a new expression (member expression without call parsing)
    fn parse_new_callee(&mut self) -> Result<Expression, Error> {
        // A nested `new`, as in `new new Foo()`, is the callee. `new.target`
        // is a primary that members may follow: `new new.target.G()`
        // constructs `new.target.G`.
        let new_target = if self.check(&TokenKind::New) {
            let inner = self.parse_new_expression()?;
            if !matches!(inner, Expression::NewTarget) {
                return Ok(inner);
            }
            Some(inner)
        } else {
            None
        };

        let saved = self.chain_start();
        let mut expr = match new_target {
            Some(new_target) => new_target,
            None => {
                self.new_callee_start = self.current.span.start;
                self.parse_primary()?
            }
        };

        // Allow member access but not function calls
        loop {
            if self.check(&TokenKind::LessThan) && self.skip_new_type_arguments()? {
                // TypeScript: `new C<T>()`, or `new C<T>` with no arguments.
                break;
            }
            if self.check(&TokenKind::Dot) {
                self.advance();
                let property = self.expect_identifier_name()?;
                self.chain_link()?;
                expr = Expression::Member(MemberExpression {
                    object: Box::new(expr),
                    property: MemberProperty::Identifier(property),
                    computed: false,
                });
            } else if self.check(&TokenKind::LeftBracket) {
                self.advance();
                let property = self.with_in_allowed(true, Self::parse_expression)?;
                self.expect(&TokenKind::RightBracket)?;
                self.chain_link()?;
                expr = Expression::Member(MemberExpression {
                    object: Box::new(expr),
                    property: MemberProperty::Expression(Box::new(property)),
                    computed: true,
                });
            } else if matches!(self.current.kind, TokenKind::Template(_)) {
                // `new tag`x`()` constructs what the tagged template returns.
                self.parse_tagged_template(&mut expr)?;
                self.chain_link()?;
            } else {
                break;
            }
        }

        self.chain_end(saved);
        Ok(expr)
    }

    /// A template literal, at its first part.
    #[inline(never)]
    fn parse_untagged_template(&mut self) -> Result<Expression, Error> {
        Ok(Expression::TemplateLiteral(
            self.parse_template_literal(false)?,
        ))
    }

    /// Replaces `expr` with the template it tags, at the template's first
    /// part. In place, so that the caller's frame holds no expression
    /// temporaries for it.
    #[inline(never)]
    fn parse_tagged_template(&mut self, expr: &mut Expression) -> Result<(), Error> {
        let quasi = self.parse_template_literal(true)?;
        let tag = std::mem::replace(expr, Expression::This);
        *expr = Expression::TaggedTemplate(TaggedTemplateExpression {
            tag: Box::new(tag),
            quasi,
        });
        Ok(())
    }

    /// A template literal from its first part, the current token, to its
    /// tail (ES2015 12.2.9). An escape that is not valid in a template is a
    /// `SyntaxError` unless the template is `tagged` (ES2018 12.2.9.1).
    ///
    /// Out of line, as are its two callers below: their temporaries would
    /// otherwise enlarge the frames of `parse_call` and `parse_primary`,
    /// which every level of nesting repeats.
    #[inline(never)]
    fn parse_template_literal(&mut self, tagged: bool) -> Result<TemplateLiteral, Error> {
        let mut quasis = Vec::new();
        let mut expressions = Vec::new();
        loop {
            let TokenKind::Template(part) = &mut self.current.kind else {
                return Err(Error::SyntaxError("Unterminated template literal".into()));
            };
            let part = std::mem::replace(
                part,
                Box::new(TemplatePart {
                    cooked: None,
                    raw: Vec::new(),
                    tail: true,
                }),
            );
            if !tagged && part.cooked.is_none() {
                return Err(Error::SyntaxError(
                    "Invalid escape sequence in template".into(),
                ));
            }
            quasis.push(TemplateElement {
                cooked: part.cooked,
                raw: part.raw,
            });
            self.advance();
            if part.tail {
                break;
            }
            self.interrupt.poll()?;
            let expression = self.with_in_allowed(true, Self::parse_expression)?;
            expressions.push(expression);
            if !self.check(&TokenKind::RightBrace) {
                return Err(Error::SyntaxError(format!(
                    "Expected '}}' after a template substitution, found {:?}",
                    self.current.kind
                )));
            }
            // The `}` ends the substitution: what follows is the next part.
            self.current = self
                .scanner
                .rescan_template_continuation(self.current.span.start);
        }
        Ok(TemplateLiteral {
            quasis,
            expressions,
        })
    }

    fn parse_array_literal(&mut self) -> Result<Expression, Error> {
        self.advance(); // consume '['
        let mut elements = Vec::new();
        let mut trailing_comma = false;

        while !self.check(&TokenKind::RightBracket) && !self.is_at_end() {
            if self.check(&TokenKind::Comma) {
                elements.push(None); // Hole in array
            } else {
                elements.push(Some(self.parse_element()?));
            }

            trailing_comma = false;
            if !self.check(&TokenKind::RightBracket) {
                self.expect(&TokenKind::Comma)?;
                trailing_comma = true;
            }
        }

        self.expect(&TokenKind::RightBracket)?;

        Ok(Expression::Array(ArrayExpression {
            elements,
            parenthesized: false,
            trailing_comma,
        }))
    }

    fn parse_object_literal(&mut self) -> Result<Expression, Error> {
        self.advance(); // consume '{'
        let mut properties = Vec::new();
        let mut has_proto = false;
        let mut duplicate_proto = false;

        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            let property = self.parse_property_definition()?;
            // `__proto__: v` sets the prototype, once (ES2015 B.3.1); the
            // compiler reports a second one unless the literal turns out
            // to be a destructuring pattern.
            if property.kind == PropertyKind::Init
                && !property.shorthand
                && !property.method
                && is_proto_key(&property.key)
            {
                duplicate_proto |= has_proto;
                has_proto = true;
            }
            properties.push(property);

            if !self.check(&TokenKind::RightBrace) {
                self.expect(&TokenKind::Comma)?;
            }
        }

        self.expect(&TokenKind::RightBrace)?;

        Ok(Expression::Object(ObjectExpression {
            properties,
            parenthesized: false,
            duplicate_proto,
        }))
    }

    /// A PropertyDefinition of an object literal (ES2015 12.2.6): `name:
    /// value`, a shorthand name, a method, or a getter or setter.
    fn parse_property_definition(&mut self) -> Result<Property, Error> {
        let start = self.current.span.start;
        if self.check(&TokenKind::Star) || self.at_async_method() {
            return self.parse_generator_method(start);
        }
        if self.is_typescript_mode() {
            self.ts_keyword_as_identifier();
        }
        // Only an identifier may stand for itself, and only the unescaped
        // words `get` and `set` start accessors.
        let identifier = matches!(self.current.kind, TokenKind::Identifier(_));
        let span = self.current.span;
        let accessor = match self.source.get(span.start..span.end).unwrap_or("") {
            "get" => Some(PropertyKind::Get),
            "set" => Some(PropertyKind::Set),
            _ => None,
        };
        let key = self.parse_property_name()?;

        let ends_name = matches!(
            self.current.kind,
            TokenKind::Colon
                | TokenKind::LeftParen
                | TokenKind::Comma
                | TokenKind::RightBrace
                | TokenKind::Equal
        ) || (self.is_typescript_mode() && self.check(&TokenKind::LessThan));
        if let Some(kind) = accessor
            && !ends_name
        {
            let key = self.parse_property_name()?;
            let value = self.parse_accessor_function(kind, start)?;
            return Ok(Property {
                key,
                value,
                shorthand: false,
                method: false,
                kind,
            });
        }

        if self.check(&TokenKind::LeftParen)
            || (self.is_typescript_mode() && self.check(&TokenKind::LessThan))
        {
            let value = self.parse_method_function(start, false)?;
            return Ok(Property {
                key,
                value,
                shorthand: false,
                method: true,
                kind: PropertyKind::Init,
            });
        }

        if self.check(&TokenKind::Colon) {
            self.advance();
            let value = self.parse_assignment()?;
            return Ok(Property {
                key,
                value,
                shorthand: false,
                method: false,
                kind: PropertyKind::Init,
            });
        }

        match key {
            PropertyKey::Identifier(id) if identifier => {
                if self.reserved_in_function(&id) {
                    return Err(self.reserved_name_error());
                }
                if self.check(&TokenKind::Equal) {
                    return self.parse_cover_initialized_name(id);
                }
                Ok(Property {
                    key: PropertyKey::Identifier(id.clone()),
                    value: Expression::Identifier(id),
                    shorthand: true,
                    method: false,
                    kind: PropertyKind::Init,
                })
            }
            _ => Err(Error::SyntaxError(format!(
                "Expected Colon, found {:?}",
                self.current.kind
            ))),
        }
    }

    /// CoverInitializedName, `{a = 1}`, at the `=` after the name `id`:
    /// only a destructuring pattern may have one, which the compiler checks
    /// once the literal is known not to be one. Out of line, keeping
    /// [`Parser::parse_property_definition`]'s frame small.
    #[inline(never)]
    fn parse_cover_initialized_name(&mut self, id: Identifier) -> Result<Property, Error> {
        self.advance(); // `=`
        let value = self.with_in_allowed(true, Self::parse_assignment)?;
        Ok(Property {
            key: PropertyKey::Identifier(id.clone()),
            value: Expression::Assignment(AssignmentExpression {
                operator: AssignmentOperator::Assign,
                left: Box::new(Expression::Identifier(id)),
                right: Box::new(value),
                parenthesized: false,
                in_parens: false,
            }),
            shorthand: true,
            method: false,
            kind: PropertyKind::Init,
        })
    }

    /// A PropertyName (ES2015 12.2.6): an IdentifierName (reserved words
    /// included), a string literal, a numeric literal or a computed name
    /// `[expression]`.
    fn parse_property_name(&mut self) -> Result<PropertyKey, Error> {
        Ok(match &self.current.kind {
            TokenKind::String(s) => {
                let key = PropertyKey::Literal(Literal::String(s.clone()));
                self.advance_string()?;
                key
            }
            TokenKind::StringUnits(units) => {
                let key = PropertyKey::Literal(Literal::StringUnits(units.clone()));
                self.advance_string()?;
                key
            }
            TokenKind::Number(n) => {
                let key = PropertyKey::Literal(Literal::Number(*n));
                self.advance_number()?;
                key
            }
            TokenKind::LeftBracket => {
                self.advance();
                let key = self.with_in_allowed(true, Self::parse_assignment)?;
                self.expect(&TokenKind::RightBracket)?;
                PropertyKey::Computed(Box::new(key))
            }
            _ => PropertyKey::Identifier(self.expect_identifier_name()?),
        })
    }

    /// The parameters and body of a method, `name(params) { body }`, after
    /// its name; `start` is the offset of the name. Its parameters are
    /// UniqueFormalParameters (ES2015 14.3.1): no name twice, even in
    /// sloppy code.
    #[inline(never)]
    fn parse_method_function(
        &mut self,
        start: usize,
        generator: bool,
    ) -> Result<Expression, Error> {
        self.in_function(generator, |this| {
            // TypeScript: skip type parameters
            this.skip_type_parameters()?;
            this.expect(&TokenKind::LeftParen)?;
            let (params, defaults) = this.parse_parameters()?.into_parts()?;
            this.expect(&TokenKind::RightParen)?;
            reject_duplicate_names(&params, &defaults)?;
            this.parse_method_body(params, defaults, start, generator)
        })
    }

    /// `class C ... { ... }` as a statement, read as `let C = class C ...
    /// { ... };`, which binds the same way (ES2015 14.5.15).
    #[inline(never)]
    fn parse_class_declaration(&mut self) -> Result<Statement, Error> {
        let class = self.with_in_allowed(true, |this| this.parse_class(true))?;
        let id = class.id.clone().expect("a class declaration has a name");
        Ok(Statement::VariableDeclaration(VariableDeclaration {
            kind: VariableKind::Let,
            declarations: vec![VariableDeclarator {
                id: Pattern::Identifier(id),
                init: Some(Expression::Class(Box::new(class))),
            }],
            line: 0,
        }))
    }

    /// A class expression (ES2015 14.5).
    #[inline(never)]
    fn parse_class_expression(&mut self) -> Result<Expression, Error> {
        Ok(Expression::Class(Box::new(self.parse_class(false)?)))
    }

    /// A class, at `class`; a declaration's must have a name. All of it is
    /// strict code (ES2015 10.2.1).
    fn parse_class(&mut self, declaration: bool) -> Result<Class, Error> {
        let strict = std::mem::replace(&mut self.strict, true);
        let class = self.parse_class_strict(declaration);
        self.strict = strict;
        class
    }

    fn parse_class_strict(&mut self, declaration: bool) -> Result<Class, Error> {
        let start = self.current.span.start;
        self.advance(); // `class`
        let named = matches!(self.current.kind, TokenKind::Identifier(_))
            && !(self.is_typescript_mode() && self.check_contextual("implements"));
        let id = if named {
            Some(self.expect_identifier()?)
        } else if declaration {
            return Err(Error::SyntaxError(
                "A class declaration needs a name".into(),
            ));
        } else {
            None
        };
        // TypeScript: `class C<T> extends B<T> implements I, J`.
        self.skip_type_parameters()?;
        let super_class = if self.check(&TokenKind::Extends) {
            Some(self.parse_class_heritage()?)
        } else {
            None
        };
        // `implements` is a keyword token in TypeScript mode.
        if self.check(&TokenKind::Implements) {
            self.advance();
            loop {
                self.skip_type()?;
                if !self.check(&TokenKind::Comma) {
                    break;
                }
                self.advance();
            }
        }
        self.expect(&TokenKind::LeftBrace)?;
        let mut constructor = None;
        // A class in this one's heritage or members has its own.
        let outer_assignments = self.class_assignments.take();
        let mut members = Vec::new();
        while !self.check(&TokenKind::RightBrace) {
            if self.check(&TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            if self.is_at_end() {
                return Err(Error::SyntaxError(
                    "Expected '}' to end the class body".into(),
                ));
            }
            match self.parse_class_element()? {
                ClassElement::Constructor(function) => {
                    if constructor.is_some() {
                        return Err(Error::SyntaxError(
                            "A class may only have one constructor".into(),
                        ));
                    }
                    constructor = Some(function);
                }
                ClassElement::Member(member) => members.push(member),
                ClassElement::Skipped => {}
            }
        }
        self.advance(); // `}`
        let span = self.span_from(start);
        let static_fields = self.finish_class_assignments(
            outer_assignments,
            &mut constructor,
            super_class.is_some(),
            span,
        )?;
        Ok(Class {
            id,
            super_class,
            constructor,
            members,
            static_fields,
            span,
        })
    }

    /// A method, getter, setter or the constructor of a class body
    /// (ES2015 14.5 ClassElement), after any `;` before it.
    #[inline(never)]
    fn parse_class_element(&mut self) -> Result<ClassElement, Error> {
        let typescript = self.is_typescript_mode();
        // TypeScript: `declare` and `abstract` members have no body.
        let mut bodyless = typescript && self.skip_class_modifiers();
        // `static` is a member's name when `(` (or in TypeScript, what
        // continues a field) follows.
        let is_static = self.check_contextual("static")
            && !matches!(
                self.scanner.peek_token().kind,
                TokenKind::LeftParen
                    | TokenKind::Equal
                    | TokenKind::Colon
                    | TokenKind::Semicolon
                    | TokenKind::Question
                    | TokenKind::Bang
                    | TokenKind::RightBrace
            );
        if is_static {
            self.advance();
            if typescript {
                bodyless |= self.skip_class_modifiers();
            }
        }
        if typescript && self.skip_index_signature()? {
            return Ok(ClassElement::Skipped);
        }
        // A method's source text starts after `static` (ES2019 toString).
        let start = self.current.span.start;
        let prefix = self.eat_method_prefix();
        if prefix == ASYNC | GENERATOR {
            return Err(async_generator_error());
        }
        let mut kind = PropertyKind::Init;
        if prefix == 0
            && (self.check_contextual("get") || self.check_contextual("set"))
            && !matches!(
                self.scanner.peek_token().kind,
                TokenKind::LeftParen
                    | TokenKind::Semicolon
                    | TokenKind::RightBrace
                    | TokenKind::Equal
                    | TokenKind::Colon
                    | TokenKind::Question
                    | TokenKind::Bang
            )
        {
            kind = if self.check_contextual("get") {
                PropertyKind::Get
            } else {
                PropertyKind::Set
            };
            self.advance();
        }
        let key = self.parse_property_name()?;
        // The early errors of 14.5.1 look at the key's string value; a
        // computed key never counts.
        let name = match &key {
            PropertyKey::Identifier(id) => Some(id.name.as_str()),
            PropertyKey::Literal(Literal::String(s)) => Some(s.as_str()),
            _ => None,
        };
        if is_static && name == Some("prototype") {
            return Err(Error::SyntaxError(
                "Classes may not have a static property named 'prototype'".into(),
            ));
        }
        if typescript
            && let Some(element) = self.parse_typescript_class_member(
                key.clone(),
                kind,
                prefix != 0,
                is_static,
                bodyless,
            )?
        {
            return Ok(element);
        }
        if !is_static && name == Some("constructor") {
            if kind != PropertyKind::Init || prefix != 0 {
                return Err(Error::SyntaxError(
                    "Class constructor may not be an accessor, a generator or async".into(),
                ));
            }
            return self.parse_class_constructor(start);
        }
        let value = match kind {
            PropertyKind::Init => self.parse_method_function_of(start, prefix)?,
            _ => self.parse_accessor_function(kind, start)?,
        };
        let Expression::Function(value) = value else {
            unreachable!("a method is a function expression")
        };
        Ok(ClassElement::Member(ClassMember {
            key,
            value,
            kind,
            is_static,
        }))
    }

    /// `extends LeftHandSideExpression` (ES2015 14.5 ClassHeritage), at
    /// `extends`.
    #[inline(never)]
    fn parse_class_heritage(&mut self) -> Result<Box<Expression>, Error> {
        self.advance(); // `extends`
        // An arrow function is a LeftHandSideExpression only in
        // parentheses.
        let heritage_start = self.current.span.start;
        let heritage = self.parse_call()?;
        // TypeScript: `extends B<T>`, whose type arguments `parse_call`
        // leaves, as no `(` follows them.
        if self.is_typescript_mode() && self.check(&TokenKind::LessThan) {
            self.skip_type_arguments()?;
        }
        let bare_arrow =
            matches!(&heritage, Expression::Arrow(arrow) if arrow.span.start == heritage_start);
        if bare_arrow || matches!(heritage, Expression::Update(_)) {
            return Err(Error::SyntaxError(
                "Unexpected token after class heritage".into(),
            ));
        }
        Ok(Box::new(heritage))
    }

    /// TypeScript: applies the assignments the class body just read
    /// declares (see [`lower_class_assignments`]), returning its static
    /// fields, and goes back to those of the class around it, `outer`.
    #[inline(never)]
    fn finish_class_assignments(
        &mut self,
        outer: Option<Box<ClassAssignments>>,
        constructor: &mut Option<FunctionExpression>,
        derived: bool,
        span: Span,
    ) -> Result<Vec<ClassField>, Error> {
        match std::mem::replace(&mut self.class_assignments, outer) {
            Some(assignments) => lower_class_assignments(constructor, *assignments, derived, span),
            None => Ok(Vec::new()),
        }
    }

    /// A class's `constructor(...) { ... }`, after its name; in TypeScript,
    /// with the parameter properties it declares.
    #[inline(never)]
    fn parse_class_constructor(&mut self, start: usize) -> Result<ClassElement, Error> {
        self.constructor_parameters_next = self.is_typescript_mode();
        let outer = std::mem::take(&mut self.parameter_properties);
        let parsed = self.parse_method_function(start, false);
        self.constructor_parameters_next = false;
        let properties = std::mem::replace(&mut self.parameter_properties, outer);
        let Expression::Function(function) = parsed? else {
            unreachable!("a method is a function expression")
        };
        if !properties.is_empty() {
            let assignments = self.class_assignments.get_or_insert_default();
            assignments.properties = properties;
            assignments.prologue = self.method_prologue;
        }
        Ok(ClassElement::Constructor(function))
    }

    /// TypeScript: skips the modifiers of a class member (`public`,
    /// `private`, `protected`, `readonly`, `abstract`, `declare`,
    /// `override`), each one only when the member's name follows on its
    /// line; returns whether `abstract` or `declare` was among them.
    #[inline(never)]
    fn skip_class_modifiers(&mut self) -> bool {
        let mut bodyless = false;
        while matches!(
            self.current.kind,
            TokenKind::Public
                | TokenKind::Private
                | TokenKind::Protected
                | TokenKind::Readonly
                | TokenKind::Abstract
                | TokenKind::Declare
                | TokenKind::Override
        ) {
            let Some(next) = self.peek_on_same_line().map(|token| token.kind) else {
                break;
            };
            let name_follows = next.identifier_name().is_some()
                || matches!(
                    next,
                    TokenKind::String(_)
                        | TokenKind::Number(_)
                        | TokenKind::LeftBracket
                        | TokenKind::Star
                );
            if !name_follows {
                break;
            }
            bodyless |= matches!(self.current.kind, TokenKind::Abstract | TokenKind::Declare);
            self.advance();
        }
        bodyless
    }

    /// TypeScript: skips an index signature member, `[key: K]: T;`, and
    /// returns true; false, reading nothing, at anything else.
    #[inline(never)]
    fn skip_index_signature(&mut self) -> Result<bool, Error> {
        if !self.check(&TokenKind::LeftBracket) {
            return Ok(false);
        }
        let mut scanner = self.scanner.clone();
        let name = next_token(&mut scanner).kind;
        let colon = next_token(&mut scanner).kind;
        if name.identifier_name().is_none() || colon != TokenKind::Colon {
            return Ok(false);
        }
        self.skip_type_member()?;
        self.consume_semicolon()?;
        Ok(true)
    }

    /// TypeScript: after a class member's name, reads it as a field (a
    /// declaration, or an initialized field) or as a method signature with
    /// no body (an overload, or an `abstract` or `declare` method), all
    /// erased as `tsc` erases them for an ES2015 target, except that an
    /// initialized field is returned to be assigned. `None`, reading
    /// nothing but a `?` or `!` mark, for a method with a body. `prefixed`
    /// says the name followed `*` or `async`, which only a method may.
    #[inline(never)]
    fn parse_typescript_class_member(
        &mut self,
        key: PropertyKey,
        kind: PropertyKind,
        prefixed: bool,
        is_static: bool,
        bodyless: bool,
    ) -> Result<Option<ClassElement>, Error> {
        // The optional `?` and definite `!` marks.
        if matches!(self.current.kind, TokenKind::Question | TokenKind::Bang) {
            self.advance();
        }
        let field = kind == PropertyKind::Init
            && !prefixed
            && (matches!(
                self.current.kind,
                TokenKind::Colon | TokenKind::Equal | TokenKind::Semicolon | TokenKind::RightBrace
            ) || (self.newline_before()
                && !matches!(
                    self.current.kind,
                    TokenKind::LeftParen | TokenKind::LessThan
                )));
        if !field {
            return Ok(self
                .skip_method_signature()?
                .then_some(ClassElement::Skipped));
        }
        let named_constructor = match &key {
            PropertyKey::Identifier(id) => id.name == "constructor",
            PropertyKey::Literal(Literal::String(s)) => s == "constructor",
            _ => false,
        };
        if named_constructor {
            return Err(Error::SyntaxError(
                "Classes may not have a field named 'constructor'".into(),
            ));
        }
        self.skip_optional_type_annotation()?;
        if !self.check(&TokenKind::Equal) {
            self.consume_semicolon()?;
            return Ok(Some(ClassElement::Skipped));
        }
        self.advance();
        if bodyless {
            return Err(Error::SyntaxError(
                "Initializers are not allowed in ambient contexts".into(),
            ));
        }
        if matches!(key, PropertyKey::Computed(_)) {
            return Err(Error::SyntaxError(
                "A field with a computed name is not supported".into(),
            ));
        }
        // An initializer is read as in a method of its own: no `yield`.
        let value = self.in_function(false, |this| {
            this.with_in_allowed(true, Self::parse_assignment)
        })?;
        self.consume_semicolon()?;
        let assignments = self.class_assignments.get_or_insert_default();
        let field = ClassField { key, value };
        if is_static {
            assignments.static_fields.push(field);
        } else {
            assignments.instance_fields.push(field);
        }
        Ok(Some(ClassElement::Skipped))
    }

    /// TypeScript: at what follows a method's name, skips a signature with
    /// no body, `m(a: T): U;`, and returns true; otherwise returns false
    /// with the parser where it was. An interrupt is not swallowed.
    fn skip_method_signature(&mut self) -> Result<bool, Error> {
        let snapshot = self.snapshot();
        let skipped = (|| {
            self.skip_type_parameters()?;
            if !self.check(&TokenKind::LeftParen) {
                return Ok(false);
            }
            self.skip_balanced()?;
            self.skip_return_type()?;
            Ok(!self.check(&TokenKind::LeftBrace))
        })();
        match skipped {
            Ok(true) => {
                self.consume_semicolon()?;
                Ok(true)
            }
            Err(error) if is_decisive(&error) => Err(error),
            _ => {
                self.restore(snapshot);
                Ok(false)
            }
        }
    }

    /// `super(arguments)`, `super.name` or `super[key]`, at `super`; where
    /// each is allowed is the compiler's to check, as for `new.target`.
    #[inline(never)]
    fn parse_super(&mut self) -> Result<Expression, Error> {
        // `new super()` is no SuperCall (ES2015 12.3.3).
        let new_callee = self.current.span.start == self.new_callee_start;
        self.advance(); // `super`
        match self.current.kind {
            TokenKind::LeftParen if !new_callee => {
                self.advance();
                let arguments = self.parse_arguments()?;
                self.expect(&TokenKind::RightParen)?;
                Ok(Expression::SuperCall(arguments))
            }
            // The member is read by the caller's chain.
            TokenKind::Dot | TokenKind::LeftBracket => Ok(Expression::Super),
            _ => Err(super_unexpected()),
        }
    }

    /// A generator method, `*name(params) { body }` (ES2015 14.4), at the
    /// `*`; `start` is its offset.
    #[inline(never)]
    fn parse_generator_method(&mut self, start: usize) -> Result<Property, Error> {
        if !self.check(&TokenKind::Star) {
            return self.parse_async_method(start);
        }
        self.advance(); // `*`
        let key = self.parse_property_name()?;
        let value = self.parse_method_function(start, true)?;
        Ok(Property {
            key,
            value,
            shorthand: false,
            method: true,
            kind: PropertyKind::Init,
        })
    }

    /// The body of a method, getter or setter whose parameters have been
    /// read, as a function expression whose source starts at `start`.
    fn parse_method_body(
        &mut self,
        params: Vec<Identifier>,
        defaults: Vec<Statement>,
        start: usize,
        generator: bool,
    ) -> Result<Expression, Error> {
        // TypeScript: skip return type annotation
        self.skip_return_type()?;

        self.expect(&TokenKind::LeftBrace)?;
        self.note_parameters(&params);
        let defaults_len = defaults.len();
        let body = with_parameter_defaults(
            self.parse_function_body()?,
            defaults,
            self.is_typescript_mode(),
        )?;
        self.method_prologue = directive_count(&body) + defaults_len;
        self.expect(&TokenKind::RightBrace)?;

        Ok(Expression::Function(FunctionExpression {
            id: None,
            params,
            body,
            is_async: false,
            is_generator: generator,
            span: self.span_from(start),
        }))
    }

    /// The parameters and body of an object literal getter or setter, after
    /// its name: a getter takes no parameter and a setter exactly one, not
    /// a rest parameter (ES2015 14.3). `start` is the offset of the `get`
    /// or `set`.
    #[inline(never)]
    fn parse_accessor_function(
        &mut self,
        kind: PropertyKind,
        start: usize,
    ) -> Result<Expression, Error> {
        self.in_function(false, |this| this.parse_accessor_rest(kind, start))
    }

    fn parse_accessor_rest(
        &mut self,
        kind: PropertyKind,
        start: usize,
    ) -> Result<Expression, Error> {
        self.expect(&TokenKind::LeftParen)?;
        let parameters = self.parse_parameters()?;
        let rest = parameters.rest;
        let (params, defaults) = parameters.into_parts()?;
        // PropertySetParameterList is one FormalParameter, with no
        // trailing comma (ES2017 14.3).
        let trailing_comma = self.previous.kind == TokenKind::Comma;
        self.expect(&TokenKind::RightParen)?;
        match (kind, params.len(), rest || trailing_comma) {
            (PropertyKind::Get, 0, _) | (PropertyKind::Set, 1, false) => {}
            (PropertyKind::Get, _, _) => {
                return Err(Error::SyntaxError(
                    "Getter must not have any formal parameters".into(),
                ));
            }
            _ => {
                return Err(Error::SyntaxError(
                    "Setter must have exactly one formal parameter".into(),
                ));
            }
        }
        self.parse_method_body(params, defaults, start, false)
    }

    // Helper methods

    fn advance(&mut self) {
        self.previous = std::mem::replace(&mut self.current, next_token(&mut self.scanner));
    }

    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.current.kind) == std::mem::discriminant(kind)
    }

    fn expect(&mut self, kind: &TokenKind) -> Result<(), Error> {
        if self.check(kind) {
            self.advance();
            Ok(())
        } else {
            Err(Error::SyntaxError(format!(
                "Expected {:?}, found {:?}",
                kind, self.current.kind
            )))
        }
    }

    fn expect_identifier(&mut self) -> Result<Identifier, Error> {
        self.ts_keyword_as_identifier();
        if let TokenKind::Identifier(name) = &self.current.kind {
            if self.at_reserved_in_function() {
                return Err(self.reserved_name_error());
            }
            let id = Identifier { name: name.clone() };
            self.advance();
            Ok(id)
        } else {
            Err(Error::SyntaxError(format!(
                "Expected identifier, found {:?}",
                self.current.kind
            )))
        }
    }

    /// An IdentifierName (ES5 7.6): an identifier or a reserved word, as a
    /// property name after `.` or in an object literal.
    fn expect_identifier_name(&mut self) -> Result<Identifier, Error> {
        if let Some(name) = self.current.kind.identifier_name() {
            let id = Identifier {
                name: name.to_owned(),
            };
            self.advance();
            Ok(id)
        } else {
            Err(Error::SyntaxError(format!(
                "Expected property name, found {:?}",
                self.current.kind
            )))
        }
    }

    fn is_at_end(&self) -> bool {
        matches!(self.current.kind, TokenKind::Eof)
    }

    /// Whether a line terminator (possibly inside a comment) separates the
    /// previous token from the current one.
    fn newline_before(&self) -> bool {
        let (start, end) = (self.previous.span.end, self.current.span.start);
        start <= end
            && self
                .source
                .get(start..end)
                .is_some_and(|gap| gap.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
    }

    /// Consumes the `;` ending a statement, or inserts it automatically
    /// (ES3 7.9.1) before `}`, at the end of the input or after a line
    /// terminator.
    fn consume_semicolon(&mut self) -> Result<(), Error> {
        if self.check(&TokenKind::Semicolon) {
            self.advance();
            return Ok(());
        }
        if self.check(&TokenKind::RightBrace) || self.is_at_end() || self.newline_before() {
            return Ok(());
        }
        Err(Error::SyntaxError(format!(
            "Expected Semicolon, found {:?}",
            self.current.kind
        )))
    }

    // ==================== TypeScript Support ====================

    /// Enable or disable TypeScript mode.
    ///
    /// When TypeScript mode is enabled, the parser will recognize TypeScript
    /// keywords and syntax, and strip type annotations at parse time.
    ///
    /// Called before anything is parsed, it applies from the first token,
    /// which is lexed again. Called mid-parse, it applies only to the tokens
    /// after the current one, which keeps the lexing of the old mode.
    ///
    /// # Arguments
    ///
    /// * `enabled` - Set to `true` to enable TypeScript parsing
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::parser::Parser;
    ///
    /// let mut parser = Parser::new("type Id = number; const x: Id = 42;");
    /// parser.set_typescript_mode(true);
    /// let ast = parser.parse_program().expect("Should parse");
    /// assert_eq!(ast.body.len(), 2);
    /// ```
    pub fn set_typescript_mode(&mut self, enabled: bool) {
        if enabled == self.is_typescript_mode() {
            return;
        }
        // `new` has already lexed the first token in the old mode. Before
        // anything is consumed, lex it again so that a script may start with
        // a TypeScript-only keyword such as `type` or `interface`.
        if self.at_start() {
            self.scanner = if enabled {
                Scanner::new_typescript(self.source)
            } else {
                Scanner::new(self.source)
            };
            self.current = next_token(&mut self.scanner);
        } else {
            self.scanner.set_typescript_mode(enabled);
        }
    }

    /// Whether no token has been consumed yet: `previous` is still the `Eof`
    /// placeholder at offset 0 that `new` and `new_typescript` start with.
    fn at_start(&self) -> bool {
        self.previous.kind == TokenKind::Eof && self.previous.span == crate::lexer::Span::new(0, 0)
    }

    /// In TypeScript mode, turns a TypeScript keyword in the current token
    /// into the identifier it spells. Every TypeScript keyword is
    /// contextual, so where a name is expected it is an ordinary name:
    /// `var type = 1`, `function f(is) {}`.
    fn ts_keyword_as_identifier(&mut self) {
        if self.current.kind.is_typescript_keyword() && self.is_typescript_mode() {
            self.convert_ts_keyword();
        }
    }

    /// Kept out of line, as it is rarely needed, so that the frames of the
    /// recursive descent stay small.
    #[inline(never)]
    fn convert_ts_keyword(&mut self) {
        {
            let name = self
                .current
                .kind
                .identifier_name()
                .unwrap_or_default()
                .to_owned();
            self.current.kind = TokenKind::Identifier(name);
        }
    }

    /// The token after the current one, as the parser reads it (`async`
    /// and the like as names), if no line terminator separates them
    /// (comments that contain one count, as in ES5 7.4).
    fn peek_on_same_line(&self) -> Option<Token> {
        let next = next_token(&mut self.scanner.clone());
        let between = self
            .source
            .get(self.current.span.end..next.span.start)
            .unwrap_or_default();
        let crosses_line = between.contains(['\n', '\r', '\u{2028}', '\u{2029}']);
        (!crosses_line).then_some(next)
    }

    /// Whether the next token is a name on the same line, as after the
    /// `type`, `interface` and `namespace` that start a declaration.
    fn next_is_name_on_same_line(&self) -> bool {
        self.peek_on_same_line().is_some_and(|next| {
            matches!(next.kind, TokenKind::Identifier(_)) || next.kind.is_typescript_keyword()
        })
    }

    /// Whether the current `declare` starts `declare const enum`.
    fn declares_const_enum(&self) -> bool {
        let mut scanner = self.scanner.clone();
        scanner.next_token().kind == TokenKind::Const
            && scanner.next_token().kind == TokenKind::Enum
    }

    /// Whether the next token, on the same line, starts the declaration in
    /// a `declare` statement: `declare const x: T;`, `declare function f();`.
    fn next_starts_ambient_declaration(&self) -> bool {
        self.peek_on_same_line()
            .is_some_and(|next| match &next.kind {
                TokenKind::Var
                | TokenKind::Let
                | TokenKind::Const
                | TokenKind::Function
                | TokenKind::Class
                | TokenKind::Enum
                | TokenKind::Async
                | TokenKind::Type
                | TokenKind::Interface
                | TokenKind::Namespace
                | TokenKind::Abstract => true,
                TokenKind::Identifier(name) => {
                    name == "module" || name == "global" || name == "async"
                }
                _ => false,
            })
    }

    /// Check if the parser is in TypeScript mode.
    fn is_typescript_mode(&self) -> bool {
        self.scanner.is_typescript_mode()
    }

    /// Skip a type annotation if present (e.g., `: number`).
    fn skip_type_annotation(&mut self) -> Result<(), Error> {
        if !self.is_typescript_mode() {
            return Ok(());
        }
        if self.check(&TokenKind::Colon) {
            self.advance();
            self.skip_type()?;
        }
        Ok(())
    }

    /// TypeScript: skips the `!` of a definite assignment assertion,
    /// `let x!: number`.
    fn skip_definite_assignment(&mut self) {
        if self.is_typescript_mode()
            && self.check(&TokenKind::Bang)
            && self.scanner.peek_token().kind == TokenKind::Colon
        {
            self.advance();
        }
    }

    /// Skip an optional type annotation with `?:` syntax.
    fn skip_optional_type_annotation(&mut self) -> Result<bool, Error> {
        if !self.is_typescript_mode() {
            return Ok(false);
        }
        let is_optional = self.check(&TokenKind::Question);
        if is_optional {
            self.advance();
        }
        if self.check(&TokenKind::Colon) {
            self.advance();
            self.skip_type()?;
        }
        Ok(is_optional)
    }

    /// Skip a return type annotation (e.g., `): number`).
    fn skip_return_type(&mut self) -> Result<(), Error> {
        if !self.is_typescript_mode() {
            return Ok(());
        }
        if self.check(&TokenKind::Colon) {
            self.advance();
            self.skip_type_or_predicate()?;
        }
        Ok(())
    }

    /// Skips a return type, which may be a type predicate: `x is T`,
    /// `asserts x` or `asserts x is T`.
    fn skip_type_or_predicate(&mut self) -> Result<(), Error> {
        // `asserts x`, `asserts this`; but in `asserts is T`, `asserts`
        // names the parameter.
        if self.check(&TokenKind::Asserts)
            && self.peek_on_same_line().is_some_and(|next| {
                next.kind == TokenKind::This
                    || (next.kind != TokenKind::Is
                        && (matches!(next.kind, TokenKind::Identifier(_))
                            || next.kind.is_typescript_keyword()))
            })
        {
            self.advance();
        }
        self.skip_type()?;
        if self.check(&TokenKind::Is) && !self.newline_before() {
            self.advance();
            self.skip_type()?;
        }
        Ok(())
    }

    /// Consumes the `>` that closes type arguments or a type assertion. A
    /// `>>` or `>>>` there closes several at once, so only its first `>` is
    /// consumed.
    fn expect_type_close(&mut self) -> Result<(), Error> {
        let rest = match self.current.kind {
            TokenKind::GreaterThan => {
                self.advance();
                return Ok(());
            }
            TokenKind::RightShift => TokenKind::GreaterThan,
            TokenKind::UnsignedRightShift => TokenKind::RightShift,
            TokenKind::GreaterThanEqual => TokenKind::Equal,
            TokenKind::RightShiftEqual => TokenKind::GreaterThanEqual,
            TokenKind::UnsignedRightShiftEqual => TokenKind::RightShiftEqual,
            _ => return self.expect(&TokenKind::GreaterThan),
        };
        self.current.kind = rest;
        self.current.span = Span::new(self.current.span.start + 1, self.current.span.end);
        Ok(())
    }

    /// Skip a type expression (unions, intersections, generics, etc.).
    fn skip_type(&mut self) -> Result<(), Error> {
        self.guard_stack()?;
        self.skip_union_type()
    }

    /// Skip a union type: `A | B | C`
    fn skip_union_type(&mut self) -> Result<(), Error> {
        // A leading `|`, as in `type T =\n  | "a"\n  | "b"`.
        if self.check(&TokenKind::Pipe) {
            self.advance();
        }
        self.skip_intersection_type()?;
        while self.check(&TokenKind::Pipe) {
            self.advance();
            self.skip_intersection_type()?;
        }
        Ok(())
    }

    /// Skip an intersection type: `A & B & C`
    fn skip_intersection_type(&mut self) -> Result<(), Error> {
        if self.check(&TokenKind::Ampersand) {
            self.advance();
        }
        self.skip_primary_type()?;
        while self.check(&TokenKind::Ampersand) {
            self.advance();
            self.skip_primary_type()?;
        }
        Ok(())
    }

    /// Skip a primary type expression.
    fn skip_primary_type(&mut self) -> Result<(), Error> {
        // `abstract new () => T`
        if self.check(&TokenKind::Abstract) && self.scanner.peek_token().kind == TokenKind::New {
            self.advance();
        }
        // `unique symbol`
        if self.check_identifier("unique")
            && self.scanner.peek_token().kind == TokenKind::Identifier("symbol".into())
        {
            self.advance();
        }
        // A TypeScript keyword that is not a type operator names a type or
        // a parameter here: `asserts type is T`.
        if !matches!(
            self.current.kind,
            TokenKind::Any
                | TokenKind::Unknown
                | TokenKind::Never
                | TokenKind::Keyof
                | TokenKind::Readonly
                | TokenKind::Infer
        ) {
            self.ts_keyword_as_identifier();
        }
        match &self.current.kind {
            TokenKind::Any
            | TokenKind::Unknown
            | TokenKind::Never
            | TokenKind::Void
            | TokenKind::Null => {
                self.advance();
            }
            TokenKind::Identifier(name) => {
                // A keyword type, `number`, takes no type arguments: in
                // `x as number < 2` the `<` compares.
                let keyword_type = matches!(
                    name.as_str(),
                    "number" | "string" | "boolean" | "symbol" | "bigint" | "object" | "undefined"
                );
                self.advance();
                // Type arguments start on the line of the name, as `tsc`
                // reads them: a `<` on the next line starts something else,
                // such as a generic call signature.
                if self.check(&TokenKind::LessThan) && !keyword_type && !self.newline_before() {
                    self.with_conditional_extends(false, Self::skip_type_arguments)?;
                }
                while self.check(&TokenKind::Dot) {
                    self.advance();
                    self.expect_identifier()?;
                    if self.check(&TokenKind::LessThan) && !self.newline_before() {
                        self.with_conditional_extends(false, Self::skip_type_arguments)?;
                    }
                }
            }
            TokenKind::Import => self.skip_import_type()?,
            TokenKind::Typeof => {
                self.advance();
                if self.check(&TokenKind::This) {
                    self.advance();
                } else if self.check(&TokenKind::Import) {
                    // `typeof import("m")`, the module's type.
                    self.skip_import_type()?;
                    self.skip_type_postfix()?;
                    return Ok(());
                } else {
                    self.expect_identifier()?;
                }
                while self.check(&TokenKind::Dot) {
                    self.advance();
                    self.expect_identifier_name()?;
                }
                // `typeof f<T>`, an instantiation expression's type.
                if self.check(&TokenKind::LessThan) && !self.newline_before() {
                    self.with_conditional_extends(false, Self::skip_type_arguments)?;
                }
            }
            TokenKind::Keyof | TokenKind::Readonly => {
                self.advance();
                self.skip_type()?;
            }
            // Inside brackets, conditional types start again.
            TokenKind::LeftBracket => {
                self.with_conditional_extends(false, Self::skip_tuple_type)?;
            }
            TokenKind::LeftParen => {
                self.with_conditional_extends(false, Self::skip_parenthesized_type)?;
            }
            TokenKind::LeftBrace => {
                self.with_conditional_extends(false, Self::skip_object_type)?;
            }
            // A template literal type, `` `a${string}` ``.
            TokenKind::Template(_) => self.skip_template_literal_type()?,
            // Literal types, bigint ones (`1n`) among them.
            TokenKind::String(_)
            | TokenKind::Number(_)
            | TokenKind::BigInt(_)
            | TokenKind::True
            | TokenKind::False => {
                self.advance();
            }
            TokenKind::Infer => {
                self.advance();
                self.expect_identifier()?;
                self.skip_infer_constraint()?;
            }
            // A negative number literal type, `-1`.
            TokenKind::Minus => {
                self.advance();
                if !matches!(
                    self.current.kind,
                    TokenKind::Number(_) | TokenKind::BigInt(_)
                ) {
                    return Err(Error::SyntaxError(
                        "Expected a number after '-' in a type".into(),
                    ));
                }
                self.advance();
            }
            // A generic function type, `<T>(x: T) => T`.
            TokenKind::LessThan => {
                self.skip_type_parameters()?;
                self.skip_function_type()?;
            }
            // The `this` type.
            TokenKind::This => {
                self.advance();
            }
            // A constructor type, `new <T>(x: T) => C`.
            TokenKind::New => {
                self.advance();
                self.skip_type_parameters()?;
                self.skip_function_type()?;
            }
            _ => {
                return Err(Error::SyntaxError(format!(
                    "Expected a type, found {:?}",
                    self.current.kind
                )));
            }
        }
        self.skip_type_postfix()?;
        Ok(())
    }

    /// In parentheses, skips what starts with `{` or `[`: a type, as in
    /// `({ a: number })[]`, or a destructuring parameter, as in
    /// `({ a }: T) => U`, which is followed by `:` or `?`.
    fn skip_type_or_pattern_parameter(&mut self) -> Result<(), Error> {
        let snapshot = self.snapshot();
        match self.skip_type() {
            Ok(()) if matches!(self.current.kind, TokenKind::Comma | TokenKind::RightParen) => {
                return Ok(());
            }
            Err(error) if is_decisive(&error) => return Err(error),
            _ => self.restore(snapshot),
        }
        self.skip_balanced()?;
        if self.check(&TokenKind::Question) {
            self.advance();
        }
        if self.check(&TokenKind::Colon) {
            self.advance();
            self.skip_type()?;
        }
        Ok(())
    }

    /// Skips the tokens from a `{`, `[` or `(` to the one that closes it.
    fn skip_balanced(&mut self) -> Result<(), Error> {
        let mut depth = 0usize;
        loop {
            match self.current.kind {
                TokenKind::LeftBrace | TokenKind::LeftBracket | TokenKind::LeftParen => depth += 1,
                TokenKind::RightBrace | TokenKind::RightBracket | TokenKind::RightParen => {
                    depth -= 1;
                }
                TokenKind::Eof => {
                    return Err(Error::SyntaxError("Unexpected end of input".into()));
                }
                _ => {}
            }
            self.advance();
            if depth == 0 {
                return Ok(());
            }
        }
    }

    /// Skips the constraint of `infer U extends C`, unless the `extends`
    /// starts a conditional type, `infer U extends C ? A : B`, which it
    /// cannot in the `extends` clause of another.
    fn skip_infer_constraint(&mut self) -> Result<(), Error> {
        if !self.check(&TokenKind::Extends) {
            return Ok(());
        }
        if self.in_conditional_extends {
            self.advance();
            return self.skip_type();
        }
        let snapshot = self.snapshot();
        self.advance();
        match self.skip_type() {
            Ok(()) if !self.check(&TokenKind::Question) => Ok(()),
            Err(error) if is_decisive(&error) => Err(error),
            _ => {
                self.restore(snapshot);
                Ok(())
            }
        }
    }

    /// Runs `skip` with [`Parser::in_conditional_extends`] set to `value`.
    fn with_conditional_extends(
        &mut self,
        value: bool,
        skip: fn(&mut Self) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let outer = std::mem::replace(&mut self.in_conditional_extends, value);
        let result = skip(self);
        self.in_conditional_extends = outer;
        result
    }

    /// Skips the `(params) => T` of a function or constructor type.
    fn skip_function_type(&mut self) -> Result<(), Error> {
        if !self.check(&TokenKind::LeftParen) {
            return Err(Error::SyntaxError("Expected '(' in a function type".into()));
        }
        self.skip_parenthesized_type()
    }

    /// Skips an import type, `import("m").T<U>`, whose module may have
    /// attributes, `import("m", { with: { ... } })`.
    fn skip_import_type(&mut self) -> Result<(), Error> {
        self.expect(&TokenKind::Import)?;
        self.expect(&TokenKind::LeftParen)?;
        if !matches!(self.current.kind, TokenKind::String(_)) {
            return Err(Error::SyntaxError(format!(
                "Expected a module name in an import type, found {:?}",
                self.current.kind
            )));
        }
        self.advance();
        if self.check(&TokenKind::Comma) {
            self.advance();
            if !self.check(&TokenKind::RightParen) {
                self.skip_object_type()?;
                if self.check(&TokenKind::Comma) {
                    self.advance();
                }
            }
        }
        self.expect(&TokenKind::RightParen)?;
        while self.check(&TokenKind::Dot) {
            self.advance();
            self.expect_identifier_name()?;
        }
        if self.check(&TokenKind::LessThan) && !self.newline_before() {
            self.with_conditional_extends(false, Self::skip_type_arguments)?;
        }
        Ok(())
    }

    /// Skips a template literal type, `` `a${string}-${T}` ``, from its
    /// opening backtick. The scanner stops a template at its first `${`, so
    /// the source is skipped as text, past each substitution (in which
    /// strings and nested templates may appear), to the closing backtick.
    fn skip_template_literal_type(&mut self) -> Result<(), Error> {
        let start = self.current.span.start;
        let end = template_end(self.source, start)
            .ok_or_else(|| Error::SyntaxError("Unterminated template literal type".into()))?;
        self.scanner.seek(end);
        self.advance();
        // The type is one token, whose end is the closing backtick.
        self.previous.span = Span::new(start, end);
        Ok(())
    }

    /// Skip a tuple type: `[A, B?, ...C[]]`, whose elements may be labelled
    /// (`[name: A, rest?: B]`).
    fn skip_tuple_type(&mut self) -> Result<(), Error> {
        self.expect(&TokenKind::LeftBracket)?;
        while !self.check(&TokenKind::RightBracket) && !self.is_at_end() {
            if self.check(&TokenKind::Ellipsis) {
                self.advance();
            }
            let named = matches!(self.current.kind, TokenKind::Identifier(_))
                || self.current.kind.is_typescript_keyword();
            let label = named
                && matches!(
                    self.scanner.peek_token().kind,
                    TokenKind::Colon | TokenKind::Question
                );
            if label {
                self.advance(); // the label
                if self.check(&TokenKind::Question) {
                    self.advance();
                }
                if self.check(&TokenKind::Colon) {
                    self.advance();
                    self.skip_type()?;
                }
                // Otherwise it was `T?`, an optional element of type `T`.
            } else {
                self.skip_type()?;
                if self.check(&TokenKind::Question) {
                    self.advance();
                }
            }
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }
        self.expect(&TokenKind::RightBracket)?;
        Ok(())
    }

    /// Skip postfix type modifiers like `[]` or `extends X ? Y : Z`
    fn skip_type_postfix(&mut self) -> Result<(), Error> {
        loop {
            // `T[]` and `T[K]`, but `[` on the next line starts a statement.
            if self.check(&TokenKind::LeftBracket) && !self.newline_before() {
                self.advance();
                if !self.check(&TokenKind::RightBracket) {
                    self.skip_type()?;
                }
                self.expect(&TokenKind::RightBracket)?;
                continue;
            }
            if self.check(&TokenKind::Extends) && !self.in_conditional_extends {
                self.advance();
                self.with_conditional_extends(true, Self::skip_type)?;
                self.expect(&TokenKind::Question)?;
                self.skip_type()?;
                self.expect(&TokenKind::Colon)?;
                self.skip_type()?;
                continue;
            }
            break;
        }
        Ok(())
    }

    /// Skip type arguments: `<A, B, C>`
    ///
    /// Whether type arguments can be read from a `<` depends on the source
    /// after it alone, so a `<` they could not be read from is not tried
    /// again: a long chain like `a < b < c < ...`, read as nested type
    /// arguments from each `<` in turn, stays linear.
    fn skip_type_arguments(&mut self) -> Result<(), Error> {
        if !self.check(&TokenKind::LessThan) {
            return Ok(());
        }
        let start = self.current.span.start;
        if self.failed_type_arguments.contains(&start) {
            return Err(Error::SyntaxError("Invalid type arguments".into()));
        }
        let result = self.skip_type_arguments_from_less_than();
        if let Err(error) = &result
            && !is_decisive(error)
        {
            self.failed_type_arguments.insert(start);
        }
        result
    }

    fn skip_type_arguments_from_less_than(&mut self) -> Result<(), Error> {
        // Type arguments nest only so deep in any real program: deeper, as
        // in a long chain `a < b < c < ...` read as `a<b<c<...>>>`, it is
        // not type arguments. That keeps the try from running out of stack,
        // which would end the parse (see `Parser::ran_out_of_stack`).
        if self.type_argument_depth == MAX_TYPE_ARGUMENT_DEPTH {
            return Err(Error::SyntaxError("Type arguments nest too deep".into()));
        }
        self.type_argument_depth += 1;
        let result = self.skip_type_argument_list();
        self.type_argument_depth -= 1;
        result
    }

    fn skip_type_argument_list(&mut self) -> Result<(), Error> {
        self.advance();
        if !self.check(&TokenKind::GreaterThan) {
            self.skip_type()?;
            while self.check(&TokenKind::Comma) {
                self.advance();
                self.skip_type()?;
            }
        }
        self.expect_type_close()
    }

    /// Skip type parameters: `<T, U extends V>`
    fn skip_type_parameters(&mut self) -> Result<(), Error> {
        if !self.is_typescript_mode() || !self.check(&TokenKind::LessThan) {
            return Ok(());
        }
        self.advance();
        // A trailing comma is allowed, as in `<T,>(x: T) => x`.
        while !self.check(&TokenKind::GreaterThan) {
            // Modifiers, `in`, `out` and `const`, unless the name follows.
            while matches!(
                self.current.kind,
                TokenKind::In | TokenKind::Out | TokenKind::Const
            ) && !matches!(
                self.scanner.peek_token().kind,
                TokenKind::Comma | TokenKind::GreaterThan | TokenKind::Extends | TokenKind::Equal
            ) {
                self.advance();
            }
            self.expect_identifier()?;
            if self.check(&TokenKind::Extends) {
                self.advance();
                self.skip_type()?;
            }
            if self.check(&TokenKind::Equal) {
                self.advance();
                self.skip_type()?;
            }
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }
        self.expect(&TokenKind::GreaterThan)?;
        Ok(())
    }

    /// Skip a parenthesized type or function type.
    fn skip_parenthesized_type(&mut self) -> Result<(), Error> {
        let function_type = self.starts_function_type();
        self.expect(&TokenKind::LeftParen)?;
        if !self.check(&TokenKind::RightParen) {
            loop {
                if function_type {
                    // `(public a: T) => U`, which `tsc` reports but erases.
                    while matches!(
                        self.current.kind,
                        TokenKind::Public
                            | TokenKind::Private
                            | TokenKind::Protected
                            | TokenKind::Readonly
                    ) && {
                        let next = next_token(&mut self.scanner.clone()).kind;
                        matches!(
                            next,
                            TokenKind::This | TokenKind::LeftBrace | TokenKind::LeftBracket
                        ) || is_binding_name(&next)
                    } {
                        self.advance();
                    }
                }
                if self.check(&TokenKind::Ellipsis) {
                    self.advance();
                }
                // A parameter's name may be a keyword, or `this`, when a
                // `:`, `?`, `,` or `)` follows it.
                let next = self.scanner.peek_token().kind;
                let names_parameter = matches!(
                    next,
                    TokenKind::Colon
                        | TokenKind::Question
                        | TokenKind::Comma
                        | TokenKind::RightParen
                );
                if names_parameter && self.check(&TokenKind::This) {
                    self.current.kind = TokenKind::Identifier("this".into());
                } else if names_parameter {
                    self.ts_keyword_as_identifier();
                }
                // Otherwise, as in `(string | number)[]`, it starts a type.
                if matches!(
                    self.current.kind,
                    TokenKind::LeftBrace | TokenKind::LeftBracket
                ) {
                    self.skip_type_or_pattern_parameter()?;
                } else if names_parameter && let TokenKind::Identifier(_) = &self.current.kind {
                    self.advance();
                    if self.check(&TokenKind::Question) {
                        self.advance();
                    }
                    if self.check(&TokenKind::Colon) {
                        self.advance();
                        self.skip_type()?;
                    }
                } else {
                    self.skip_type()?;
                }
                // `(a = 1) => U`, which `tsc` reports but erases.
                if function_type && self.check(&TokenKind::Equal) {
                    self.advance();
                    self.parse_assignment()?;
                }
                if !self.check(&TokenKind::Comma) {
                    break;
                }
                self.advance();
                // A trailing comma after a function type's parameters.
                if function_type && self.check(&TokenKind::RightParen) {
                    break;
                }
            }
        }
        self.expect(&TokenKind::RightParen)?;
        // A `=>` after a parenthesized type, as in an arrow function's
        // `(): (A | B) => body`, is not the type's.
        if function_type && self.check(&TokenKind::Arrow) {
            self.advance();
            self.skip_type_or_predicate()?;
        }
        Ok(())
    }

    /// Whether the `(` here starts a function type's parameters rather
    /// than a parenthesized type, as `tsc` decides: it does when `)` or
    /// `...` follows it, or a parameter's name (not a reserved word) or
    /// binding pattern, after any modifiers, followed by `:`, `,`, `?` or
    /// `=`, or by `)` and `=>`.
    fn starts_function_type(&self) -> bool {
        let mut scanner = self.scanner.clone();
        let mut token = next_token(&mut scanner);
        if matches!(token.kind, TokenKind::RightParen | TokenKind::Ellipsis) {
            return true;
        }
        // A modifier is one only before a parameter: `(readonly: T)` names
        // the parameter `readonly`.
        while matches!(
            token.kind,
            TokenKind::Public | TokenKind::Private | TokenKind::Protected | TokenKind::Readonly
        ) {
            let mut ahead = scanner.clone();
            let next = next_token(&mut ahead);
            let starts_parameter = matches!(
                next.kind,
                TokenKind::This | TokenKind::LeftBrace | TokenKind::LeftBracket
            ) || is_binding_name(&next.kind);
            if !starts_parameter {
                break;
            }
            scanner = ahead;
            token = next;
        }
        let after = match token.kind {
            TokenKind::LeftBrace | TokenKind::LeftBracket => {
                match skip_binding_pattern(&mut scanner, &token, 0) {
                    Some(after) => after,
                    None => return false,
                }
            }
            TokenKind::This => next_token(&mut scanner),
            ref kind if is_binding_name(kind) => next_token(&mut scanner),
            _ => return false,
        };
        match after.kind {
            TokenKind::Colon | TokenKind::Comma | TokenKind::Question | TokenKind::Equal => true,
            TokenKind::RightParen => next_token(&mut scanner).kind == TokenKind::Arrow,
            _ => false,
        }
    }

    /// Skip an object type literal or interface body: properties
    /// (`readonly a?: T`), methods (`m<T>(a: T): U`), call and construct
    /// signatures (`(a): T`, `new (a): T`), accessors (`get a(): T`) and
    /// index signatures (`[key: string]: T`). Any name, keywords included,
    /// may name a member.
    fn skip_object_type(&mut self) -> Result<(), Error> {
        self.expect(&TokenKind::LeftBrace)?;
        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            self.skip_type_member()?;
            if self.check(&TokenKind::Semicolon) || self.check(&TokenKind::Comma) {
                self.advance();
            } else if !self.check(&TokenKind::RightBrace) && !self.newline_before() {
                return Err(Error::SyntaxError(format!(
                    "Unexpected token in type: {:?}",
                    self.current.kind
                )));
            }
        }
        self.expect(&TokenKind::RightBrace)?;
        Ok(())
    }

    /// Skips one member of an object type (see [`Parser::skip_object_type`]).
    fn skip_type_member(&mut self) -> Result<(), Error> {
        // Modifiers, when a member name follows them.
        while matches!(
            self.current.kind,
            TokenKind::Readonly | TokenKind::Plus | TokenKind::Minus
        ) || matches!(&self.current.kind, TokenKind::Identifier(word) if word == "get" || word == "set")
        {
            // A modifier's member name is on its line.
            let Some(next) = self.peek_on_same_line().map(|token| token.kind) else {
                break;
            };
            let name_follows = next.identifier_name().is_some()
                || matches!(
                    next,
                    TokenKind::String(_) | TokenKind::Number(_) | TokenKind::LeftBracket
                )
                || next == TokenKind::Readonly;
            if !name_follows {
                break;
            }
            self.advance();
        }
        match &self.current.kind {
            // A call signature: `(a: T): U` or `<T>(a: T): U`.
            TokenKind::LeftParen | TokenKind::LessThan => {}
            // A construct signature, unless `new` names a member.
            TokenKind::New
                if matches!(
                    self.scanner.peek_token().kind,
                    TokenKind::LeftParen | TokenKind::LessThan
                ) =>
            {
                self.advance();
            }
            // An index signature `[key: K]: T`, a mapped type `[K in T]:
            // U`, or a computed name `[Symbol.iterator]`.
            TokenKind::LeftBracket => {
                self.advance();
                self.ts_keyword_as_identifier();
                let named = matches!(self.current.kind, TokenKind::Identifier(_));
                let next = self.scanner.peek_token().kind;
                if named && matches!(next, TokenKind::Colon | TokenKind::In) {
                    self.advance();
                    self.advance();
                    self.skip_type()?;
                    if self.check(&TokenKind::As) {
                        self.advance();
                        self.skip_type()?;
                    }
                } else {
                    self.with_in_allowed(true, Self::parse_assignment)?;
                }
                self.expect(&TokenKind::RightBracket)?;
            }
            TokenKind::String(_) | TokenKind::Number(_) => self.advance(),
            kind if kind.identifier_name().is_some() => self.advance(),
            other => {
                return Err(Error::SyntaxError(format!(
                    "Unexpected token in type: {other:?}"
                )));
            }
        }
        if matches!(
            self.current.kind,
            TokenKind::Question | TokenKind::Plus | TokenKind::Minus
        ) {
            // `?`, or the `+?`/`-?` of a mapped type.
            self.advance();
            if self.check(&TokenKind::Question) {
                self.advance();
            }
        }
        self.skip_type_parameters()?;
        if self.check(&TokenKind::LeftParen) {
            self.skip_signature_parameters()?;
        }
        if self.check(&TokenKind::Colon) {
            self.advance();
            // A type, or a return type's predicate: `asserts this`, or
            // `x is T` with `is` on the line of `x`.
            self.skip_type_or_predicate()?;
        }
        Ok(())
    }

    /// Skips the `( ... )` parameter list of a signature in a type.
    fn skip_signature_parameters(&mut self) -> Result<(), Error> {
        self.expect(&TokenKind::LeftParen)?;
        self.parse_parameters()?;
        self.expect(&TokenKind::RightParen)
    }

    /// Skip a complete type alias declaration: `type Name<T> = Type;`
    fn skip_type_alias(&mut self) -> Result<(), Error> {
        self.expect(&TokenKind::Type)?;
        self.expect_identifier()?;
        self.skip_type_parameters()?;
        self.expect(&TokenKind::Equal)?;
        self.skip_type()?;
        self.consume_semicolon()
    }

    /// Skip a complete interface declaration: `interface Name<T> extends A, B { ... }`
    fn skip_interface(&mut self) -> Result<(), Error> {
        self.expect(&TokenKind::Interface)?;
        self.expect_identifier()?;
        self.skip_type_parameters()?;
        if self.check(&TokenKind::Extends) {
            self.advance();
            self.skip_type()?;
            while self.check(&TokenKind::Comma) {
                self.advance();
                self.skip_type()?;
            }
        }
        self.skip_object_type()?;
        Ok(())
    }

    /// Skip a declare statement: `declare ...`
    fn skip_declare_statement(&mut self) -> Result<(), Error> {
        // What it declares exists at run time, and hides an enum of the
        // same name in a value lookup, `E["A"]`.
        for name in self.skip_declare(false)? {
            self.note_declared_name(&Identifier { name }, true);
        }
        Ok(())
    }

    /// Skips the rest of an ambient declaration: to the `;` that ends it,
    /// or past the `{ ... }` of its body.
    fn skip_declaration_rest(&mut self) -> Result<(), Error> {
        self.skip_declaration_tokens(false)
    }

    /// Skips the tokens of a declaration that is not read: to the `;` that
    /// ends it, or past the `{ ... }` of its body (and a `;` after it); not
    /// past a `}` it did not open. Brackets nest, `<` and `>` among them,
    /// so a body is told from an object type in `<T extends { a: 1 }>`; a
    /// template literal type is one token. With `at_new_line`, a new line
    /// that starts a declaration ends it too, as one without a `;` does in
    /// an ambient namespace body.
    fn skip_declaration_tokens(&mut self, at_new_line: bool) -> Result<(), Error> {
        // The brackets open, innermost last, and how many of them are `{`.
        let mut open: Vec<TokenKind> = Vec::new();
        let mut braces = 0usize;
        let mut first = true;
        loop {
            self.interrupt.poll()?;
            if at_new_line
                && !first
                && open.is_empty()
                && self.newline_before()
                && !self.previous.kind.continues_type()
                && self.current.kind.starts_ambient_declaration()
            {
                return Ok(());
            }
            first = false;
            match &self.current.kind {
                TokenKind::Eof => return Ok(()),
                TokenKind::Semicolon if open.is_empty() => {
                    self.advance();
                    return Ok(());
                }
                TokenKind::RightBrace if braces == 0 => return Ok(()),
                TokenKind::Template(_) => self.skip_template_literal_type()?,
                TokenKind::LeftBrace
                | TokenKind::LeftParen
                | TokenKind::LeftBracket
                | TokenKind::LessThan => {
                    if open.len() == MAX_SKIPPED_NESTING {
                        return Err(Error::SyntaxError(NESTING_TOO_DEEP.into()));
                    }
                    if self.check(&TokenKind::LeftBrace) {
                        braces += 1;
                    }
                    open.push(self.current.kind.clone());
                    self.advance();
                }
                TokenKind::RightBrace | TokenKind::RightParen | TokenKind::RightBracket => {
                    let opener = match self.current.kind {
                        TokenKind::RightBrace => TokenKind::LeftBrace,
                        TokenKind::RightParen => TokenKind::LeftParen,
                        _ => TokenKind::LeftBracket,
                    };
                    // A `<` left open was a less-than, not a bracket.
                    while open.last() == Some(&TokenKind::LessThan) {
                        open.pop();
                    }
                    if open.pop().as_ref() != Some(&opener) {
                        return Err(Error::SyntaxError(format!(
                            "Unexpected {:?} in a declaration",
                            self.current.kind
                        )));
                    }
                    self.advance();
                    if opener == TokenKind::LeftBrace {
                        braces -= 1;
                        // The end of a body, `class C { ... }`, ends it.
                        if open.is_empty() {
                            if self.check(&TokenKind::Semicolon) {
                                self.advance();
                            }
                            return Ok(());
                        }
                    }
                }
                // `>`, and the tokens that start with it in a type, as in
                // `A<B<C>>` or `<T extends A<B>= C>`.
                TokenKind::GreaterThan
                | TokenKind::GreaterThanEqual
                | TokenKind::RightShift
                | TokenKind::RightShiftEqual
                | TokenKind::UnsignedRightShift
                | TokenKind::UnsignedRightShiftEqual => {
                    let closes = match self.current.kind {
                        TokenKind::GreaterThan | TokenKind::GreaterThanEqual => 1,
                        TokenKind::RightShift | TokenKind::RightShiftEqual => 2,
                        _ => 3,
                    };
                    for _ in 0..closes {
                        if open.last() == Some(&TokenKind::LessThan) {
                            open.pop();
                        }
                    }
                    self.advance();
                }
                _ => self.advance(),
            }
        }
    }
    /// Parses `namespace A.B { ... }` (or `module A.B { ... }`) and lowers
    /// it to JavaScript as `tsc` does, so its code runs and its exports land
    /// on a shared object:
    ///
    /// ```javascript
    /// var A;
    /// (function (A) {
    ///     var B;
    ///     (function (B) { /* body */ })(B = A.B || (A.B = {}));
    /// })(A || (A = {}));
    /// ```
    ///
    /// Declarations with the same name merge into one object, and so do
    /// exported nested namespaces and enums, which bind through their
    /// parent: `(I = N.I || (N.I = {}))`. See [`Parser::parse_namespace_body`]
    /// for the exports. Unlike in the sketch above, each function's
    /// parameter has a name source code cannot spell (see
    /// [`namespace_parameter`]), so no local name can shadow it.
    fn parse_namespace_declaration(&mut self) -> Result<Statement, Error> {
        self.needs_second_pass = true;
        let parent = self.export_parent.take();
        let start = self.current.span.start;
        self.advance(); // `namespace` or `module`
        let names = self.parse_dotted_name()?;
        let innermost = names.last().expect("a namespace has a name").clone();
        let own_key = self.declaration_key(&names[0], parent.is_some());
        self.note_namespace_name(&names[0], own_key);

        // The namespace's key in `namespace_exports`: its dotted path (see
        // `Parser::declaration_key`), and one for each name of a dotted
        // declaration.
        let outer_depth = self.namespace_path.len();
        let first = self.declaration_segment(&names[0], parent.is_some());
        self.namespace_path.push(first);
        let mut keys = vec![self.namespace_path.join(".")];
        for name in &names[1..] {
            // In `namespace A.B`, `A` exports `B`.
            let outer = self.namespace_path.join(".");
            self.namespace_exports
                .entry(outer)
                .or_default()
                .insert(name.name.clone());
            self.namespace_path.push(name.name.clone());
            keys.push(self.namespace_path.join("."));
        }
        let outer_declaration = self.declaration_scope.replace(start);
        // The outer names of a dotted declaration, innermost first: the
        // body sees what each exports.
        let outer: Vec<(Identifier, String)> = (0..names.len() - 1)
            .rev()
            .map(|depth| {
                (
                    namespace_parameter(&names[depth], start, depth),
                    keys[depth].clone(),
                )
            })
            .collect();
        let innermost_parameter = namespace_parameter(&innermost, start, names.len() - 1);
        let body = self.parse_namespace_body(&innermost_parameter, &outer);
        self.declaration_scope = outer_declaration;
        self.namespace_path.truncate(outer_depth);
        let (mut body, instantiated) = body?;
        let span = self.span_from(start);
        if instantiated {
            self.instantiated_namespaces.extend(keys.iter().cloned());
        }

        // A namespace of types alone has no value, and `tsc` emits nothing.
        if !instantiated {
            return Ok(Statement::Empty);
        }

        for depth in (0..names.len()).rev() {
            let name = &names[depth];
            // `A || (A = {})`, or `B = A.B || (A.B = {})` when nested in a
            // dotted name or exported from an enclosing namespace, whose
            // object is its function's parameter.
            let parent = match depth.checked_sub(1) {
                Some(outer) => Some(namespace_parameter(&names[outer], start, outer)),
                None => parent.clone(),
            };
            let slot = match &parent {
                Some(parent) => member(ident(parent), name),
                None => ident(name),
            };
            let object = logical_or(slot.clone(), assign(slot, empty_object()));
            let argument = if parent.is_some() {
                assign(ident(name), object)
            } else {
                object
            };
            let function = Expression::Function(FunctionExpression {
                id: None,
                params: vec![namespace_parameter(name, start, depth)],
                body,
                is_async: false,
                is_generator: false,
                span,
            });
            let call = Expression::Call(CallExpression {
                callee: Box::new(function),
                arguments: vec![argument],
            });
            body = vec![var_declaration(name), expression_statement(call)];
        }
        Ok(Statement::Block(BlockStatement { body }))
    }

    /// The segment of a dotted path, as `Parser::namespace_path` holds,
    /// for a namespace or enum `name` declared here: its name, or, when it
    /// is neither exported nor at the top level, its name and the offset
    /// of the namespace declaration, function body or block around it, as
    /// declarations of the same name merge only within one of those.
    fn declaration_segment(&self, name: &Identifier, exported: bool) -> String {
        declaration_segment_in(self.declaration_scope, &name.name, exported)
    }

    /// The key of the enum `name` declared here (see
    /// [`Parser::declaration_segment`]).
    fn declaration_key(&self, name: &Identifier, exported: bool) -> String {
        declaration_key_in(
            &self.namespace_path,
            self.declaration_scope,
            &name.name,
            exported,
        )
    }

    /// Skips `declare ...` after an `export` in a namespace body, returning
    /// the names it exports, which exist at run time on the namespace
    /// object: those of `declare var a: T, b;`, `declare function f();`,
    /// `declare namespace D {}`, `declare class C {}` and `declare enum E
    /// {}` (also `const enum`).
    fn skip_exported_declare(&mut self) -> Result<Vec<String>, Error> {
        self.skip_declare(true)
    }

    /// Skips `var`, `let` or `const` declarations in an ambient context,
    /// returning their names: a `const` without a type whose value is a
    /// constant one, `declare const x = 1`, is noted, as what the namespace
    /// being parsed exports when `exported`.
    fn skip_declared_variables(&mut self, exported: bool) -> Result<Vec<String>, Error> {
        let is_const = self.check(&TokenKind::Const);
        self.advance();
        let mut names = Vec::new();
        loop {
            let id = self.expect_identifier()?;
            let typed = self.check(&TokenKind::Colon);
            self.skip_optional_type_annotation()?;
            // `declare const x = 1;`: a constant's literal value.
            if self.check(&TokenKind::Equal) {
                self.advance();
                let assertions = self.type_assertions;
                let init = self.parse_assignment()?;
                if is_const && !typed && assertions == self.type_assertions {
                    self.note_constant(&id, &init, exported);
                }
            }
            names.push(id.name);
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }
        self.consume_semicolon()?;
        Ok(names)
    }

    /// Skips `declare ...`, exported from a namespace or not, returning the
    /// names it declares (see [`Parser::skip_exported_declare`]).
    fn skip_declare(&mut self, exported: bool) -> Result<Vec<String>, Error> {
        self.expect(&TokenKind::Declare)?;
        let mut names = Vec::new();
        let is_const =
            self.check(&TokenKind::Const) && self.scanner.peek_token().kind == TokenKind::Enum;
        if is_const {
            self.advance(); // `const` of `const enum`
        }
        match &self.current.kind {
            TokenKind::Var | TokenKind::Let | TokenKind::Const => {
                names.extend(self.skip_declared_variables(exported)?);
                return Ok(names);
            }
            // Types have no value to export.
            TokenKind::Type => {
                self.skip_type_alias()?;
                return Ok(names);
            }
            TokenKind::Interface => {
                self.skip_interface()?;
                return Ok(names);
            }
            TokenKind::Function => {
                self.advance();
                names.push(self.expect_identifier()?.name);
                self.skip_type_parameters()?;
                self.expect(&TokenKind::LeftParen)?;
                // A signature: a rest parameter is fine here.
                self.parse_parameters()?;
                self.expect(&TokenKind::RightParen)?;
                self.skip_return_type()?;
                self.consume_semicolon()?;
                return Ok(names);
            }
            TokenKind::Abstract => {
                self.advance();
                if self.check(&TokenKind::Class) {
                    self.advance();
                    names.push(self.expect_identifier()?.name);
                }
            }
            // `declare enum E { ... }`: no code, but its members' values
            // may be used in other enums'.
            TokenKind::Enum => {
                let mut scanner = self.scanner.clone();
                let name = next_token(&mut scanner)
                    .kind
                    .identifier_name()
                    .map(str::to_owned);
                self.ambient_enum = true;
                self.ambient_const_enum = is_const;
                let result = self.parse_enum_declaration();
                self.ambient_enum = false;
                result?;
                names.extend(name);
                return Ok(names);
            }
            // `declare namespace D { ... }`: no code, but its enums' values
            // may be used in other enums'.
            TokenKind::Namespace => {
                self.advance();
                names.push(self.parse_ambient_namespace(exported)?.0);
                return Ok(names);
            }
            TokenKind::Identifier(word) if word == "module" && self.next_is_name_on_same_line() => {
                self.advance();
                names.push(self.parse_ambient_namespace(exported)?.0);
                return Ok(names);
            }
            TokenKind::Class => {
                self.advance();
                names.push(self.expect_identifier()?.name);
            }
            // `declare module "m" { ... }`, or `declare module "m"` alone,
            // which may end without a `;`.
            TokenKind::Identifier(word)
                if word == "module"
                    && matches!(self.scanner.peek_token().kind, TokenKind::String(_)) =>
            {
                self.advance();
                self.advance();
                if !self.check(&TokenKind::LeftBrace) {
                    self.consume_semicolon()?;
                    return Ok(names);
                }
            }
            _ => {}
        }
        self.skip_declaration_rest()?;
        Ok(names)
    }

    /// TypeScript: reads `A.B { ... }` after `declare namespace`, an
    /// ambient namespace, which emits nothing: its enums are recorded for
    /// other enums' values to use, as members of the namespace (in an
    /// ambient context every member is exported), and the rest is skipped.
    /// Returns the namespace's first name, and whether it declares a value.
    fn parse_ambient_namespace(&mut self, exported: bool) -> Result<(String, bool), Error> {
        let names = self.parse_dotted_name()?;
        let key = self.declaration_key(&names[0], exported);
        self.note_namespace_name(&names[0], key);
        if !self.check(&TokenKind::LeftBrace) {
            self.skip_declaration_rest()?;
            return Ok((names[0].name.clone(), false));
        }
        let outer_depth = self.namespace_path.len();
        let outer_scopes = self.enum_scopes.len();
        let first = self.declaration_segment(&names[0], exported);
        self.namespace_path.push(first);
        let body_start = self.current.span.start;
        for (depth, name) in names.iter().enumerate() {
            if depth > 0 {
                let outer = self.namespace_path.join(".");
                self.namespace_exports
                    .entry(outer)
                    .or_default()
                    .insert(name.name.clone());
                self.namespace_path.push(name.name.clone());
            }
            self.enum_scopes.push(EnumScope {
                namespace: Some(self.namespace_path.join(".")),
                hoisting: Some(body_start),
                ..EnumScope::default()
            });
        }
        let innermost = names.last().expect("a namespace has a name").clone();
        let result = self.parse_ambient_namespace_body(&innermost);
        self.enum_scopes.truncate(outer_scopes);
        let instantiated = result?;
        if instantiated {
            for depth in outer_depth..self.namespace_path.len() {
                let key = self.namespace_path[..=depth].join(".");
                self.instantiated_namespaces.insert(key);
            }
        }
        self.namespace_path.truncate(outer_depth);
        Ok((names[0].name.clone(), instantiated))
    }

    /// The `{ ... }` of an ambient namespace named `name` (see
    /// [`Parser::parse_ambient_namespace`]); whether it declares a value.
    fn parse_ambient_namespace_body(&mut self, name: &Identifier) -> Result<bool, Error> {
        self.guard_stack()?;
        self.expect(&TokenKind::LeftBrace)?;
        let path = self.namespace_path.join(".");
        let mut instantiated = false;
        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            self.interrupt.poll()?;
            let is_export = self.check(&TokenKind::Export);
            if is_export {
                self.advance();
            }
            if self.check(&TokenKind::Declare) {
                self.advance();
            }
            let is_const =
                self.check(&TokenKind::Const) && self.scanner.peek_token().kind == TokenKind::Enum;
            if is_const {
                self.advance();
            }
            match &self.current.kind {
                TokenKind::Enum => {
                    let mut scanner = self.scanner.clone();
                    let enum_name = next_token(&mut scanner)
                        .kind
                        .identifier_name()
                        .map(str::to_owned);
                    self.export_parent = Some(name.clone());
                    self.ambient_enum = true;
                    self.ambient_const_enum = is_const;
                    let result = self.parse_enum_declaration();
                    self.ambient_enum = false;
                    self.export_parent = None;
                    result?;
                    self.namespace_exports
                        .entry(path.clone())
                        .or_default()
                        .extend(enum_name);
                    instantiated = true;
                }
                TokenKind::Namespace => {
                    self.advance();
                    let (inner, has_value) = self.parse_ambient_namespace(true)?;
                    instantiated |= has_value;
                    self.namespace_exports
                        .entry(path.clone())
                        .or_default()
                        .insert(inner);
                }
                TokenKind::Identifier(word)
                    if word == "module" && self.next_is_name_on_same_line() =>
                {
                    self.advance();
                    let (inner, has_value) = self.parse_ambient_namespace(true)?;
                    instantiated |= has_value;
                    self.namespace_exports
                        .entry(path.clone())
                        .or_default()
                        .insert(inner);
                }
                // Its functions and classes are its members.
                TokenKind::Function | TokenKind::Class | TokenKind::Abstract => {
                    let mut scanner = self.scanner.clone();
                    let mut next = next_token(&mut scanner);
                    if self.check(&TokenKind::Abstract) && next.kind == TokenKind::Class {
                        next = next_token(&mut scanner);
                    }
                    let member = next.kind.identifier_name().map(str::to_owned);
                    self.namespace_exports
                        .entry(path.clone())
                        .or_default()
                        .extend(member);
                    instantiated = true;
                    self.skip_ambient_statement()?;
                }
                // Its variables are its members.
                TokenKind::Var | TokenKind::Let | TokenKind::Const => {
                    let variables = self.skip_declared_variables(true)?;
                    self.namespace_exports
                        .entry(path.clone())
                        .or_default()
                        .extend(variables);
                    instantiated = true;
                }
                // An alias it exports, `export import X = A`, is a value.
                TokenKind::Interface | TokenKind::Type | TokenKind::Import => {
                    instantiated |= is_export && self.check(&TokenKind::Import);
                    self.skip_ambient_statement()?;
                }
                _ => {
                    instantiated = true;
                    self.skip_ambient_statement()?;
                }
            }
        }
        self.expect(&TokenKind::RightBrace)?;
        Ok(instantiated)
    }

    /// Skips a statement of an ambient namespace body, one that declares
    /// nothing [`Parser::parse_ambient_namespace_body`] records: to the
    /// `;` that ends it, past the `{ ... }` of a body it has, or to the
    /// next line that starts a declaration, which it may end at without a
    /// `;`.
    fn skip_ambient_statement(&mut self) -> Result<(), Error> {
        self.skip_declaration_tokens(true)
    }
    /// Parses `import X = A.B.C;`, an alias for a namespace member, and
    /// lowers it to `var X = A.B.C;`, guarded so that an alias of what is
    /// only a type, which `tsc` would leave out, is `undefined` rather than
    /// an error (see [`guarded_entity`]). The `import X = require("m")` of
    /// CommonJS modules is not supported, as scripts have no modules.
    fn parse_import_alias(&mut self) -> Result<Statement, Error> {
        let line = self.line_at(self.current.span.start);
        self.expect(&TokenKind::Import)?;
        let id = self.expect_identifier()?;
        self.expect(&TokenKind::Equal)?;
        if self.check_identifier("require")
            && self.scanner.peek_token().kind == TokenKind::LeftParen
        {
            return Err(Error::SyntaxError(
                "import = require() is not supported in scripts".into(),
            ));
        }
        let path = self.parse_dotted_name()?;
        self.consume_semicolon()?;
        self.note_import_alias(&id, &path);
        self.last_import_alias = Some((
            id.name.clone(),
            path.iter().map(|part| part.name.clone()).collect(),
        ));
        let init = guarded_entity(&id, &path);
        Ok(Statement::VariableDeclaration(VariableDeclaration {
            kind: VariableKind::Var,
            declarations: vec![VariableDeclarator {
                id: Pattern::Identifier(id),
                init: Some(init),
            }],
            line,
        }))
    }

    /// Parses a dotted name, `A.B.C`, of at most [`MAX_DOTTED_NAMES`] names.
    fn parse_dotted_name(&mut self) -> Result<Vec<Identifier>, Error> {
        let mut names = vec![self.expect_identifier()?];
        while self.check(&TokenKind::Dot) {
            if names.len() == MAX_DOTTED_NAMES {
                return Err(Error::SyntaxError("dotted name too long".into()));
            }
            self.interrupt.poll()?;
            self.advance();
            names.push(self.expect_identifier()?);
        }
        Ok(names)
    }

    /// Parses the `{ ... }` body of the namespace `name`, whose dotted path
    /// is `self.namespace_path`, and exports its members as `tsc` does: an
    /// exported variable lives only on the namespace object (`export var
    /// x = 1` becomes `name.x = 1`), an exported function is assigned to it
    /// after its declaration, and every reference to an exported variable,
    /// or to a name exported by another declaration of the same namespace,
    /// becomes a property access (see [`ExportQualifier`]).
    ///
    /// `name` is the parameter that holds the namespace object. All the
    /// declarations of the namespace are known up front (see
    /// [`Parser::parse_program`]), so a reference to a name that a later
    /// declaration exports is qualified too.
    ///
    /// `outer` holds, innermost first, the parameter and key of each
    /// namespace a dotted declaration puts this one in, whose exports the
    /// body sees as well.
    ///
    /// Returns the body, and whether it declares an exported variable,
    /// which instantiates the namespace even with no initialiser.
    fn parse_namespace_body(
        &mut self,
        name: &Identifier,
        outer: &[(Identifier, String)],
    ) -> Result<(Vec<Statement>, bool), Error> {
        // The body is a function's: its directive prologue may make it
        // strict, and that ends with it.
        let outer_strict = self.strict;
        let body_start = self.current.span.start;
        // The outer names of `namespace A.B`, outermost first: the body
        // sees what `A` exports.
        for (_, key) in outer.iter().rev() {
            self.enum_scopes.push(EnumScope {
                namespace: Some(key.clone()),
                ..EnumScope::default()
            });
        }
        self.enter_enum_scope(
            Some(self.namespace_path.join(".")),
            Some(body_start),
            (body_start, ScopeKind::Body),
        );
        let result = self.parse_namespace_body_statements(name);
        self.enum_scopes
            .truncate(self.enum_scopes.len() - 1 - outer.len());
        let strict = std::mem::replace(&mut self.strict, outer_strict);
        let (mut body, exported, declared, instantiated) = result?;

        if !self.first_pass {
            let path = self.namespace_path.join(".");
            let mut exports: Vec<&HashSet<String>> = vec![&exported];
            exports.extend(self.known_namespace_exports.get(&path));
            exports.extend(self.namespace_exports.get(&path));
            let outer_exports: Vec<Vec<&HashSet<String>>> = outer
                .iter()
                .map(|(_, key)| {
                    self.known_namespace_exports
                        .get(key)
                        .into_iter()
                        .chain(self.namespace_exports.get(key))
                        .collect()
                })
                .collect();
            let mut qualifier = ExportQualifier::new(
                name,
                &exports,
                self.stack_budget,
                strict,
                &mut self.interrupt,
            );
            for ((parameter, _), exports) in outer.iter().zip(&outer_exports) {
                qualifier.add_outer(parameter, exports);
            }
            qualifier.qualify_body_with_locals(&mut body, &declared)?;
        }
        let path = self.namespace_path.join(".");
        self.namespace_exports
            .entry(path)
            .or_default()
            .extend(exported.into_iter().chain(declared));
        Ok((body, instantiated))
    }

    /// The statements of a namespace body, lowered, the names it exports,
    /// those of them it declares with `export declare` other than
    /// variables, and whether it is instantiated, as `tsc` decides: whether any
    /// statement is other than an interface, a type alias, an `import`
    /// alias it does not export, or a namespace that is not instantiated.
    fn parse_namespace_body_statements(
        &mut self,
        name: &Identifier,
    ) -> Result<NamespaceBody, Error> {
        self.expect(&TokenKind::LeftBrace)?;
        let mut body = Vec::new();
        let mut exported = HashSet::new();
        let mut declared = HashSet::new();
        let mut instantiated = false;
        let mut in_prologue = true;
        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            let is_export = self.check(&TokenKind::Export);
            if is_export {
                in_prologue = false;
                self.advance();
                if self.check(&TokenKind::Declare) && !self.declares_const_enum() {
                    // Like `tsc`, this block refers to what it declares,
                    // other than a variable, by its bare name.
                    let variable = matches!(
                        self.scanner.peek_token().kind,
                        TokenKind::Var | TokenKind::Let | TokenKind::Const
                    );
                    let names = self.skip_exported_declare()?;
                    if variable {
                        exported.extend(names);
                    } else {
                        declared.extend(names);
                    }
                    instantiated = true;
                    continue;
                }
                let binds_through_parent = match &self.current.kind {
                    TokenKind::Namespace | TokenKind::Enum => true,
                    TokenKind::Declare => true,
                    TokenKind::Identifier(word) => word == "module",
                    TokenKind::Const => self.scanner.peek_token().kind == TokenKind::Enum,
                    _ => false,
                };
                if binds_through_parent {
                    self.export_parent = Some(name.clone());
                }
            }
            let type_only = match &self.current.kind {
                TokenKind::Interface | TokenKind::Type => Some(true),
                TokenKind::Import => Some(!is_export),
                TokenKind::Namespace => None,
                TokenKind::Identifier(word) if word == "module" => None,
                _ => Some(false),
            };
            let is_import = self.check(&TokenKind::Import);
            self.last_import_alias = None;
            let statement = self.parse_statement();
            self.export_parent = None;
            let statement = statement?;
            // `export import X = M.E`: a member of every declaration.
            if is_export
                && is_import
                && let Some((alias, target)) = self.last_import_alias.take()
            {
                let key = format!("{}.{alias}", self.namespace_path.join("."));
                // What it names, looked up from where it is declared.
                let target = self.alias_target(target);
                self.namespace_aliases.insert(key, target);
            }
            // A namespace inside is instantiated if it emits anything.
            if !type_only.unwrap_or(matches!(statement, Statement::Empty)) {
                instantiated = true;
            }
            if in_prologue {
                match &statement {
                    Statement::Expression(ExpressionStatement {
                        directive: Some(directive),
                        ..
                    }) => {
                        if directive == "use strict" {
                            self.strict = true;
                        }
                    }
                    _ => in_prologue = false,
                }
            }
            if !is_export {
                body.push(statement);
                continue;
            }
            match statement {
                Statement::VariableDeclaration(declaration) => {
                    for declarator in declaration.declarations {
                        let Pattern::Identifier(id) = declarator.id else {
                            // `export const {a, b} = o`: each name is a
                            // property of the namespace object.
                            for id in declarator.id.bound_names() {
                                exported.insert(id.name.clone());
                            }
                            if let Some(init) = declarator.init {
                                let pattern = qualify_pattern(declarator.id, name);
                                body.push(expression_statement(
                                    Expression::DestructuringAssignment(Box::new(
                                        DestructuringAssignment {
                                            pattern,
                                            value: init,
                                            in_parens: false,
                                        },
                                    )),
                                ));
                            }
                            continue;
                        };
                        // An exported `const` of a constant value.
                        let constant = match self
                            .enum_scopes
                            .last()
                            .and_then(|scope| scope.names.get(&id.name))
                        {
                            Some(Binding::Const(value)) => Some(value.clone()),
                            _ => None,
                        };
                        if let Some(value) = constant {
                            let key = format!("{}.{}", self.namespace_path.join("."), id.name);
                            self.namespace_consts.insert(key, value);
                        }
                        if let Some(init) = declarator.init {
                            let property = member(ident(name), &id);
                            body.push(expression_statement(assign(property, init)));
                        }
                        exported.insert(id.name);
                    }
                }
                Statement::FunctionDeclaration(ref function) => {
                    let id = function.id.clone();
                    body.push(statement);
                    body.push(expression_statement(assign(
                        member(ident(name), &id),
                        ident(&id),
                    )));
                    exported.insert(id.name);
                }
                other => {
                    // An enum or a nested namespace, already bound to
                    // `name` through its parent.
                    exported.extend(exported_names(&other).into_iter().map(|id| id.name));
                    body.push(other);
                }
            }
        }
        self.expect(&TokenKind::RightBrace)?;
        Ok((body, exported, declared, instantiated))
    }

    /// Skip access modifiers: `public`, `private`, `protected`, `readonly`
    fn skip_access_modifiers(&mut self) -> Result<(), Error> {
        if !self.is_typescript_mode() {
            return Ok(());
        }
        // A modifier is one only before the parameter's name; otherwise,
        // as in `function f(readonly: number)`, it is the name.
        while matches!(
            self.current.kind,
            TokenKind::Public
                | TokenKind::Private
                | TokenKind::Protected
                | TokenKind::Readonly
                | TokenKind::Abstract
                | TokenKind::Override
                | TokenKind::Accessor
        ) && self.next_is_name_on_same_line()
        {
            self.advance();
            if self.collecting_parameter_properties {
                // In a constructor, the parameter is a parameter property.
                self.note_parameter_property()?;
            }
        }
        Ok(())
    }

    /// TypeScript: records the parameter property whose name the parser is
    /// at, a constructor parameter with a modifier, which the constructor
    /// assigns to `this`. (A second modifier, `public readonly x`, is
    /// skipped by the caller before the name is recorded again.)
    #[inline(never)]
    fn note_parameter_property(&mut self) -> Result<(), Error> {
        if self.next_is_name_on_same_line() {
            // Another modifier follows: the name comes after it.
            let modifier = matches!(
                self.current.kind,
                TokenKind::Public
                    | TokenKind::Private
                    | TokenKind::Protected
                    | TokenKind::Readonly
                    | TokenKind::Override
            );
            if modifier {
                return Ok(());
            }
        }
        let Some(name) = self.current.kind.identifier_name() else {
            return Err(Error::SyntaxError(
                "A parameter property may not be declared using a binding pattern or \
                 rest parameter"
                    .into(),
            ));
        };
        let name = Identifier {
            name: name.to_owned(),
        };
        self.parameter_properties.push(name);
        Ok(())
    }

    /// Skip `implements` clause in class declaration.
    #[allow(dead_code)]
    fn skip_implements_clause(&mut self) -> Result<(), Error> {
        if !self.is_typescript_mode() {
            return Ok(());
        }
        if self.check(&TokenKind::Implements) {
            self.advance();
            self.skip_type()?;
            while self.check(&TokenKind::Comma) {
                self.advance();
                self.skip_type()?;
            }
        }
        Ok(())
    }

    /// Parses a TypeScript enum declaration (also `const enum`) and lowers
    /// it to JavaScript as `tsc` does:
    ///
    /// ```typescript
    /// enum Color { Red, Green = 4, Blue, Name = "n" }
    /// ```
    /// becomes
    /// ```javascript
    /// var Color = Color || (Color = {});
    /// Color[Color["Red"] = 0] = "Red";
    /// Color[Color["Green"] = 4] = "Green";
    /// Color[Color["Blue"] = Color["Green"] + 1] = "Blue";
    /// Color["Name"] = "n";
    /// ```
    ///
    /// Declarations of one enum merge, through `N.E` when it is exported
    /// from the namespace `N`. A member's value may refer to the enum's
    /// members by name (`B = A * 2`); those references become `Color.A`.
    /// A member without a value follows the previous one, by one.
    fn parse_enum_declaration(&mut self) -> Result<Statement, Error> {
        let ambient = std::mem::take(&mut self.ambient_enum);
        let ambient_const = std::mem::take(&mut self.ambient_const_enum);
        let parent = self.export_parent.take();
        let start = self.current.span.start;
        self.expect(&TokenKind::Enum)?;
        let enum_name = self.expect_identifier()?;
        self.expect(&TokenKind::LeftBrace)?;

        let mut members: Vec<(String, Option<Expression>)> = Vec::new();
        // Whether each member's value has a type assertion, `"a" as any`,
        // which `tsc` does not evaluate.
        let mut asserted_members: Vec<bool> = Vec::new();
        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            let member_name = match &self.current.kind {
                TokenKind::String(name) => {
                    let name = name.clone();
                    self.advance();
                    name
                }
                // `['A']`: a string literal in brackets.
                TokenKind::LeftBracket => {
                    self.advance();
                    let TokenKind::String(name) = &self.current.kind else {
                        return Err(Error::SyntaxError(
                            "An enum member's computed name must be a string literal".into(),
                        ));
                    };
                    let name = name.clone();
                    self.advance();
                    self.expect(&TokenKind::RightBracket)?;
                    name
                }
                _ => self.expect_identifier_name()?.name,
            };
            let assertions = self.type_assertions;
            let value = if self.check(&TokenKind::Equal) {
                self.advance();
                Some(self.with_in_allowed(true, Self::parse_assignment)?)
            } else {
                None
            };
            asserted_members.push(assertions != self.type_assertions);
            members.push((member_name, value));
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }
        self.expect(&TokenKind::RightBrace)?;

        // Members of earlier declarations of the enum may be referred to as
        // well: they share the object.
        let key = self.declaration_key(&enum_name, parent.is_some());
        if let Some(scope) = self.enum_scopes.last_mut() {
            scope
                .names
                .insert(enum_name.name.clone(), Binding::Entity(Some(key.clone())));
        }
        // A value may name another enum, which a declaration further on
        // may hide: the second pass sees them all.
        if members.iter().any(|(_, value)| {
            value
                .as_ref()
                .is_some_and(|value| !matches!(value, Expression::Literal(_)))
        }) {
            self.needs_second_pass = true;
        }
        let first_declaration = !self.enum_members.contains_key(&key);
        let mut names = self.enum_members.remove(&key).unwrap_or_default();
        names.extend(members.iter().map(|(name, _)| name.clone()));
        let mut values = self.enum_values.remove(&key).unwrap_or_default();
        // An enum declared in a block is the block's own: it is held in a
        // variable of its own, to which the block's references are renamed.
        let in_block = self
            .enum_scopes
            .last()
            .is_some_and(|scope| scope.hoisting.is_none());
        let variable = if in_block && !ambient {
            let variable = block_enum_variable(&enum_name, &key);
            if let Some(scope) = self.enum_scopes.last_mut() {
                scope
                    .renamed
                    .entry(enum_name.name.clone())
                    .or_insert_with(|| variable.clone());
            }
            variable
        } else {
            enum_name.clone()
        };
        let object = enum_parameter(&enum_name, start);
        let sets = [&names];
        let enum_scopes = &self.enum_scopes;
        let enum_values = &self.enum_values;
        let enum_members = &self.enum_members;
        let namespace_members = NamespaceMembers {
            exports: [&self.known_namespace_exports, &self.namespace_exports],
            aliases: [&self.known_namespace_aliases, &self.namespace_aliases],
            enums: &self.known_enum_values,
            instantiated: [
                &self.known_instantiated_namespaces,
                &self.instantiated_namespaces,
            ],
        };
        let none = HashMap::new();
        let known_consts = if self.in_deferred_code() {
            &self.known_namespace_consts
        } else {
            &none
        };
        let namespace_consts = [known_consts, &self.namespace_consts];
        let limits = ConstLimits {
            stack_budget: self.stack_budget,
            string_bytes: &self.constant_string_bytes,
        };
        let others = |path: &[&str], member: &str, dotted: bool| {
            other_constant(
                enum_scopes,
                enum_values,
                enum_members,
                namespace_consts,
                &namespace_members,
                (path, member, dotted),
            )
        };
        let mut qualifier = ExportQualifier::new(
            &object,
            &sets,
            self.stack_budget,
            self.strict,
            &mut self.interrupt,
        );
        let entry = |name: &str| {
            Expression::Member(MemberExpression {
                object: Box::new(ident(&object)),
                property: MemberProperty::Expression(Box::new(Expression::Literal(
                    Literal::String(name.to_owned()),
                ))),
                computed: true,
            })
        };
        let mut body = Vec::new();
        // The previous member: its name, and its value when a number known
        // here.
        let mut previous: Option<(String, Option<f64>)> = None;
        // Whether the previous member is a string constant, after which a
        // member needs a value of its own.
        let mut previous_string = false;
        for ((name, value), asserted) in members.into_iter().zip(asserted_members) {
            let (value, constant) = match value {
                Some(mut value) => {
                    qualifier.qualify_expression(&mut value)?;
                    let own = [object.name.as_str(), enum_name.name.as_str()];
                    let folded = if asserted {
                        None
                    } else {
                        evaluate_constant(&value, &own, &values, &others, &limits)
                    };
                    match folded {
                        // `tsc` writes a constant's value in place.
                        Some(constant) => (constant.expression(), Some(constant)),
                        None => (value, None),
                    }
                }
                // In an ambient enum, a member without a value has one
                // that is not known.
                None if ambient && !ambient_const => {
                    (Expression::Literal(Literal::Number(0.0)), None)
                }
                None if previous_string => {
                    return Err(Error::SyntaxError(format!(
                        "Enum member '{name}' must have an initializer: the member before it is a string"
                    )));
                }
                None => match &previous {
                    None => (
                        Expression::Literal(Literal::Number(0.0)),
                        Some(ConstValue::Number(0.0)),
                    ),
                    Some((_, Some(n))) => (
                        Expression::Literal(Literal::Number(n + 1.0)),
                        Some(ConstValue::Number(n + 1.0)),
                    ),
                    Some((previous, None)) => (
                        Expression::Binary(BinaryExpression {
                            operator: BinaryOperator::Add,
                            left: Box::new(entry(previous)),
                            right: Box::new(Expression::Literal(Literal::Number(1.0))),
                        }),
                        None,
                    ),
                },
            };
            // `tsc` writes a constant -0 as `0`.
            let (value, constant) = match constant {
                Some(ConstValue::Number(n)) if n == 0.0 && n.is_sign_negative() => (
                    Expression::Literal(Literal::Number(0.0)),
                    Some(ConstValue::Number(0.0)),
                ),
                other => (value, other),
            };
            let number = match &constant {
                Some(ConstValue::Number(n)) => Some(*n),
                _ => None,
            };
            previous_string = matches!(constant, Some(ConstValue::String(_)));
            if let Some(ConstValue::String(_)) = constant {
                // A string member has no reverse mapping.
                body.push(expression_statement(assign(entry(&name), value)));
            } else {
                // `E[E["name"] = value] = "name"`
                let forward = assign(entry(&name), value);
                let reverse = Expression::Member(MemberExpression {
                    object: Box::new(ident(&object)),
                    property: MemberProperty::Expression(Box::new(forward)),
                    computed: true,
                });
                body.push(expression_statement(assign(
                    reverse,
                    Expression::Literal(Literal::String(name.clone())),
                )));
            }
            match constant {
                Some(constant) => {
                    values.insert(name.clone(), constant);
                }
                None => {
                    values.remove(&name);
                }
            }
            previous = Some((name, number));
        }
        drop(qualifier);
        self.enum_values.insert(key.clone(), values);
        self.enum_members.insert(key, names);
        if ambient {
            return Ok(Statement::Empty);
        }

        // `var E; (function (E) { ... })(E || (E = {}));`, or with
        // `E = N.E || (N.E = {})` when exported from the namespace `N`, so
        // declarations of `E` merge. The function's parameter has a name
        // source code cannot spell (see [`enum_parameter`]).
        let slot = match &parent {
            Some(parent) => member(ident(parent), &enum_name),
            None => ident(&variable),
        };
        let argument = if in_block && first_declaration {
            // A new object each time the block runs, as `tsc`'s `let`.
            assign(slot, empty_object())
        } else {
            logical_or(slot.clone(), assign(slot, empty_object()))
        };
        let argument = if parent.is_some() {
            assign(ident(&enum_name), argument)
        } else {
            argument
        };
        let function = Expression::Function(FunctionExpression {
            id: None,
            params: vec![object],
            body,
            is_async: false,
            is_generator: false,
            span: self.span_from(start),
        });
        let call = Expression::Call(CallExpression {
            callee: Box::new(function),
            arguments: vec![argument],
        });
        Ok(Statement::Block(BlockStatement {
            body: vec![var_declaration(&variable), expression_statement(call)],
        }))
    }
}

/// [`Parser::declaration_segment`] for `name`, declared in `scope`.
fn declaration_segment_in(scope: Option<usize>, name: &str, exported: bool) -> String {
    match scope {
        Some(enclosing) if !exported => format!("{name}#{enclosing}"),
        _ => name.to_owned(),
    }
}

/// [`Parser::declaration_key`] for `name`, declared in `scope` inside the
/// namespaces `path`.
fn declaration_key_in(path: &[String], scope: Option<usize>, name: &str, exported: bool) -> String {
    let mut key = path.join(".");
    if !key.is_empty() {
        key.push('.');
    }
    key.push_str(&declaration_segment_in(scope, name, exported));
    key
}

/// The constant value of an enum member.
#[derive(Debug, Clone, PartialEq)]
enum ConstValue {
    Number(f64),
    /// Shared, so that a value is not copied each time it is used.
    String(Arc<str>),
}

impl ConstValue {
    /// The literal that has this value.
    fn expression(&self) -> Expression {
        match self {
            // A negative number is written `-n`, as the parser reads it.
            ConstValue::Number(n) if n.is_sign_negative() && *n != 0.0 => {
                Expression::Unary(UnaryExpression {
                    operator: UnaryOperator::Minus,
                    argument: Box::new(Expression::Literal(Literal::Number(-n))),
                })
            }
            ConstValue::Number(n) => Expression::Literal(Literal::Number(*n)),
            ConstValue::String(text) => Expression::Literal(Literal::String(text.to_string())),
        }
    }
}

/// What a name declares, for [`resolve_entity`].
#[derive(Debug, Clone, PartialEq)]
enum Binding {
    /// A parameter, variable or function: a value only.
    Value,
    /// A `const` without a type, whose value is a constant one: a value,
    /// which an enum member's value may use as `tsc` does.
    Const(ConstValue),
    /// An enum or a namespace, by its key; `None` before its declaration.
    Entity(Option<String>),
    /// `import name = A.B`: what the dotted name stands for.
    Alias(Vec<String>),
}

/// A namespace body's statements, lowered; the names it exports; those of
/// them it declares with `export declare` other than variables; and
/// whether it is instantiated.
type NamespaceBody = (Vec<Statement>, HashSet<String>, HashSet<String>, bool);

/// The value of a member of another enum: by the enum's dotted name, the
/// member, and whether the member is named with a dot (see
/// [`resolve_entity`]).
type OtherEnums<'a> = dyn Fn(&[&str], &str, bool) -> Option<ConstValue> + 'a;

/// What the namespaces export, as [`resolve_entity`] looks it up: the
/// names, by namespace key, and the import aliases, by their keys, each
/// with the key of what it names, found where it is declared; each as the
/// first pass found them and as found so far; and the keys of the enums
/// the first pass found.
struct NamespaceMembers<'a> {
    exports: [&'a HashMap<String, HashSet<String>>; 2],
    aliases: [&'a HashMap<String, AliasTarget>; 2],
    enums: &'a HashMap<String, HashMap<String, ConstValue>>,
    /// The keys of the namespaces that emit code, as the first pass found
    /// them and as found so far.
    instantiated: [&'a HashSet<String>; 2],
}

impl NamespaceMembers<'_> {
    /// The import alias `key` (`N.X`) names, as found so far, or else as
    /// the first pass found it.
    /// Whether `key` is that of a namespace with no value, of types alone,
    /// which a name looked up as a value, as `E` in `E["A"]`, passes over.
    fn is_types_only(
        &self,
        key: &str,
        values: &HashMap<String, HashMap<String, ConstValue>>,
    ) -> bool {
        !values.contains_key(key)
            && !self.enums.contains_key(key)
            && !self.instantiated.iter().any(|keys| keys.contains(key))
    }

    fn alias(&self, key: &str) -> Option<&AliasTarget> {
        let [known, current] = self.aliases;
        current.get(key).or_else(|| known.get(key))
    }
}

/// What an exported import alias names: the dotted name `path`, looked up
/// from where the alias is declared by `steps`, innermost first; and as a
/// global name if none finds it.
#[derive(Debug, Clone)]
struct AliasTarget {
    path: Vec<String>,
    steps: Vec<AliasStep>,
}

/// A step of looking up the first name of an [`AliasTarget`].
#[derive(Debug, Clone)]
enum AliasStep {
    /// A scope around the alias declares it: the key of the enum or
    /// namespace it is, if it is one.
    Found(Option<String>),
    /// The members of the namespace with this key, as known when the alias
    /// is used.
    Namespace(String),
}

/// The key of `base.rest`, `base` being the key of an enum or namespace:
/// a part that is an import alias a namespace exports stands for what it
/// names, following at most `hops` more aliases in all.
fn extend_key(
    mut key: String,
    rest: &[&str],
    values: &HashMap<String, HashMap<String, ConstValue>>,
    members: &NamespaceMembers<'_>,
    hops: &mut usize,
) -> Option<String> {
    for (index, part) in rest.iter().enumerate() {
        key.push('.');
        key.push_str(part);
        if values.contains_key(&key) || members.enums.contains_key(&key) {
            continue;
        }
        if let Some(alias) = members.alias(&key) {
            return resolve_alias_target(alias, values, members, &rest[index + 1..], hops);
        }
    }
    Some(key)
}

/// The key of what `target.rest` names (see [`AliasTarget`]), following at
/// most `hops` more aliases in all.
fn resolve_alias_target(
    target: &AliasTarget,
    values: &HashMap<String, HashMap<String, ConstValue>>,
    members: &NamespaceMembers<'_>,
    rest: &[&str],
    hops: &mut usize,
) -> Option<String> {
    *hops = hops.checked_sub(1)?;
    let (first, more) = target.path.split_first()?;
    let mut base = None;
    for step in &target.steps {
        match step {
            AliasStep::Found(key) => {
                base = Some(key.clone()?);
                break;
            }
            AliasStep::Namespace(namespace) => {
                let key = format!("{namespace}.{first}");
                if values.contains_key(&key) || members.enums.contains_key(&key) {
                    base = Some(key);
                    break;
                }
                if let Some(alias) = members.alias(&key) {
                    base = Some(resolve_alias_target(alias, values, members, &[], hops)?);
                    break;
                }
                if members
                    .exports
                    .iter()
                    .any(|exports| exports.contains_key(&key))
                {
                    base = Some(key);
                    break;
                }
            }
        }
    }
    let parts: Vec<&str> = more
        .iter()
        .map(String::as_str)
        .chain(rest.iter().copied())
        .collect();
    extend_key(
        base.unwrap_or_else(|| first.clone()),
        &parts,
        values,
        members,
        hops,
    )
}

/// The most import aliases [`resolve_entity`] follows in all to resolve one
/// name, so that it takes linear time however aliases name one another.
const MAX_ALIAS_HOPS: usize = 64;

/// A scope, for [`resolve_entity`]: the names it declares; and, for a
/// namespace body, the namespace's key, under which its exported enums
/// are found.
#[derive(Default)]
struct EnumScope {
    names: HashMap<String, Binding>,
    namespace: Option<String>,
    /// For the scope of a function, namespace body or program, which `var`
    /// and function declarations go to, its key in
    /// [`Parser::hoisted_names`]; `None` for a block.
    hoisting: Option<usize>,
    /// The scope's key in [`Parser::lexical_names`]; `None` for the outer
    /// names of a namespace.
    lexical: Option<ScopeKey>,
    /// For a block, the enums declared in it, each with the variable that
    /// holds it in place of its name (see [`block_enum_variable`]).
    renamed: HashMap<String, Identifier>,
}

/// Whether a token may name a binding: an identifier, or a TypeScript
/// keyword, which is one only in some places, but not a reserved word.
fn is_binding_name(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Identifier(_)) || kind.is_typescript_keyword()
}

/// The most binding patterns [`skip_binding_pattern`] reads nested.
const MAX_PATTERN_DEPTH: usize = 256;

/// Reads, ahead with `scanner`, a binding pattern, `{ a, b: [c] = 1 }` or
/// `[a, , ...b]`, from `open`, its `{` or `[`, as `tsc`'s lookahead does:
/// the token after it, or `None` if it is not one, as an object or tuple
/// type such as `{ a?: T }` or `[a: T]` is not.
fn skip_binding_pattern(scanner: &mut Scanner, open: &Token, depth: usize) -> Option<Token> {
    if depth > MAX_PATTERN_DEPTH {
        return None;
    }
    let object = open.kind == TokenKind::LeftBrace;
    let close = if object {
        TokenKind::RightBrace
    } else {
        TokenKind::RightBracket
    };
    loop {
        let mut token = next_token(scanner);
        if token.kind == close {
            return Some(next_token(scanner));
        }
        if !object && token.kind == TokenKind::Comma {
            continue; // a hole
        }
        if token.kind == TokenKind::Ellipsis {
            let element = next_token(scanner);
            token = skip_binding_element(scanner, &element, depth)?;
        } else if object {
            // A property's name, then its binding, or the name alone.
            let shorthand = is_binding_name(&token.kind);
            match token.kind {
                TokenKind::String(_) | TokenKind::Number(_) => {}
                TokenKind::LeftBracket => {
                    // A computed name, an expression: `[k: T]` is not one.
                    skip_balanced(scanner, true)?;
                }
                ref kind if kind.identifier_name().is_some() => {}
                _ => return None,
            }
            token = next_token(scanner);
            if token.kind == TokenKind::Colon {
                let element = next_token(scanner);
                token = skip_binding_element(scanner, &element, depth)?;
            } else if !shorthand {
                return None;
            }
        } else {
            token = skip_binding_element(scanner, &token, depth)?;
        }
        if token.kind == TokenKind::Equal {
            token = skip_balanced(scanner, false)?;
        }
        match token.kind {
            TokenKind::Comma => {}
            ref kind if *kind == close => return Some(next_token(scanner)),
            _ => return None,
        }
    }
}

/// Reads ahead a binding, a name or a pattern, from `token`: the token
/// after it.
fn skip_binding_element(scanner: &mut Scanner, token: &Token, depth: usize) -> Option<Token> {
    match token.kind {
        TokenKind::LeftBrace | TokenKind::LeftBracket => {
            skip_binding_pattern(scanner, token, depth + 1)
        }
        ref kind if is_binding_name(kind) => Some(next_token(scanner)),
        _ => None,
    }
}

/// Reads ahead past tokens to a `,`, `}`, `]` or `)` outside the brackets
/// among them: an initializer, whose end it returns; or, `in_brackets`,
/// the rest of a computed name to its `]`, returning that, and `None` if
/// it is no expression: a `:` outside any bracket and any `? :` in it, or
/// two operands with nothing between, as in `[K in keyof T]`.
fn skip_balanced(scanner: &mut Scanner, in_brackets: bool) -> Option<Token> {
    let mut depth = 0usize;
    // The `?`s of conditional expressions outside any bracket, each
    // waiting for its `:`.
    let mut conditionals = 0usize;
    let mut after_operand = false;
    loop {
        let token = next_token(scanner);
        // `as` and `satisfies` after an operand are operators.
        let assertion = after_operand && matches!(token.kind, TokenKind::As | TokenKind::Satisfies);
        let operand = !assertion
            && (matches!(
                token.kind,
                TokenKind::This | TokenKind::String(_) | TokenKind::Number(_)
            ) || is_binding_name(&token.kind));
        if in_brackets && operand && after_operand {
            return None;
        }
        after_operand = operand
            || matches!(
                token.kind,
                TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace
            );
        match token.kind {
            TokenKind::Eof => return None,
            TokenKind::LeftBrace | TokenKind::LeftBracket | TokenKind::LeftParen => depth += 1,
            TokenKind::RightBrace | TokenKind::RightBracket | TokenKind::RightParen
                if depth > 0 =>
            {
                depth -= 1;
            }
            TokenKind::RightBracket if in_brackets => return Some(token),
            TokenKind::Question if in_brackets && depth == 0 => conditionals += 1,
            TokenKind::Colon if in_brackets && depth == 0 => {
                conditionals = conditionals.checked_sub(1)?;
            }
            TokenKind::Comma
            | TokenKind::RightBrace
            | TokenKind::RightBracket
            | TokenKind::RightParen
                if !in_brackets && depth == 0 =>
            {
                return Some(token);
            }
            _ => {}
        }
    }
}

/// The key of a scope in [`Parser::lexical_names`]: the offset at which it
/// starts, and its kind, as a `for` statement or `switch` may start where
/// the block or body around it does.
type ScopeKey = (usize, ScopeKind);

/// The kind of a scope (see [`ScopeKey`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ScopeKind {
    /// A function or namespace body, an arrow function's expression body,
    /// or the program.
    Body,
    Block,
    For,
    Switch,
}

/// The key of the enum or namespace that the dotted name `path` refers to
/// from the innermost of `scopes`, if it is one, as `tsc` 5
/// resolves it in an enum member's value. In `E.A` (`dotted`), `E` names
/// a namespace or an enum, and a parameter or variable `E` does not hide
/// an outer enum; in `E["A"]` it names a value, and any declaration of
/// `E` but an enum hides it.
///
/// In a namespace body, a name exported by any declaration of the
/// namespace (`members`) is a member of it: a namespace or an enum, in
/// `E.A`, or any value, in `E["A"]`, hides an outer enum, and an import
/// alias stands for what it names.
/// The value of `path.member`, a member of another enum or a `const` a
/// namespace exports, or of the name `member` alone when `path` is empty;
/// `dotted` as for [`resolve_entity`]. A member of an enum not declared
/// yet in this pass, as in a function that runs after it is, has the
/// value the first pass found; so has a `const` (`consts`: as the first
/// pass found them, and as found so far).
fn other_constant(
    scopes: &[EnumScope],
    values: &HashMap<String, HashMap<String, ConstValue>>,
    enum_members: &HashMap<String, HashSet<String>>,
    consts: [&HashMap<String, ConstValue>; 2],
    members: &NamespaceMembers<'_>,
    (path, member, dotted): (&[&str], &str, bool),
) -> Option<ConstValue> {
    let mut hops = MAX_ALIAS_HOPS;
    if path.is_empty() {
        return resolve_const(scopes, values, consts, members, member, &mut hops);
    }
    let key = resolve_entity_through_aliases(scopes, values, members, path, dotted, &mut hops)?;
    let declared = enum_members
        .get(&key)
        .is_some_and(|names| names.contains(member));
    let enum_values = if declared { values } else { members.enums };
    if let Some(value) = enum_values.get(&key).and_then(|values| values.get(member)) {
        return Some(value.clone());
    }
    // `N.x`, a `const` the namespace `N` exports, which may merge with an
    // enum of the same name.
    if dotted {
        return namespace_const(consts, &key, member);
    }
    None
}

/// The constant value of `member`, a `const` the namespace `key` exports.
fn namespace_const(
    consts: [&HashMap<String, ConstValue>; 2],
    key: &str,
    member: &str,
) -> Option<ConstValue> {
    let [known, current] = consts;
    let key = format!("{key}.{member}");
    current.get(&key).or_else(|| known.get(&key)).cloned()
}

/// The constant value of the name `name`, a `const` declared in a scope
/// around, or exported by a namespace the scopes are in, or one an import
/// alias names (`import q = N.p`); following at most `hops` aliases.
fn resolve_const(
    scopes: &[EnumScope],
    values: &HashMap<String, HashMap<String, ConstValue>>,
    consts: [&HashMap<String, ConstValue>; 2],
    members: &NamespaceMembers<'_>,
    name: &str,
    hops: &mut usize,
) -> Option<ConstValue> {
    for (depth, scope) in scopes.iter().enumerate().rev() {
        match scope.names.get(name) {
            Some(Binding::Const(value)) => return Some(value.clone()),
            // A namespace of types alone is no value.
            Some(Binding::Entity(Some(key))) if members.is_types_only(key, values) => {}
            Some(Binding::Alias(target)) => {
                let (member, path) = target.split_last()?;
                if path.is_empty() {
                    return None;
                }
                *hops = hops.checked_sub(1)?;
                let path: Vec<&str> = path.iter().map(String::as_str).collect();
                let key = resolve_entity_through_aliases(
                    &scopes[..=depth],
                    values,
                    members,
                    &path,
                    true,
                    hops,
                )?;
                return namespace_const(consts, &key, member);
            }
            Some(_) => return None,
            None => {}
        }
        if let Some(namespace) = &scope.namespace {
            if let Some(value) = namespace_const(consts, namespace, name) {
                return Some(value);
            }
            // `export import q = N.p` in another declaration.
            if let Some(target) = members.alias(&format!("{namespace}.{name}")) {
                let (member, path) = target.path.split_last()?;
                if path.is_empty() {
                    return None;
                }
                let target = AliasTarget {
                    path: path.to_vec(),
                    steps: target.steps.clone(),
                };
                let key = resolve_alias_target(&target, values, members, &[], hops)?;
                return namespace_const(consts, &key, member);
            }
            let exported = members.exports.iter().any(|exports| {
                exports
                    .get(namespace)
                    .is_some_and(|names| names.contains(name))
            });
            if exported {
                return None;
            }
        }
    }
    None
}

fn resolve_entity(
    scopes: &[EnumScope],
    values: &HashMap<String, HashMap<String, ConstValue>>,
    members: &NamespaceMembers<'_>,
    path: &[&str],
    dotted: bool,
) -> Option<String> {
    let mut budget = MAX_ALIAS_HOPS;
    resolve_entity_through_aliases(scopes, values, members, path, dotted, &mut budget)
}

fn resolve_entity_through_aliases(
    scopes: &[EnumScope],
    values: &HashMap<String, HashMap<String, ConstValue>>,
    members: &NamespaceMembers<'_>,
    path: &[&str],
    dotted: bool,
    hops: &mut usize,
) -> Option<String> {
    let (first, rest) = path.split_first()?;
    for (depth, scope) in scopes.iter().enumerate().rev() {
        match scope.names.get(*first) {
            Some(Binding::Value | Binding::Const(_)) if dotted => {}
            Some(Binding::Value | Binding::Const(_)) => return None,
            Some(Binding::Entity(Some(key))) if !dotted && members.is_types_only(key, values) => {}
            Some(Binding::Entity(key)) => {
                return extend_key(key.clone()?, rest, values, members, hops);
            }
            Some(Binding::Alias(target)) => {
                // An alias in scope is declared in one of these scopes.
                *hops = hops.checked_sub(1)?;
                let mut full: Vec<&str> = target.iter().map(String::as_str).collect();
                full.extend_from_slice(rest);
                return resolve_entity_through_aliases(
                    &scopes[..=depth],
                    values,
                    members,
                    &full,
                    true,
                    hops,
                );
            }
            None => {}
        }
        if let Some(namespace) = &scope.namespace {
            let key = format!("{namespace}.{first}");
            if values.contains_key(&key) || members.enums.contains_key(&key) {
                return extend_key(key, rest, values, members, hops);
            }
            // An import alias another declaration of the namespace exports:
            // what it names is looked up from where it is declared.
            if let Some(target) = members.alias(&key) {
                return resolve_alias_target(target, values, members, rest, hops);
            }
            let exports = &members.exports;
            let hidden = if dotted {
                // A namespace of that name.
                exports.iter().any(|exports| exports.contains_key(&key))
            } else {
                exports.iter().any(|exports| {
                    exports
                        .get(namespace)
                        .is_some_and(|names| names.contains(*first))
                }) && !(exports.iter().any(|exports| exports.contains_key(&key))
                    && members.is_types_only(&key, values))
            };
            if hidden {
                return extend_key(key, rest, values, members, hops);
            }
        }
    }
    extend_key((*first).to_owned(), rest, values, members, hops)
}

/// The value of the enum member value `value` when it is a constant
/// expression, as `tsc` evaluates them: number and string literals, the
/// unary `+`, `-` and `~`, the arithmetic, shift and bitwise operators,
/// `+` with a string, and members of this enum (named `own`, whose
/// members' values so far are `values`) or of other enums (whose members'
/// values `others` gives by the enum's dotted name and the member).
fn evaluate_constant(
    value: &Expression,
    own: &[&str],
    values: &HashMap<String, ConstValue>,
    others: &OtherEnums<'_>,
    limits: &ConstLimits<'_>,
) -> Option<ConstValue> {
    // Too deep to evaluate here: not a constant, and the code that is
    // left reports the depth.
    if stack_budget::exceeds(limits.stack_budget) {
        return None;
    }
    let evaluate =
        |expression: &Expression| evaluate_constant(expression, own, values, others, limits);
    match value {
        Expression::Literal(Literal::Number(n)) => Some(ConstValue::Number(*n)),
        Expression::Literal(Literal::String(text)) => {
            Some(ConstValue::String(text.as_str().into()))
        }
        Expression::Unary(UnaryExpression { operator, argument }) => {
            let ConstValue::Number(n) = evaluate(argument)? else {
                return None;
            };
            match operator {
                UnaryOperator::Minus => Some(ConstValue::Number(-n)),
                UnaryOperator::Plus => Some(ConstValue::Number(n)),
                UnaryOperator::BitwiseNot => Some(ConstValue::Number(f64::from(!to_int32(n)))),
                _ => None,
            }
        }
        Expression::Binary(BinaryExpression {
            operator,
            left,
            right,
        }) => {
            let (left, right) = (evaluate(left)?, evaluate(right)?);
            match (operator, left, right) {
                (BinaryOperator::Add, a @ ConstValue::String(_), b)
                | (BinaryOperator::Add, a, b @ ConstValue::String(_)) => limits.concatenate(&a, &b),
                (operator, ConstValue::Number(a), ConstValue::Number(b)) => {
                    numeric_operation(operator, a, b).map(ConstValue::Number)
                }
                _ => None,
            }
        }
        Expression::Member(_) => {
            let (path, member, dotted) = enum_reference(value)?;
            if let [name] = path.as_slice()
                && own.contains(name)
            {
                return values.get(member).cloned();
            }
            others(&path, member, dotted)
        }
        // A `const` of a constant value.
        Expression::Identifier(id) => others(&[], &id.name, false),
        _ => None,
    }
}

/// The longest string constant folded, in bytes.
const MAX_CONSTANT_STRING: usize = 1 << 20;

/// The bytes of string constants a parse may build, in all.
const CONSTANT_STRING_BUDGET: usize = 16 << 20;

/// What evaluating constants may use: the parser's stack budget, and the
/// bytes left of [`CONSTANT_STRING_BUDGET`]; past either, a value is not
/// folded, as source code that builds strings without bound, or nests
/// too deep, would otherwise exhaust memory or the stack.
struct ConstLimits<'a> {
    stack_budget: usize,
    string_bytes: &'a Cell<usize>,
}

impl ConstLimits<'_> {
    /// `a + b`, within the limits, measured before anything is copied.
    fn concatenate(&self, a: &ConstValue, b: &ConstValue) -> Option<ConstValue> {
        let length = a.text_length() + b.text_length();
        let left = self.string_bytes.get();
        if length > MAX_CONSTANT_STRING || length > left {
            return None;
        }
        self.string_bytes.set(left - length);
        Some(ConstValue::String(
            format!("{}{}", a.to_text(), b.to_text()).into(),
        ))
    }
}

impl ConstValue {
    /// The length of [`ConstValue::to_text`], in bytes.
    fn text_length(&self) -> usize {
        match self {
            ConstValue::Number(_) => self.to_text().len(),
            ConstValue::String(text) => text.len(),
        }
    }

    /// The value as a string, as JavaScript's `+` makes it.
    fn to_text(&self) -> String {
        match self {
            ConstValue::Number(n) => crate::machine::convert::number_to_string(*n),
            ConstValue::String(text) => text.to_string(),
        }
    }
}

/// `E.A`, `E["A"]` or `N.E.A`, as the dotted name of the enum, the
/// member, and whether the member is named with a dot.
fn enum_reference(expression: &Expression) -> Option<(Vec<&str>, &str, bool)> {
    let Expression::Member(MemberExpression {
        object,
        property,
        computed,
    }) = expression
    else {
        return None;
    };
    let member = match (property, computed) {
        (MemberProperty::Identifier(id), false) => id.name.as_str(),
        (MemberProperty::Expression(key), true) => match &**key {
            Expression::Literal(Literal::String(text)) => text.as_str(),
            _ => return None,
        },
        _ => return None,
    };
    let mut path = Vec::new();
    let mut object = &**object;
    loop {
        match object {
            Expression::Identifier(id) => {
                path.push(id.name.as_str());
                break;
            }
            Expression::Member(MemberExpression {
                object: inner,
                property: MemberProperty::Identifier(id),
                computed: false,
            }) => {
                path.push(id.name.as_str());
                object = inner;
            }
            _ => return None,
        }
    }
    path.reverse();
    Some((path, member, !computed))
}

/// `a operator b` for two numbers, as JavaScript computes it, for the
/// operators a constant enum member value may use.
fn numeric_operation(operator: &BinaryOperator, a: f64, b: f64) -> Option<f64> {
    let shift = (to_int32(b) as u32) & 31;
    Some(match operator {
        BinaryOperator::Add => a + b,
        BinaryOperator::Subtract => a - b,
        BinaryOperator::Multiply => a * b,
        BinaryOperator::Divide => a / b,
        BinaryOperator::Modulo => a % b,
        BinaryOperator::LeftShift => f64::from(to_int32(a).wrapping_shl(shift)),
        BinaryOperator::RightShift => f64::from(to_int32(a) >> shift),
        BinaryOperator::UnsignedRightShift => f64::from((to_int32(a) as u32) >> shift),
        BinaryOperator::BitwiseAnd => f64::from(to_int32(a) & to_int32(b)),
        BinaryOperator::BitwiseOr => f64::from(to_int32(a) | to_int32(b)),
        BinaryOperator::BitwiseXor => f64::from(to_int32(a) ^ to_int32(b)),
        _ => return None,
    })
}

/// ToInt32 (ES5 9.5).
fn to_int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let modulo = n.trunc().rem_euclid(4_294_967_296.0);
    modulo as u32 as i32
}

/// The names an exported namespace member declares: its variables, its
/// function, or the object an enum or nested namespace was lowered to.
fn exported_names(statement: &Statement) -> Vec<Identifier> {
    match statement {
        Statement::VariableDeclaration(declaration) => declaration
            .declarations
            .iter()
            .flat_map(|declarator| declarator.id.bound_names().into_iter().cloned())
            .collect(),
        Statement::FunctionDeclaration(function) => vec![function.id.clone()],
        // An enum or a namespace becomes a block that starts with its `var`.
        Statement::Block(block) => match block.body.first() {
            Some(first @ Statement::VariableDeclaration(_)) => exported_names(first),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// The parameters of an arrow function, read as the parenthesised
/// expression `expr`; one of its elements was in parentheses of its own
/// when `parenthesized`.
#[inline(never)]
fn parenthesized_arrow_parameters(
    expr: Expression,
    parenthesized: bool,
) -> Result<FunctionParts, Error> {
    if parenthesized {
        // `((a)) => a` and `((a) = 1) => a`: a parameter is not an
        // expression, and may not be parenthesised.
        return Err(Error::SyntaxError(
            "Invalid arrow function parameters".into(),
        ));
    }
    arrow_parameters(expr)
}

/// Whether an object literal property named `key` is `__proto__` for
/// B.3.1: an identifier or string literal key, not a computed one.
fn is_proto_key(key: &PropertyKey) -> bool {
    match key {
        PropertyKey::Identifier(id) => id.name == "__proto__",
        PropertyKey::Literal(Literal::String(s)) => s == "__proto__",
        _ => false,
    }
}

/// The hidden name of the slot of destructuring parameter `index` (see
/// [`ParameterPattern`]): no identifier starts with `#`.
fn hidden_parameter(index: usize) -> Identifier {
    Identifier {
        name: format!("#p{index}"),
    }
}

/// The SyntaxError for `yield` used as a name in a generator (ES2015
/// 12.1.1).
#[inline(never)]
fn yield_in_generator() -> Error {
    Error::SyntaxError("'yield' is not a name in a generator".into())
}

/// The SyntaxError for an async generator (ES2018), which Spacey does not
/// implement.
#[cold]
#[inline(never)]
fn async_generator_error() -> Error {
    Error::SyntaxError("Async generators are not supported".into())
}

/// The SyntaxError for `await` used as a name in an async function (ES2017
/// 12.1.1).
#[cold]
#[inline(never)]
fn await_in_async_function() -> Error {
    Error::SyntaxError("'await' is not a name in an async function".into())
}

/// The SyntaxError for a generator expression named `yield` (`generator`)
/// or an async function expression named `await`.
#[cold]
#[inline(never)]
fn function_name_error(generator: bool) -> Error {
    if generator {
        yield_in_generator()
    } else {
        await_in_async_function()
    }
}

/// The SyntaxError for a trailing comma in parentheses that are no arrow
/// function's parameters.
#[cold]
#[inline(never)]
fn trailing_comma_error() -> Error {
    Error::SyntaxError("Unexpected token ')' after ','".into())
}

/// [`Parser::function_flags`]: a generator.
const GENERATOR: u8 = 1;
/// [`Parser::function_flags`]: a generator's parameters.
const GENERATOR_PARAMETERS: u8 = GENERATOR << 1;
/// [`Parser::function_flags`]: an async function.
const ASYNC: u8 = 4;
/// [`Parser::function_flags`]: an async function's parameters.
const ASYNC_PARAMETERS: u8 = ASYNC << 1;

/// The SyntaxError for a YieldExpression in an arrow function's parameters
/// (ES2015 14.2.1).
#[inline(never)]
fn yield_in_arrow_parameters() -> Error {
    Error::SyntaxError("Yield or await expression not allowed in arrow parameters".into())
}

/// The SyntaxError for an arrow function as an operand, or followed by
/// what would continue it, outside parentheses (ES2015 14.2: it is an
/// AssignmentExpression).
#[inline(never)]
fn arrow_operand_error() -> Error {
    Error::SyntaxError("An arrow function must be in parentheses here".into())
}

/// Destructuring parameter `index`: the hidden name of its slot, with the
/// [`Statement::ParameterPattern`] that binds `target` from it pushed to
/// `statements`.
#[inline(never)]
fn parameter_pattern(index: usize, target: Pattern, statements: &mut Vec<Statement>) -> Identifier {
    let name = hidden_parameter(index);
    statements.push(Statement::ParameterPattern(ParameterPattern {
        name: name.clone(),
        pattern: target,
    }));
    name
}

/// The names a parameter list binds: its parameters' names but the hidden
/// ones of destructuring parameters, whose patterns' names take their
/// places, from the `statements` for the start of the body.
fn parameter_names(params: &[Identifier], statements: &[Statement]) -> Vec<Identifier> {
    let mut names: Vec<Identifier> = params
        .iter()
        .filter(|p| !p.name.starts_with('#'))
        .cloned()
        .collect();
    for statement in statements {
        if let Statement::ParameterPattern(p) = statement {
            names.extend(p.pattern.bound_names().into_iter().cloned());
        }
    }
    names
}

/// [`reject_duplicate_parameters`] of the names the parameters `params`
/// and the statements for the start of the body `statements` bind (see
/// [`parameter_names`]). Out of line, keeping its callers' frames small.
#[inline(never)]
fn reject_duplicate_names(params: &[Identifier], statements: &[Statement]) -> Result<(), Error> {
    reject_duplicate_parameters(&parameter_names(params, statements))
}

/// Arrow functions, and functions with parameter defaults, may not repeat
/// a parameter name, even outside strict code (ES2015 14.1.2, 14.2.1).
#[inline(never)]
fn reject_duplicate_parameters(params: &[Identifier]) -> Result<(), Error> {
    let mut seen = HashSet::new();
    if params.iter().all(|param| seen.insert(param.name.as_str())) {
        return Ok(());
    }
    Err(Error::SyntaxError(
        "Duplicate parameter name not allowed in this context".into(),
    ))
}

/// Whether `expr` is an object or array literal not in parentheses, which
/// becomes a destructuring pattern when `=` follows (ES2015 12.14.1).
fn is_pattern_literal(expr: &Expression) -> bool {
    matches!(
        expr,
        Expression::Array(ArrayExpression {
            parenthesized: false,
            ..
        }) | Expression::Object(ObjectExpression {
            parenthesized: false,
            ..
        })
    )
}

/// Notes that `expr` was written in parentheses where that rules it out
/// as a destructuring pattern or element: `[({a})] = xs`, `[(a = 1)] = xs`.
#[inline(never)]
fn mark_parenthesized(expr: &mut Expression) {
    match expr {
        Expression::Array(a) => a.parenthesized = true,
        Expression::Object(o) => o.parenthesized = true,
        Expression::Assignment(a) => a.in_parens = true,
        Expression::DestructuringAssignment(d) => d.in_parens = true,
        _ => {}
    }
}

/// Whether a pattern converted from an expression is an assignment
/// pattern, whose targets may be members, or a binding pattern (of an
/// arrow function's parameters), whose targets are names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PatternKind {
    Assignment,
    Binding,
}

/// The assignment pattern that the object or array literal `expr` stands
/// for (ES2015 12.14.5 AssignmentPattern).
fn assignment_pattern(expr: Expression) -> Result<Pattern, Error> {
    expression_pattern(expr, PatternKind::Assignment)
}

/// The binding pattern that the object or array literal `expr`, in an
/// arrow function's parameters, stands for (ES2015 14.2.9).
fn binding_pattern(expr: Expression) -> Result<Pattern, Error> {
    expression_pattern(expr, PatternKind::Binding)
}

/// A `SyntaxError` unless every target of `pattern` is a name.
fn require_binding_pattern(pattern: &Pattern) -> Result<(), Error> {
    let member = match pattern {
        Pattern::Identifier(_) => false,
        Pattern::Expression(_) => true,
        Pattern::Object(object) => {
            for property in &object.properties {
                require_binding_pattern(&property.value.target)?;
            }
            false
        }
        Pattern::Array(array) => {
            for element in array.elements.iter().flatten() {
                require_binding_pattern(&element.target)?;
            }
            if let Some(rest) = &array.rest {
                require_binding_pattern(rest)?;
            }
            false
        }
    };
    if member {
        return Err(invalid_destructuring_target());
    }
    Ok(())
}

fn invalid_destructuring_target() -> Error {
    Error::SyntaxError("Invalid destructuring assignment target".into())
}

/// The pattern that `expr` stands for as a destructuring target.
#[inline(never)]
fn expression_pattern(expr: Expression, kind: PatternKind) -> Result<Pattern, Error> {
    match expr {
        Expression::Array(array) if !array.parenthesized => array_pattern(array, kind),
        Expression::Object(object) if !object.parenthesized => object_pattern(object, kind),
        Expression::Identifier(id) => Ok(Pattern::Identifier(id)),
        Expression::Member(_) if kind == PatternKind::Assignment => {
            Ok(Pattern::Expression(Box::new(expr)))
        }
        _ => Err(invalid_destructuring_target()),
    }
}

/// The element (target and default value) that `expr` stands for in a
/// destructuring pattern: `target = default` or a bare target.
fn pattern_element(expr: Expression, kind: PatternKind) -> Result<PatternElement, Error> {
    match expr {
        Expression::Assignment(assignment)
            if assignment.operator == AssignmentOperator::Assign && !assignment.in_parens =>
        {
            // `[(a) = 1]` assigns to a parenthesized name, which only an
            // assignment pattern may do.
            if assignment.parenthesized && kind == PatternKind::Binding {
                return Err(invalid_destructuring_target());
            }
            Ok(PatternElement {
                target: expression_pattern(*assignment.left, kind)?,
                default: Some(*assignment.right),
            })
        }
        Expression::DestructuringAssignment(assignment) if !assignment.in_parens => {
            let DestructuringAssignment { pattern, value, .. } = *assignment;
            if kind == PatternKind::Binding {
                require_binding_pattern(&pattern)?;
            }
            Ok(PatternElement {
                target: pattern,
                default: Some(value),
            })
        }
        other => Ok(PatternElement {
            target: expression_pattern(other, kind)?,
            default: None,
        }),
    }
}

/// The array pattern that the literal `array` stands for.
fn array_pattern(array: ArrayExpression, kind: PatternKind) -> Result<Pattern, Error> {
    let count = array.elements.len();
    let mut elements = Vec::with_capacity(count);
    let mut rest = None;
    for (i, element) in array.elements.into_iter().enumerate() {
        match element {
            None => elements.push(None),
            Some(Expression::Spread(target)) => {
                if i + 1 != count || array.trailing_comma {
                    return Err(Error::SyntaxError(
                        "Rest element must be last element".into(),
                    ));
                }
                rest = Some(Box::new(expression_pattern(*target, kind)?));
            }
            Some(element) => elements.push(Some(pattern_element(element, kind)?)),
        }
    }
    Ok(Pattern::Array(ArrayPattern { elements, rest }))
}

/// The object pattern that the literal `object` stands for.
fn object_pattern(object: ObjectExpression, kind: PatternKind) -> Result<Pattern, Error> {
    let mut properties = Vec::with_capacity(object.properties.len());
    for property in object.properties {
        if property.method || property.kind != PropertyKind::Init {
            return Err(invalid_destructuring_target());
        }
        properties.push(PatternProperty {
            key: property.key,
            value: pattern_element(property.value, kind)?,
            shorthand: property.shorthand,
        });
    }
    Ok(Pattern::Object(ObjectPattern { properties }))
}

/// The left-hand side of a `for`-`in`/`of` statement written as the
/// expression `expr`: an object or array literal is an assignment pattern
/// (ES2015 13.7.5.1).
fn for_in_left(expr: Expression) -> Result<ForInLeft, Error> {
    match expr {
        Expression::Array(ArrayExpression {
            parenthesized: false,
            ..
        })
        | Expression::Object(ObjectExpression {
            parenthesized: false,
            ..
        }) => Ok(ForInLeft::Pattern(assignment_pattern(expr)?)),
        other => Ok(ForInLeft::Expression(other)),
    }
}

/// A `SyntaxError` for a declarator of `decl` with a destructuring
/// pattern and no initializer, which only a `for`-`in`/`of` head may have
/// (ES2015 13.3.2.1, 13.3.3).
fn require_pattern_initializers(decl: &VariableDeclaration) -> Result<(), Error> {
    if decl
        .declarations
        .iter()
        .any(|d| d.init.is_none() && !matches!(d.id, Pattern::Identifier(_)))
    {
        return Err(Error::SyntaxError(
            "Missing initializer in destructuring declaration".into(),
        ));
    }
    Ok(())
}

/// The block body of an arrow function, with its parameter defaults.
#[inline(never)]
fn arrow_block_body(
    body: Vec<Statement>,
    defaults: Vec<Statement>,
    strict_allowed: bool,
) -> Result<ArrowBody, Error> {
    with_parameter_defaults(body, defaults, strict_allowed).map(ArrowBody::Block)
}

/// The expression body `expr` of an arrow function; with parameter
/// defaults, a block that applies them and returns `expr`.
#[inline(never)]
fn arrow_expression_body(expr: Expression, defaults: Vec<Statement>) -> ArrowBody {
    if defaults.is_empty() {
        return ArrowBody::Expression(Box::new(expr));
    }
    let mut stmts = defaults;
    stmts.push(Statement::Return(ReturnStatement {
        argument: Some(expr),
        line: 0,
    }));
    ArrowBody::Block(stmts)
}

/// The byte offset just past the template literal whose backtick is at
/// byte `start` of `source`, or `None` when it does not end. Substitutions
/// are skipped by their braces, and strings, comments and templates inside
/// them as well, so their braces and backticks do not count. Nested
/// templates are tracked on a stack of their own, not by recursion, so no
/// depth of nesting overflows.
fn template_end(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut i = start + 1;
    // Per open template, `None` while in its text, or the brace depth
    // within the substitution being read.
    let mut templates: Vec<Option<usize>> = vec![None];
    loop {
        let byte = *bytes.get(i)?;
        let top = templates.last_mut()?;
        match top {
            // In the text of a template.
            None => match byte {
                b'\\' => i += 1,
                b'`' => {
                    templates.pop();
                    if templates.is_empty() {
                        return Some(i + 1);
                    }
                }
                b'$' if bytes.get(i + 1) == Some(&b'{') => {
                    *top = Some(0);
                    i += 1;
                }
                _ => {}
            },
            // In a substitution.
            Some(depth) => match byte {
                b'{' => *depth += 1,
                b'}' if *depth == 0 => *top = None,
                b'}' => *depth -= 1,
                b'\'' | b'"' => {
                    i += 1;
                    while *bytes.get(i)? != byte {
                        if bytes[i] == b'\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                }
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    while !matches!(bytes.get(i + 1), None | Some(b'\n' | b'\r')) {
                        i += 1;
                    }
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    i += 2;
                    while !(bytes.get(i)? == &b'*' && bytes.get(i + 1) == Some(&b'/')) {
                        i += 1;
                    }
                    i += 1;
                }
                b'`' => templates.push(None),
                _ => {}
            },
        }
        i += 1;
    }
}

/// The parameters of an arrow function, from the parenthesised expression
/// that turned out to be its parameter list: identifiers, each perhaps with
/// a default value (`(a, b = 1) => a`).
#[inline(never)]
fn arrow_parameters(expr: Expression) -> Result<(Vec<Identifier>, Vec<Statement>), Error> {
    let expressions = match expr {
        Expression::Sequence(seq) => seq.expressions,
        other => vec![other],
    };
    let mut params = Vec::new();
    let mut defaults = Vec::new();
    for expression in expressions {
        match expression {
            Expression::Identifier(id) => params.push(id),
            // A destructuring parameter, `([a, b]) => a`.
            Expression::Array(ArrayExpression {
                parenthesized: false,
                ..
            })
            | Expression::Object(ObjectExpression {
                parenthesized: false,
                ..
            }) => {
                let pattern = binding_pattern(expression)?;
                let name = hidden_parameter(params.len());
                defaults.push(Statement::ParameterPattern(ParameterPattern {
                    name: name.clone(),
                    pattern,
                }));
                params.push(name);
            }
            // With a default value, `([a] = []) => a`.
            Expression::DestructuringAssignment(assignment) if !assignment.in_parens => {
                let DestructuringAssignment { pattern, value, .. } = *assignment;
                require_binding_pattern(&pattern)?;
                let name = hidden_parameter(params.len());
                defaults.push(Statement::ParameterDefault(ParameterDefault {
                    name: name.clone(),
                    value,
                }));
                defaults.push(Statement::ParameterPattern(ParameterPattern {
                    name: name.clone(),
                    pattern,
                }));
                params.push(name);
            }
            Expression::Assignment(AssignmentExpression {
                operator: AssignmentOperator::Assign,
                left,
                right,
                ..
            }) if matches!(*left, Expression::Identifier(_)) => {
                let Expression::Identifier(id) = *left else {
                    unreachable!("matched as an identifier");
                };
                defaults.push(Statement::ParameterDefault(ParameterDefault {
                    name: id.clone(),
                    value: *right,
                }));
                params.push(id);
            }
            _ => {
                return Err(Error::SyntaxError(
                    "Invalid arrow function parameters".into(),
                ));
            }
        }
    }
    Ok((params, defaults))
}

/// `body` with the statements that apply parameter defaults and bind the
/// rest parameter (see [`ParameterDefault`]) put after its directive
/// prologue. A function with default values or a rest parameter may not
/// have a Use Strict Directive (ES2016 14.1.2), as its parameters would be
/// read before it applied.
///
/// TypeScript allows the directive (`strict_allowed`): `tsc` lowers the
/// defaults into the body, after it.
fn with_parameter_defaults(
    body: Vec<Statement>,
    defaults: Vec<Statement>,
    strict_allowed: bool,
) -> Result<Vec<Statement>, Error> {
    if defaults.is_empty() {
        return Ok(body);
    }
    if strict_allowed {
        return Ok(insert_after_directives(body, defaults));
    }
    let use_strict = body
        .iter()
        .map_while(|statement| match statement {
            Statement::Expression(ExpressionStatement {
                directive: Some(directive),
                ..
            }) => Some(directive),
            _ => None,
        })
        .any(|directive| directive == "use strict");
    if use_strict {
        return Err(Error::SyntaxError(
            "\"use strict\" not allowed in function with non-simple parameters".into(),
        ));
    }
    Ok(insert_after_directives(body, defaults))
}

/// `body` with `statements` put after its directive prologue, so that a
/// `"use strict"` directive still comes first.
fn insert_after_directives(mut body: Vec<Statement>, statements: Vec<Statement>) -> Vec<Statement> {
    let directives = directive_count(&body);
    body.splice(directives..directives, statements);
    body
}

/// TypeScript: makes `constructor` assign a class's parameter properties
/// and initialized instance fields, as `tsc` emits them for an ES2015
/// target, and returns its initialized static fields, which the compiler
/// assigns to the class.
#[inline(never)]
fn lower_class_assignments(
    constructor: &mut Option<FunctionExpression>,
    assignments: ClassAssignments,
    derived: bool,
    span: Span,
) -> Result<Vec<ClassField>, Error> {
    let ClassAssignments {
        properties,
        prologue,
        instance_fields,
        static_fields,
    } = assignments;
    if !properties.is_empty() || !instance_fields.is_empty() {
        *constructor = Some(lower_constructor_assignments(
            constructor.take(),
            properties,
            prologue,
            instance_fields,
            derived,
            span,
        )?);
    }
    Ok(static_fields)
}

/// TypeScript: the constructor of a class, assigning its parameter
/// properties and initialized instance fields: `this.p = p` for each
/// property, then `this.f = value` for each field, after `prologue` (the
/// parameter initialization) in a base class and after the `super(...)`
/// call, which must be a statement of the body, in a derived one. A class
/// without a constructor gets one: `constructor() { super(...arguments);
/// ... }` when derived.
fn lower_constructor_assignments(
    constructor: Option<FunctionExpression>,
    properties: Vec<Identifier>,
    prologue: usize,
    fields: Vec<ClassField>,
    derived: bool,
    span: Span,
) -> Result<FunctionExpression, Error> {
    let assign = |property: MemberProperty, value: Expression| {
        Statement::Expression(ExpressionStatement {
            expression: Expression::Assignment(AssignmentExpression {
                operator: AssignmentOperator::Assign,
                left: Box::new(Expression::Member(MemberExpression {
                    object: Box::new(Expression::This),
                    computed: !matches!(property, MemberProperty::Identifier(_)),
                    property,
                })),
                right: Box::new(value),
                parenthesized: false,
                in_parens: false,
            }),
            line: 0,
            directive: None,
        })
    };
    let mut assignments = Vec::with_capacity(properties.len() + fields.len());
    for property in properties {
        let value = Expression::Identifier(property.clone());
        assignments.push(assign(MemberProperty::Identifier(property), value));
    }
    for field in fields {
        let property = match field.key {
            PropertyKey::Identifier(id) => MemberProperty::Identifier(id),
            PropertyKey::Literal(literal) => {
                MemberProperty::Expression(Box::new(Expression::Literal(literal)))
            }
            PropertyKey::Computed(key) => MemberProperty::Expression(key),
        };
        assignments.push(assign(property, field.value));
    }
    let Some(mut constructor) = constructor else {
        let mut body = Vec::with_capacity(assignments.len() + 1);
        if derived {
            let arguments = Expression::Identifier(Identifier {
                name: "arguments".into(),
            });
            body.push(Statement::Expression(ExpressionStatement {
                expression: Expression::SuperCall(vec![Expression::Spread(Box::new(arguments))]),
                line: 0,
                directive: None,
            }));
        }
        body.extend(assignments);
        return Ok(FunctionExpression {
            id: None,
            params: Vec::new(),
            body,
            is_async: false,
            is_generator: false,
            span,
        });
    };
    let at = if derived {
        let call = constructor
            .body
            .iter()
            .skip(prologue)
            .position(|statement| {
                matches!(
                    statement,
                    Statement::Expression(ExpressionStatement {
                        expression: Expression::SuperCall(_),
                        ..
                    })
                )
            });
        let Some(call) = call else {
            return Err(Error::SyntaxError(
                "A 'super' call must be a statement of a constructor whose class has \
                 parameter properties or initialized fields"
                    .into(),
            ));
        };
        prologue + call + 1
    } else {
        prologue
    };
    constructor.body.splice(at..at, assignments);
    Ok(constructor)
}

/// How many statements of the directive prologue `body` starts with.
fn directive_count(body: &[Statement]) -> usize {
    body.iter()
        .take_while(|statement| {
            matches!(
                statement,
                Statement::Expression(ExpressionStatement {
                    directive: Some(_),
                    ..
                })
            )
        })
        .count()
}

/// The parameter of the function a namespace `name` is lowered to, which
/// holds the namespace object: `name` of a dotted declaration at byte
/// `start`, at `depth` in its dotted name. Its name cannot be written in
/// source code, so no declaration in the namespace can shadow it, and it
/// is its own, so no namespace of the same name inside it can either.
fn namespace_parameter(name: &Identifier, start: usize, depth: usize) -> Identifier {
    Identifier {
        name: format!("{}#namespace{start}.{depth}", name.name),
    }
}

/// The variable that holds an enum `name` declared in a block, whose key
/// is `key`: its name cannot be written in source code, so it is the
/// block's own.
fn block_enum_variable(name: &Identifier, key: &str) -> Identifier {
    Identifier {
        name: format!("{}#block:{key}", name.name),
    }
}

/// The parameter of the function an enum `name` is lowered to, which
/// holds the enum object, as [`namespace_parameter`].
fn enum_parameter(name: &Identifier, start: usize) -> Identifier {
    Identifier {
        name: format!("{}#enum{start}", name.name),
    }
}

/// The value of `import alias = A.B.C`: `A.B.C`, or `undefined` when a
/// part of it is missing. Each step is read into `alias` in turn, so the
/// expression grows with the path only linearly:
/// `(alias = typeof A === "undefined" ? void 0 : A,
///   alias = alias == null ? void 0 : alias.B, ..., alias)`.
fn guarded_entity(alias: &Identifier, path: &[Identifier]) -> Expression {
    let undefined = || {
        Expression::Unary(UnaryExpression {
            operator: UnaryOperator::Void,
            argument: Box::new(Expression::Literal(Literal::Number(0.0))),
        })
    };
    let conditional = |test, consequent| {
        Expression::Conditional(ConditionalExpression {
            test: Box::new(test),
            consequent: Box::new(undefined()),
            alternate: Box::new(consequent),
        })
    };
    let first_missing = Expression::Binary(BinaryExpression {
        operator: BinaryOperator::StrictEqual,
        left: Box::new(Expression::Unary(UnaryExpression {
            operator: UnaryOperator::Typeof,
            argument: Box::new(ident(&path[0])),
        })),
        right: Box::new(Expression::Literal(Literal::String("undefined".into()))),
    });
    let mut expressions = vec![assign(
        ident(alias),
        conditional(first_missing, ident(&path[0])),
    )];
    for part in &path[1..] {
        let missing = Expression::Binary(BinaryExpression {
            operator: BinaryOperator::Equal,
            left: Box::new(ident(alias)),
            right: Box::new(Expression::Literal(Literal::Null)),
        });
        let step = conditional(missing, member(ident(alias), part));
        expressions.push(assign(ident(alias), step));
    }
    expressions.push(ident(alias));
    Expression::Sequence(SequenceExpression { expressions })
}

fn ident(name: &Identifier) -> Expression {
    Expression::Identifier(name.clone())
}

fn member(object: Expression, property: &Identifier) -> Expression {
    Expression::Member(MemberExpression {
        object: Box::new(object),
        property: MemberProperty::Identifier(property.clone()),
        computed: false,
    })
}

fn assign(left: Expression, right: Expression) -> Expression {
    Expression::Assignment(AssignmentExpression {
        operator: AssignmentOperator::Assign,
        left: Box::new(left),
        right: Box::new(right),
        parenthesized: false,
        in_parens: false,
    })
}

/// TypeScript: `pattern` with each name it binds replaced by the property
/// of that name of the namespace object `namespace`.
fn qualify_pattern(pattern: Pattern, namespace: &Identifier) -> Pattern {
    let element = |element: PatternElement| PatternElement {
        target: qualify_pattern(element.target, namespace),
        default: element.default,
    };
    match pattern {
        Pattern::Identifier(id) => Pattern::Expression(Box::new(member(ident(namespace), &id))),
        Pattern::Expression(e) => Pattern::Expression(e),
        Pattern::Object(object) => Pattern::Object(ObjectPattern {
            properties: object
                .properties
                .into_iter()
                .map(|property| PatternProperty {
                    key: property.key,
                    value: element(property.value),
                    shorthand: false,
                })
                .collect(),
        }),
        Pattern::Array(array) => Pattern::Array(ArrayPattern {
            elements: array.elements.into_iter().map(|e| e.map(element)).collect(),
            rest: array
                .rest
                .map(|rest| Box::new(qualify_pattern(*rest, namespace))),
        }),
    }
}

fn logical_or(left: Expression, right: Expression) -> Expression {
    Expression::Binary(BinaryExpression {
        operator: BinaryOperator::LogicalOr,
        left: Box::new(left),
        right: Box::new(right),
    })
}

fn empty_object() -> Expression {
    Expression::Object(ObjectExpression {
        properties: vec![],
        parenthesized: false,
        duplicate_proto: false,
    })
}

fn var_declaration(name: &Identifier) -> Statement {
    Statement::VariableDeclaration(VariableDeclaration {
        line: 0,
        kind: VariableKind::Var,
        declarations: vec![VariableDeclarator {
            id: Pattern::Identifier(name.clone()),
            init: None,
        }],
    })
}

fn expression_statement(expression: Expression) -> Statement {
    Statement::Expression(ExpressionStatement {
        line: 0,
        directive: None,
        expression,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directives(src: &str) -> Vec<Option<String>> {
        let program = Parser::new(src).parse_program().unwrap();
        program
            .body
            .iter()
            .map(|s| match s {
                Statement::Expression(e) => e.directive.clone(),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn test_directive_is_raw_text_of_lone_string_statement() {
        assert_eq!(
            directives("'use\\x20strict'; \"a\" + 1; (\"b\"); \"c\"\n\"\\ud800\"; 1;"),
            vec![
                Some("use\\x20strict".into()),
                None,
                None,
                Some("c".into()),
                Some("\\ud800".into()),
                None,
            ]
        );
    }

    #[test]
    fn test_has_octal_escape_finds_legacy_octal_only() {
        for raw in ["\\1", "a\\7b", "\\00", "\\08", "\\101"] {
            assert!(has_octal_escape(raw), "{raw}");
        }
        for raw in ["", "\\0", "\\0a", "\\\\1", "\\x41", "\\8", "1"] {
            assert!(!has_octal_escape(raw), "{raw}");
        }
    }

    #[test]
    fn test_octal_escape_is_syntax_error_only_in_strict_code() {
        assert!(Parser::new("'\\1';").parse_program().is_ok());
        assert!(Parser::new("'use strict'; '\\1';").parse_program().is_err());
        assert!(Parser::new("'\\1'; 'use strict';").parse_program().is_err());
        assert!(
            Parser::new("function f() { 'use strict'; } '\\1';")
                .parse_program()
                .is_ok()
        );
        assert!(
            Parser::new("'use\\x20strict'; '\\1';")
                .parse_program()
                .is_ok()
        );
        assert!(Parser::new("}").parse_program().is_err());
    }

    // Helper to parse and get first statement
    fn parse_stmt(src: &str) -> Statement {
        let mut parser = Parser::new(src);
        let program = parser.parse_program().unwrap();
        program.body.into_iter().next().unwrap()
    }

    // Helper to parse and check it succeeds
    fn parse_ok(src: &str) -> Program {
        let mut parser = Parser::new(src);
        parser.parse_program().unwrap()
    }

    // Helper to parse and check it fails
    fn parse_err(src: &str) -> Error {
        let mut parser = Parser::new(src);
        parser.parse_program().unwrap_err()
    }

    #[test]
    fn test_parse_variable_declaration() {
        let mut parser = Parser::new("let x = 42;");
        let program = parser.parse_program().unwrap();
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_function_declaration() {
        let mut parser = Parser::new("function add(a, b) { return a + b; }");
        let program = parser.parse_program().unwrap();
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_binary_expression() {
        let mut parser = Parser::new("1 + 2 * 3;");
        let program = parser.parse_program().unwrap();
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_var_let_const() {
        parse_ok("var x = 1;");
        parse_ok("let y = 2;");
        parse_ok("const z = 3;");
    }

    #[test]
    fn test_parse_multiple_declarations() {
        let program = parse_ok("let a = 1, b = 2, c;");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_if_statement() {
        parse_ok("if (x > 0) { y = 1; }");
        parse_ok("if (x) y = 1;");
        parse_ok("if (x) y = 1; else z = 2;");
        parse_ok("if (a) { } else if (b) { } else { }");
    }

    #[test]
    fn test_parse_while_statement() {
        parse_ok("while (x > 0) { x = x - 1; }");
        parse_ok("while (true) break;");
    }

    #[test]
    fn test_parse_do_while_statement() {
        parse_ok("do { x = x + 1; } while (x < 10);");
    }

    #[test]
    fn test_parse_for_statement() {
        parse_ok("for (let i = 0; i < 10; i = i + 1) { }");
        parse_ok("for (;;) break;");
        parse_ok("for (i = 0; i < n;) { i = i + 1; }");
    }

    #[test]
    fn test_parse_for_in_left_sides() {
        for src in ["for (k in q) ;", "for (o.p in q) ;", "for (a[i] in q) ;"] {
            let Statement::ForIn(for_in) = parse_stmt(src) else {
                panic!("{src}: expected for-in");
            };
            assert!(matches!(for_in.left, ForInLeft::Expression(_)), "{src}");
            let q = Expression::Identifier(Identifier { name: "q".into() });
            assert_eq!(for_in.right, q, "{src}");
        }
        let Statement::ForIn(for_in) = parse_stmt("for (var k = 1 in o) ;") else {
            panic!("expected for-in");
        };
        assert!(matches!(for_in.left, ForInLeft::Declaration(_)));
        // `in` inside parentheses stays an operator.
        assert!(matches!(
            parse_stmt("for (var t = (a in b); ;) ;"),
            Statement::For(_)
        ));
        assert!(matches!(
            parse_err("for (var t = a in b; ;) ;"),
            Error::SyntaxError(_)
        ));
    }

    #[test]
    fn test_parse_switch_statement() {
        parse_ok("switch (x) { case 1: break; case 2: y = 2; break; default: z = 0; }");
        parse_ok("switch (x) { default: break; }");
    }

    #[test]
    fn test_parse_try_catch_finally() {
        parse_ok("try { x = 1; } catch (e) { }");
        parse_ok("try { } finally { cleanup(); }");
        parse_ok("try { } catch (e) { } finally { }");
    }

    #[test]
    fn test_parse_throw_statement() {
        parse_ok("throw new Error('msg');");
        parse_ok("throw 42;");
    }

    #[test]
    fn test_parse_return_statement() {
        parse_ok("function f() { return; }");
        parse_ok("function f() { return 42; }");
    }

    #[test]
    fn test_parse_break_continue() {
        parse_ok("while (true) { break; }");
        parse_ok("while (true) { continue; }");
    }

    #[test]
    fn test_parse_block_statement() {
        parse_ok("{ let x = 1; let y = 2; }");
    }

    #[test]
    fn test_parse_empty_statement() {
        parse_ok(";");
        parse_ok(";;;");
    }

    #[test]
    fn test_parse_expression_statement() {
        parse_ok("42;");
        parse_ok("x + y;");
        parse_ok("f();");
    }

    #[test]
    fn test_parse_arithmetic_operators() {
        parse_ok("a + b;");
        parse_ok("a - b;");
        parse_ok("a * b;");
        parse_ok("a / b;");
    }

    #[test]
    fn test_parse_comparison_operators() {
        parse_ok("a < b;");
        parse_ok("a > b;");
        parse_ok("a <= b;");
        parse_ok("a >= b;");
        parse_ok("a == b;");
        parse_ok("a != b;");
        parse_ok("a === b;");
        parse_ok("a !== b;");
    }

    #[test]
    fn test_parse_logical_operators() {
        parse_ok("a && b;");
        parse_ok("a || b;");
        parse_ok("!a;");
    }

    #[test]
    fn test_parse_assignment_operators() {
        parse_ok("a = b;");
    }

    #[test]
    fn test_parse_compound_assignment_operators() {
        for (src, operator) in [
            ("a = b;", AssignmentOperator::Assign),
            ("a += b;", AssignmentOperator::AddAssign),
            ("a -= b;", AssignmentOperator::SubtractAssign),
            ("a *= b;", AssignmentOperator::MultiplyAssign),
            ("a /= b;", AssignmentOperator::DivideAssign),
            ("a %= b;", AssignmentOperator::ModuloAssign),
            ("a <<= b;", AssignmentOperator::LeftShiftAssign),
            ("a >>= b;", AssignmentOperator::RightShiftAssign),
            ("a >>>= b;", AssignmentOperator::UnsignedRightShiftAssign),
            ("a &= b;", AssignmentOperator::BitwiseAndAssign),
            ("a |= b;", AssignmentOperator::BitwiseOrAssign),
            ("a ^= b;", AssignmentOperator::BitwiseXorAssign),
        ] {
            let Statement::Expression(stmt) = parse_stmt(src) else {
                panic!("{src}: expected an expression statement");
            };
            let Expression::Assignment(assign) = stmt.expression else {
                panic!("{src}: expected an assignment");
            };
            assert_eq!(assign.operator, operator, "{src}");
        }
        // Right-associative: `a += b -= c` is `a += (b -= c)`.
        let Statement::Expression(stmt) = parse_stmt("a += b -= c;") else {
            panic!("expected an expression statement");
        };
        let Expression::Assignment(assign) = stmt.expression else {
            panic!("expected an assignment");
        };
        assert!(matches!(*assign.right, Expression::Assignment(_)));
        // Operators outside ES3 are not accepted.
        assert!(matches!(parse_err("a **= b;"), Error::SyntaxError(_)));
    }

    #[test]
    fn test_parse_unary_operators() {
        parse_ok("-x;");
        parse_ok("!x;");
        parse_ok("typeof x;");
    }

    #[test]
    fn test_parse_member_expression() {
        parse_ok("a.b;");
        parse_ok("a.b.c;");
        parse_ok("a[0];");
        parse_ok("a[b];");
        parse_ok("a.b[c].d;");
    }

    #[test]
    fn test_parse_call_expression() {
        parse_ok("f();");
        parse_ok("f(a);");
        parse_ok("f(a, b, c);");
        parse_ok("obj.method();");
        parse_ok("a()();");
    }

    #[test]
    fn test_parse_new_expression() {
        parse_ok("new Foo();");
        parse_ok("new Foo(a, b);");
        parse_ok("new a.b.c();");
    }

    #[test]
    fn test_parse_array_literal() {
        parse_ok("[];");
        parse_ok("[1, 2, 3];");
        parse_ok("[a, b, c];");
    }

    #[test]
    fn test_parse_object_literal() {
        // Object literals need identifier on left side
        parse_ok("let x = {};");
        parse_ok("let x = { a: 1 };");
        parse_ok("let x = { a: 1, b: 2 };");
    }

    #[test]
    fn test_parse_object_literal_string_and_number_keys() {
        let Statement::Expression(stmt) = parse_stmt("({'a': 1, 2: 3, b: 4});") else {
            panic!("expected an expression statement");
        };
        let Expression::Object(obj) = stmt.expression else {
            panic!("expected an object literal");
        };
        let keys: Vec<_> = obj.properties.into_iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            vec![
                PropertyKey::Literal(Literal::String("a".into())),
                PropertyKey::Literal(Literal::Number(2.0)),
                PropertyKey::Identifier(Identifier { name: "b".into() }),
            ]
        );
        // ES5 allows reserved words as property names (ES3 did not).
        let Statement::Expression(stmt) = parse_stmt("({true: 1});") else {
            panic!("expected an expression statement");
        };
        let Expression::Object(obj) = stmt.expression else {
            panic!("expected an object literal");
        };
        assert_eq!(
            obj.properties[0].key,
            PropertyKey::Identifier(Identifier {
                name: "true".into()
            })
        );
        assert!(matches!(parse_err("({+: 1});"), Error::SyntaxError(_)));
    }

    #[test]
    fn test_parse_object_literal_accessors() {
        let Statement::Expression(stmt) =
            parse_stmt("({get a() { return 1; }, set a(v) {}, get: 2, set: 3});")
        else {
            panic!("expected an expression statement");
        };
        let Expression::Object(obj) = stmt.expression else {
            panic!("expected an object literal");
        };
        let kinds: Vec<_> = obj.properties.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            vec![
                PropertyKind::Get,
                PropertyKind::Set,
                PropertyKind::Init,
                PropertyKind::Init
            ]
        );
        assert!(matches!(
            obj.properties[0].value,
            Expression::Function(FunctionExpression { id: None, .. })
        ));
        assert!(matches!(
            parse_err("({get a(x) {}});"),
            Error::SyntaxError(_)
        ));
        assert!(matches!(
            parse_err("({set a() {}});"),
            Error::SyntaxError(_)
        ));
        assert!(matches!(parse_err("({get a});"), Error::SyntaxError(_)));
    }

    #[test]
    fn test_parse_reserved_word_after_dot() {
        parse_ok("a.class; a.if.new; new a.function(); a.null = a.true;");
        assert!(matches!(parse_err("a.;"), Error::SyntaxError(_)));
        assert!(matches!(parse_err("a.1;"), Error::SyntaxError(_)));
    }

    #[test]
    fn test_parse_arrow_function() {
        parse_ok("let f = () => 42;");
        parse_ok("let f = (a, b) => a + b;");
        parse_ok("let f = (x) => { return x; };");
    }

    #[test]
    fn test_parse_function_expression() {
        parse_ok("let f = function() { };");
        parse_ok("let f = function add(a, b) { return a + b; };");
    }

    #[test]
    fn test_parse_literals() {
        parse_ok("42;");
        parse_ok("3.14;");
        parse_ok("'hello';");
        parse_ok("\"world\";");
        parse_ok("true;");
        parse_ok("false;");
        parse_ok("null;");
    }

    #[test]
    fn test_parse_this() {
        parse_ok("this;");
        parse_ok("this.x;");
    }

    #[test]
    fn test_parse_grouping() {
        // Test that grouped expressions work
        parse_ok("let x = (1 + 2);");
    }

    #[test]
    fn test_parse_complex_expression() {
        parse_ok("a + b * c;");
        parse_ok("f(g(h(x)));");
    }

    #[test]
    fn test_parse_nested_control_flow() {
        parse_ok("if (a) { if (b) { c = 1; } }");
        parse_ok("while (a) { while (b) { break; } }");
    }

    #[test]
    fn test_parse_error_missing_semicolon() {
        // This might or might not error depending on ASI rules
        // Just verify it doesn't panic
        let _ = Parser::new("let x = 1").parse_program();
    }

    #[test]
    fn test_parse_error_unexpected_token() {
        let err = parse_err("var = 42;");
        assert!(matches!(err, Error::SyntaxError(_)));
    }

    #[test]
    fn test_parse_operator_precedence() {
        // 1 + 2 * 3 should parse as 1 + (2 * 3)
        let stmt = parse_stmt("1 + 2 * 3;");
        if let Statement::Expression(expr_stmt) = stmt {
            // The outer expression should be addition
            if let Expression::Binary(bin_expr) = &expr_stmt.expression {
                assert_eq!(bin_expr.operator, BinaryOperator::Add);
            } else {
                panic!("Expected binary expression");
            }
        } else {
            panic!("Expected expression statement");
        }
    }

    #[test]
    fn test_parse_empty_program() {
        let program = parse_ok("");
        assert!(program.body.is_empty());
    }

    #[test]
    fn test_parse_multiple_statements() {
        let program = parse_ok("let x = 1; let y = 2; let z = 3;");
        assert_eq!(program.body.len(), 3);
    }

    #[test]
    fn test_parse_ternary_operator() {
        parse_ok("true ? 1 : 2;");
        parse_ok("x > 0 ? x : -x;");
        parse_ok("a ? b : c ? d : e;");
        parse_ok("let x = a > b ? a : b;");
    }

    // TypeScript-specific tests

    fn parse_ts_ok(src: &str) -> Program {
        let mut parser = Parser::new_typescript(src);
        parser.parse_program().unwrap()
    }

    #[test]
    fn test_parse_typescript_variable_type_annotation() {
        // let x: number = 42;
        let program = parse_ts_ok("let x: number = 42;");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_function_types() {
        // function add(a: number, b: number): number { return a + b; }
        let program = parse_ts_ok("function add(a: number, b: number): number { return a + b; }");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_type_alias_skipped() {
        // type ID = string | number;
        // let x = 1;
        let program = parse_ts_ok("type ID = string | number; let x = 1;");
        // Type alias should be skipped (becomes Empty), so we have 2 statements
        assert_eq!(program.body.len(), 2);
    }

    #[test]
    fn test_parse_typescript_interface_skipped() {
        // interface User { name: string; age: number; }
        // let user = {};
        let program = parse_ts_ok("interface User { name: string; age: number; } let user = {};");
        assert_eq!(program.body.len(), 2);
    }

    #[test]
    fn test_parse_typescript_generic_function() {
        // function identity<T>(x: T): T { return x; }
        let program = parse_ts_ok("function identity<T>(x: T): T { return x; }");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_optional_params() {
        // function greet(name?: string): void { }
        let program = parse_ts_ok("function greet(name?: string) { }");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_complex_type() {
        // let x: { name: string; items: number[] } = { name: "test", items: [] };
        let program = parse_ts_ok("let x: { name: string } = { name: \"test\" };");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_arrow_with_types() {
        // Arrow function with return type but simple param
        // The parameter type annotation in arrow requires special handling
        let program = parse_ts_ok("const fn = (x) => x * 2;");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_function_expression_with_types() {
        // Function expression with full type annotations
        let program = parse_ts_ok("const fn = function(x: number): number { return x * 2; };");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_as_assertion() {
        // let x = value as string;
        let program = parse_ts_ok("let x = value as string;");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_non_null_assertion() {
        // let x = obj!.prop;
        let program = parse_ts_ok("let x = obj!;");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_declare_skipped() {
        // declare const x: number;
        let program = parse_ts_ok("declare const x: number; let y = 1;");
        assert_eq!(program.body.len(), 2);
    }

    #[test]
    fn test_parse_typescript_namespace_skipped() {
        // namespace Utils { export function helper() {} }
        let program = parse_ts_ok("namespace Utils { export function helper() {} } let x = 1;");
        assert_eq!(program.body.len(), 2);
    }

    #[test]
    fn test_parse_typescript_union_type() {
        // let x: string | number = "hello";
        let program = parse_ts_ok("let x: string | number = \"hello\";");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_intersection_type() {
        // let x: A & B = {};
        let program = parse_ts_ok("let x: A & B = {};");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_enum() {
        // enum Color { Red, Green, Blue }
        let program = parse_ts_ok("enum Color { Red, Green, Blue }");
        assert_eq!(program.body.len(), 1);

        // The enum should be converted to a block with statements
        match &program.body[0] {
            Statement::Block(block) => {
                // var Color;
                // (function (C) {
                //     C[C["Red"] = 0] = "Red";
                //     C[C["Green"] = 1] = "Green";
                //     C[C["Blue"] = 2] = "Blue";
                // })(Color || (Color = {}));
                assert_eq!(block.body.len(), 2);
                assert_eq!(enum_function_body(&block.body[1]).len(), 3);
            }
            _ => panic!("Expected block statement for enum"),
        }
    }

    /// The statements of the function an enum declaration calls.
    fn enum_function_body(statement: &Statement) -> &[Statement] {
        let Statement::Expression(ExpressionStatement {
            expression: Expression::Call(call),
            ..
        }) = statement
        else {
            panic!("expected the call of the enum's function");
        };
        let Expression::Function(function) = &*call.callee else {
            panic!("expected a function");
        };
        &function.body
    }

    #[test]
    fn test_parse_typescript_enum_with_values() {
        // enum Status { Active = 1, Inactive = 0 }
        let program = parse_ts_ok("enum Status { Active = 1, Inactive = 0 }");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_typescript_string_enum() {
        // enum Direction { Up = "UP", Down = "DOWN" }
        let program = parse_ts_ok("enum Direction { Up = \"UP\", Down = \"DOWN\" }");
        assert_eq!(program.body.len(), 1);

        // String enums don't have reverse mapping, so fewer statements
        match &program.body[0] {
            Statement::Block(block) => {
                // var Direction;
                // (function (D) {
                //     D["Up"] = "UP";
                //     D["Down"] = "DOWN";
                // })(Direction || (Direction = {}));
                // (no reverse mapping for strings)
                assert_eq!(block.body.len(), 2);
                let members = enum_function_body(&block.body[1]);
                assert_eq!(members.len(), 2);
                let Statement::Expression(ExpressionStatement { expression, .. }) = &members[0]
                else {
                    panic!("expected an assignment");
                };
                let Expression::Assignment(assignment) = expression else {
                    panic!("expected an assignment");
                };
                assert!(matches!(
                    *assignment.right,
                    Expression::Literal(Literal::String(_))
                ));
            }
            _ => panic!("Expected block statement for enum"),
        }
    }

    fn eval(source: &str) -> Result<crate::OwnedValue, Error> {
        crate::Engine::new().eval(source)
    }

    #[test]
    fn test_parameter_default_applies_when_argument_missing() {
        let result =
            eval("function f(a, b = a + 1) { return a * 10 + b; } [f(1), f(1, 5)].join();");
        assert_eq!(result.unwrap(), crate::OwnedValue::String("12,15".into()));
    }

    #[test]
    fn test_parameter_default_applies_for_explicit_undefined_only() {
        let result = eval("function f(a = 3) { return a; } [f(undefined), f(null)].join();");
        assert_eq!(result.unwrap(), crate::OwnedValue::String("3,".into()));
    }

    #[test]
    fn test_parameter_default_ignores_shadowed_undefined() {
        let result = eval("function f(a = 3) { var undefined = 1; return a; } f();");
        assert_eq!(result.unwrap(), crate::OwnedValue::Number(3.0));
    }

    #[test]
    fn test_parameter_default_in_function_expression_and_setter() {
        let result = eval(
            "var v; var o = { set x(n = 4) { v = n; } }; o.x = undefined; \
             (function (a = 2) { return a; })() + v;",
        );
        assert_eq!(result.unwrap(), crate::OwnedValue::Number(6.0));
    }

    #[test]
    fn test_arrow_parameter_defaults() {
        let result =
            eval("var g = (a, b = 2) => a + b; var h = (c = 5) => { return c; }; g(1) + h();");
        assert_eq!(result.unwrap(), crate::OwnedValue::Number(8.0));
    }

    #[test]
    fn test_arrow_parameter_must_be_identifier_or_default() {
        assert!(eval("var g = (a + 1) => a;").is_err());
        assert!(eval("var g = (a += 1) => a;").is_err());
    }

    #[test]
    fn test_rest_parameters_parse_in_every_function_form() {
        for (src, params) in [
            ("function f(...r) {}", vec!["r"]),
            ("(function (a, ...r) {});", vec!["a", "r"]),
            ("(...r) => r;", vec!["r"]),
            ("(a, b = 1, ...r) => r;", vec!["a", "b", "r"]),
        ] {
            let program = Parser::new(src).parse_program().unwrap();
            let (names, body) = match &program.body[0] {
                Statement::FunctionDeclaration(f) => (&f.params, f.body.clone()),
                Statement::Expression(e) => match &e.expression {
                    Expression::Function(f) => (&f.params, f.body.clone()),
                    Expression::Arrow(a) => match &a.body {
                        ArrowBody::Block(body) => (&a.params, body.clone()),
                        ArrowBody::Expression(_) => panic!("{src}: a rest parameter needs a block"),
                    },
                    other => panic!("{src}: {other:?}"),
                },
                other => panic!("{src}: {other:?}"),
            };
            let names: Vec<&str> = names.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, params, "{src}");
            assert!(
                body.iter()
                    .any(|s| matches!(s, Statement::ParameterRest(id) if id.name == *params.last().unwrap())),
                "{src}"
            );
        }
    }

    #[test]
    fn test_rest_parameter_early_errors() {
        for src in [
            "function f(...r, a) {}",
            "function f(...r,) {}",
            "function f(...r = []) {}",
            "function f(a, ...a) {}",
            "function f(...r) { 'use strict'; }",
            "(...r, a) => 1;",
            "(a, ...r = 1) => 1;",
            "(...r);",
            "(a, ...r);",
            "(...r) \n => 1;",
            "({ set s(...v) {} });",
            "(a ...r) => r;",
            "(a = 1 ...r) => r;",
        ] {
            assert!(Parser::new(src).parse_program().is_err(), "{src}");
        }
    }

    fn first_expression(src: &str) -> Expression {
        let program = Parser::new(src).parse_program().expect(src);
        match program.body.into_iter().next() {
            Some(Statement::Expression(stmt)) => stmt.expression,
            other => panic!("{src}: {other:?}"),
        }
    }

    #[test]
    fn test_object_literal_property_forms() {
        let Expression::Object(obj) = first_expression(
            "({a, b: 1, m() {}, get g() {}, set s(v) {}, [k]: 2, get: 3, set() {}});",
        ) else {
            panic!("not an object literal");
        };
        let shapes: Vec<(PropertyKind, bool, bool, bool)> = obj
            .properties
            .iter()
            .map(|p| {
                (
                    p.kind,
                    p.shorthand,
                    p.method,
                    matches!(p.key, PropertyKey::Computed(_)),
                )
            })
            .collect();
        assert_eq!(
            shapes,
            [
                (PropertyKind::Init, true, false, false),
                (PropertyKind::Init, false, false, false),
                (PropertyKind::Init, false, true, false),
                (PropertyKind::Get, false, false, false),
                (PropertyKind::Set, false, false, false),
                (PropertyKind::Init, false, false, true),
                (PropertyKind::Init, false, false, false),
                (PropertyKind::Init, false, true, false),
            ]
        );
    }

    #[test]
    fn test_yield_expressions() {
        let parsed = |src: &str| Parser::new(src).parse_program();
        let Statement::FunctionDeclaration(f) =
            &parsed("function* g() { yield* a; }").unwrap().body[0]
        else {
            panic!("a function declaration");
        };
        assert!(f.is_generator);
        let Statement::Expression(statement) = &f.body[0] else {
            panic!("an expression statement");
        };
        assert!(matches!(
            &statement.expression,
            Expression::Yield(y) if y.delegate && y.argument.is_some()
        ));
        for src in [
            "function* g() { yield; }",
            "function* g() { yield\n1; }",
            "function* g() { [yield, yield 1]; }",
            "function* g() { (yield) ? yield : yield; }",
            "function* g() { f(yield, yield 1); }",
            "function* g() { var o = { yield: 1, [yield]: 2 }; o.yield; }",
            "function* g() { function f(yield) {} var h = function yield() {}; }",
            "function* g() { function* h() { yield; } }",
            "function* g() { () => { var yield; }; }",
            "var o = { *g() { yield 1; }, *[k]() {} };",
            "var yield = 1; yield; yield: ;",
            "function f(yield) { yield = 2; }",
            "function* g() { var of = 1; yield of; yield of + 1; }",
            "function* g() { var { yield: y } = {}; }",
        ] {
            assert!(parsed(src).is_ok(), "{src}");
        }
        for src in [
            "function* g() { var yield; }",
            "function* g() { yield = 1; }",
            "function* g() { yi\\u0065ld; }",
            "function* g() { yield: ; }",
            "function* g() { ({ yield }); }",
            "function* g(yield) {}",
            "function* g(a = yield) {}",
            "function* g() { (a = yield) => 0; }",
            "function* g() { (a = yield 1, b) => 0; }",
            "function* g() { yield\n* 1; }",
            "var g = function* yield() {};",
            "function* g() { function* h(a = yield) {} }",
            "function* g() { var { yield } = {}; }",
            "function* g() { let { yield = 2 } = {}; }",
            "function* g({ yield }) {}",
            "function* g() { var { yi\\u0065ld } = {}; }",
        ] {
            assert!(parsed(src).is_err(), "{src}");
        }
        // A yield in a nested generator's body is no yield of the arrow's
        // parameters.
        assert!(parsed("function* g() { (a = function* () { yield; }) => 0; }").is_ok());
    }

    #[test]
    fn test_async_functions() {
        let parsed = |src: &str| Parser::new(src).parse_program();
        let program = parsed("async function f() { await a; }").unwrap();
        let Statement::FunctionDeclaration(f) = &program.body[0] else {
            panic!("a function declaration");
        };
        assert!(f.is_async && !f.is_generator);
        assert_eq!(f.span.start, 0, "its source starts at `async`");
        let Statement::Expression(statement) = &f.body[0] else {
            panic!("an expression statement");
        };
        assert!(matches!(&statement.expression, Expression::Await(_)));
        let Statement::Expression(statement) = &parsed("x = async (a, b) => a;").unwrap().body[0]
        else {
            panic!("an expression statement");
        };
        let Expression::Assignment(assignment) = &statement.expression else {
            panic!("an assignment");
        };
        assert!(
            matches!(&*assignment.right, Expression::Arrow(a) if a.is_async && a.span.start == 4)
        );
        for src in [
            "async function f() { await 1; await await 2; -await 3; typeof await 4; }",
            "var f = async function () { return await 1; };",
            "async function await() {}",
            "var f = async x => await x, g = async (a, b = 1, ...c) => {};",
            "var f = async () => await 1;",
            "var o = { async m() {}, async [k]() {}, async 'x'() {}, async 1() {}, async get() {} };",
            "var o = { async: 1, async() {}, async };",
            "class C { async m() {} static async s() {} async static() {} async get() {} }",
            "class C { async() {} static async() {} }",
            "async(1, 2); async; async = 1; var async;",
            "async\nfunction f() {}",
            "var a = async\n(1);",
            "async function f() { function g() { var await; } }",
            "async function f() { var g = function await() {}; }",
            "async function f() { () => await; }",
            "function f(await) { await: ; }",
            "async function f() { var o = { await: 1 }; o.await; }",
            "async function f() { (a = async () => await 1) => a; }",
            "f(a, b,); new F(a,); (a, b,) => 1; function g(a,) {}",
            "label: async\nfunction f() {}",
            "async\nx => x;",
            "new async(); new async; new async.b(); new async function () {};",
            "var f = () => {}\n(g)",
            "x => {}\n+ 1",
            "typeof (x => 1); 1 + (x => 1); (x => 1) ? a : b; (async x => 1)();",
            "async function f() { await (x => 1); }",
            "a ? x => 1 : y => 2; a = x => 1, b = y => 2;",
            "({ set x(v) {} }); class C { set x(v) {} }",
            "function* g() { async (a = function* () { yield; }) => 0; }",
        ] {
            assert!(parsed(src).is_ok(), "{src}");
        }
        for src in [
            "async function f() { var await; }",
            "async function f(await) {}",
            "async function f(a = await 1) {}",
            "async function f() { await: ; }",
            "async function f() { ({ await }); }",
            "async function f() { aw\\u0061it 1; }",
            "async function f() { (a = await 1) => a; }",
            "var f = async function await() {};",
            "async (await) => 1;",
            "async (a = await) => 1;",
            "async await => 1;",
            "async (a)\n=> a;",
            "async function* g() {}",
            "var o = { async *m() {} };",
            "class C { async *m() {} }",
            "class C { async constructor() {} }",
            "(a, b,);",
            "f(,);",
            "function g(...a,) {}",
            "(...a,) => 1;",
            "new async () => 0;",
            "new x => 1;",
            "function* g() { async (yield) => 0; }",
            "function* g() { async (x = yield) => 0; }",
            "async function f() { async (x = await 1) => 0; }",
            "({ set x(v,) {} });",
            "class C { set x(v,) {} }",
            "async function f() { await x => 1; }",
            "1 + async x => 1;",
            "typeof async () => 1;",
            "void async x => 1;",
            "typeof x => 1;",
            "1 + x => 1;",
            "!x => 1;",
            "x => {} + 1;",
            "x => {} ? a : b;",
            "x => {}();",
            "x => {}.p;",
            "x => {}++;",
            "x => {} `t`;",
        ] {
            assert!(parsed(src).is_err(), "{src}");
        }
        // `new async()` constructs `async`.
        let program = parsed("new async(1);").unwrap();
        let Statement::Expression(statement) = &program.body[0] else {
            panic!("an expression statement");
        };
        assert!(matches!(
            &statement.expression,
            Expression::New(n) if matches!(&*n.callee, Expression::Identifier(_)) && n.arguments.len() == 1
        ));
        // Nested async arrows are read in linear, not exponential, time.
        let depth = 40;
        let src = format!(
            "var f = {}0{};",
            "async (a = ".repeat(depth),
            ") => 0".repeat(depth)
        );
        let started = std::time::Instant::now();
        assert!(parsed(&src).is_ok());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // An escaped `async` is a name, not the keyword.
        let program = parsed("\\u0061sync\nfunction f() {}").unwrap();
        assert_eq!(program.body.len(), 2);
    }

    #[test]
    fn test_class_syntax() {
        let parsed = |src: &str| Parser::new(src).parse_program();
        // A declaration is `let C = class C ...`.
        let Statement::VariableDeclaration(decl) =
            &parsed("class C extends B { constructor(a) {} static s() {} get g() {} *m() {} }")
                .unwrap()
                .body[0]
        else {
            panic!("a lexical declaration");
        };
        assert_eq!(decl.kind, VariableKind::Let);
        let Some(Expression::Class(class)) = &decl.declarations[0].init else {
            panic!("a class");
        };
        assert_eq!(class.id.as_ref().map(|id| id.name.as_str()), Some("C"));
        assert!(class.super_class.is_some());
        assert_eq!(class.constructor.as_ref().map(|c| c.params.len()), Some(1));
        let shapes: Vec<_> = class
            .members
            .iter()
            .map(|m| (m.kind, m.is_static, m.value.is_generator))
            .collect();
        assert_eq!(
            shapes,
            [
                (PropertyKind::Init, true, false),
                (PropertyKind::Get, false, false),
                (PropertyKind::Init, false, true),
            ]
        );
        for src in [
            "var C = class {};",
            "var C = class extends (a, b) {};",
            "var C = class extends f().g[h] {};",
            "var C = class extends (() => {}) {};",
            "class C { ; m() {} ; ; static() {} get() {} set() {} static static() {} }",
            "class C { 'constructor'() {} static constructor() {} static get constructor() {} }",
            "class C { [a]() {} static [b]() {} get [c]() {} *[d]() {} 1() {} 'x'() {} }",
            "class C { prototype() {} static ['prototype']() {} }",
            "class C { m() { super.x; super[y](); } constructor() { super.z = 1; } }",
            "class C extends B { constructor() { super(); () => super(...a); } }",
            "var o = { m() { return super.x; }, get g() { return super['y']; } };",
            "function f() { super.x; }",
            "new super.x();",
            "class C { get \\u0067et() {} }",
            "(a = class { m() { super.x; } }) => 0;",
            "class C { static *gen() {} }",
        ] {
            assert!(parsed(src).is_ok(), "{src}");
        }
        for src in [
            "class {}",
            "class C { constructor() {} constructor() {} }",
            "class C { get constructor() {} }",
            "class C { *constructor() {} }",
            "class C { static prototype() {} }",
            "class C { static get 'prototype'() {} }",
            "class C extends a = b {}",
            "class C extends a++ {}",
            "class C extends () => {} {}",
            "class C { m() {}, n() {} }",
            "class C { x = 1 }",
            "super;",
            "x = super;",
            "new super();",
            "class C extends B { constructor() { new super(); } }",
        ] {
            assert!(parsed(src).is_err(), "{src}");
        }
    }

    #[test]
    fn test_for_of_head_contextual_keywords() {
        for src in [
            "for (var x o\\u0066 []) ;",
            "for (x o\\u0066 []) ;",
            "var async; for (async of [1]) ;",
            "var let = {}; for (let.x of [1]) ;",
            "var let; for (let of [1]) ;",
        ] {
            assert!(Parser::new(src).parse_program().is_err(), "{src}");
        }
        for src in [
            "var async; for ((async) of [1]) ;",
            "var async; for (async.x of [1]) ;",
            "var async; for (async in {}) ;",
            "var of; for (of of [1]) ;",
            "var let = {}; for (let.x in {}) ;",
            "var let = {}; for ((let).x of [1]) ;",
        ] {
            assert!(Parser::new(src).parse_program().is_ok(), "{src}");
        }
    }

    #[test]
    fn test_object_literal_early_errors() {
        for src in [
            "({m(a, a) {}});",
            "({get g(a) {}});",
            "({set s() {}});",
            "({set s(a, b) {}});",
            "({if});",
            "({m() { 'use strict'; }, n(a = 1) { 'use strict'; }});",
        ] {
            assert!(Parser::new(src).parse_program().is_err(), "{src}");
        }
        // Early errors of a literal that is not a pattern, which the
        // compiler reports once that is known (see the codegen tests).
        for src in [
            "({a = 1});",
            "({__proto__: 1, __proto__: 2});",
            "({__proto__: 1, __proto__() {}});",
            "({__proto__: 1, ['__proto__']: 2});",
            "({__proto__, __proto__: 1});",
            "'use strict'; ({a: 1, a: 2});",
            "({g\\u0065t: 1});",
        ] {
            assert!(Parser::new(src).parse_program().is_ok(), "{src}");
        }
    }

    #[test]
    fn test_template_literal_parts() {
        let Expression::TemplateLiteral(t) = first_expression("`a${1}b${`c${2}`}`;") else {
            panic!("not a template");
        };
        assert_eq!(t.quasis.len(), 3);
        assert_eq!(t.expressions.len(), 2);
        assert!(matches!(t.expressions[1], Expression::TemplateLiteral(_)));
        let Expression::TaggedTemplate(tagged) = first_expression("f.g`\\x`;") else {
            panic!("not a tagged template");
        };
        assert!(matches!(*tagged.tag, Expression::Member(_)));
        assert_eq!(tagged.quasi.quasis[0].cooked, None);
        assert!(Parser::new("`\\x`;").parse_program().is_err());
        assert!(Parser::new("`${1`;").parse_program().is_err());
        assert!(Parser::new("`a").parse_program().is_err());
        assert!(matches!(first_expression("new f`a`;"), Expression::New(_)));
    }

    #[test]
    fn test_new_target_parsing() {
        let Expression::New(outer) = first_expression("new new.target.G();") else {
            panic!("not a new expression");
        };
        assert!(matches!(*outer.callee, Expression::Member(_)));
        assert!(matches!(
            first_expression("new.target;"),
            Expression::NewTarget
        ));
        assert!(Parser::new("new.t\\u0061rget;").parse_program().is_err());
        assert!(Parser::new("new.other;").parse_program().is_err());
        assert!(matches!(
            first_expression("new.target.x;"),
            Expression::Member(_)
        ));
    }

    #[test]
    fn test_parameter_default_with_use_strict_is_rejected() {
        assert!(eval("function f(a = 1) { 'use strict'; return a; }").is_err());
        assert!(eval("var g = (a = 1) => { 'use strict'; return a; };").is_err());
    }

    #[test]
    fn test_parenthesized_arrow_parameters_are_rejected() {
        assert!(eval("var f = ((a) = 1) => a;").is_err());
        assert!(eval("var f = ((a)) => a;").is_err());
        assert!(eval("var f = (b, (a)) => a;").is_err());
        assert!(eval("var f = (a = (1)) => a; f();").is_ok());
        assert!(eval("var f = (a) => ((a)); f(1);").is_ok());
    }

    #[test]
    fn test_async_and_await_are_identifiers() {
        assert!(eval("var async = 1, await = 2; async + await;").is_ok());
        assert!(eval("function async(await) { return await; } async(3);").is_ok());
        assert!(eval("var o = { async: 1 }; o.async;").is_ok());
    }

    #[test]
    fn test_type_assertion_ends_the_postfix_chain() {
        assert!(eval("var x = 1;\n(function () {})").is_ok());
        let mut parser = Parser::new_typescript("var y = x as number\n(function () {})");
        let program = parser.parse_program().unwrap();
        assert_eq!(program.body.len(), 2);
    }

    #[test]
    fn test_long_runs_of_prefix_operators() {
        // The parser reads a long run in a loop; later stages may refuse
        // to nest that deep, but cleanly.
        let source = format!("{}1;", "!".repeat(4000));
        assert!(Parser::new(&source).parse_program().is_ok());
        assert_eq!(
            eval(&format!("{}1;", "!".repeat(100))).unwrap(),
            crate::OwnedValue::Boolean(true)
        );
        assert_eq!(
            eval("var a = 1; - -a + typeof typeof a + ~~a + !!a;").unwrap(),
            crate::OwnedValue::String("1string1true".into())
        );
        assert_eq!(
            eval("var b = 1; ++b; - --b;").unwrap(),
            crate::OwnedValue::Number(-1.0)
        );
        assert!(
            Parser::new(&format!("{}1;", "!".repeat(5000)))
                .parse_program()
                .is_err()
        );
    }

    #[test]
    fn test_arrow_functions_reject_duplicate_parameters() {
        assert!(eval("var f = (a, a) => a;").is_err());
        assert!(eval("var f = (a, b) => a; f(1, 2);").is_ok());
        assert!(eval("function g(a, a) { return a; } g(1, 2);").is_ok());
    }

    #[test]
    fn test_arrow_body_in_a_for_initialiser_follows_the_in_rule() {
        assert!(eval("for (var k = (x) => 'a' in {a: 1}; false;) {}").is_err());
        assert!(eval("for (var k = ((x) => 'a' in {a: 1}); false;) {} 1;").is_ok());
        assert!(eval("var t = (x) => 'a' in {a: 1}; t();").is_ok());
    }

    #[test]
    fn test_regex_literal_may_start_with_equals() {
        assert_eq!(
            eval("/=/.source;").unwrap(),
            crate::OwnedValue::String("=".into())
        );
        assert_eq!(
            eval("var a = 6; a /= 2; a;").unwrap(),
            crate::OwnedValue::Number(3.0)
        );
    }

    #[test]
    fn test_functions_with_defaults_reject_duplicate_parameters() {
        assert!(eval("function f(a = 1, a) {}").is_err());
        assert!(eval("function f(a, a) { return a; } f(1, 2);").is_ok());
    }

    #[test]
    fn test_completion_values_of_statements_without_a_value() {
        // Declarations and empty statements keep the value before them; an
        // `if`, `switch`, `try` or loop without one is `undefined` (ES2015
        // 13.6.7 and others; ES5 kept the value there too).
        use crate::OwnedValue;
        for (source, expected) in [
            ("1; var x;", OwnedValue::Number(1.0)),
            ("1; ;", OwnedValue::Number(1.0)),
            ("1; function f() {}", OwnedValue::Number(1.0)),
            ("1; { var y = 2; ; }", OwnedValue::Number(1.0)),
            ("{ 2; var z; }", OwnedValue::Number(2.0)),
            ("1; debugger;", OwnedValue::Number(1.0)),
            ("var w = 5;", OwnedValue::Undefined),
            ("", OwnedValue::Undefined),
            ("1; 2;", OwnedValue::Number(2.0)),
            ("1; if (1) {}", OwnedValue::Undefined),
            ("1; if (0) 2;", OwnedValue::Undefined),
            ("1; if (0) 2; else 3;", OwnedValue::Number(3.0)),
            ("1; while (0) {}", OwnedValue::Undefined),
            ("1; for (var i = 0; i < 3; i++) i;", OwnedValue::Number(2.0)),
            ("1; do { break; } while (1);", OwnedValue::Undefined),
            (
                "3; try { throw 1 } catch (e) { var c; }",
                OwnedValue::Undefined,
            ),
            ("3; try { 4 } finally { 5 }", OwnedValue::Number(4.0)),
            ("1; switch (1) {}", OwnedValue::Undefined),
            ("1; with ({}) {}", OwnedValue::Undefined),
            (
                "2; do { 3; if (1) break; } while (0);",
                OwnedValue::Undefined,
            ),
            ("1; l: var x;", OwnedValue::Number(1.0)),
            ("1; switch (1) { case 1: 2; }", OwnedValue::Number(2.0)),
            ("1; (function () { 9; })();", OwnedValue::Undefined),
            ("if (0) 1;", OwnedValue::Undefined),
            ("try { 1; throw 0 } catch (e) {}", OwnedValue::Undefined),
            ("0; try { 1; throw 0 } catch (e) {}", OwnedValue::Undefined),
            (
                "0; try { while (1) { 1; throw 0 } } catch (e) { var z; }",
                OwnedValue::Undefined,
            ),
            (
                "0; try { 1; throw 0 } catch (e) { 2 }",
                OwnedValue::Number(2.0),
            ),
            (
                "eval('1; try { 2; throw 0 } catch (e) {}')",
                OwnedValue::Undefined,
            ),
            (
                "l: try { 1 } finally { 2; break l; }",
                OwnedValue::Number(2.0),
            ),
            (
                "0; l: try { 1 } finally { break l; }",
                OwnedValue::Undefined,
            ),
            (
                "for (var i = 0; i < 2; i++) { try { i } finally { continue; } }",
                OwnedValue::Undefined,
            ),
            ("try { 1 } finally { 2 }", OwnedValue::Number(1.0)),
            (
                "m: { l: try { 1 } finally { try { 2 } finally { 3; break m; } } }",
                OwnedValue::Number(3.0),
            ),
            (
                "l: try { 1 } finally { for (;;) { 4; break; } 5; break l; }",
                OwnedValue::Number(5.0),
            ),
            (
                "0; try { l: try { 1 } finally { 2; break l; } throw 9 } catch (e) {}",
                OwnedValue::Undefined,
            ),
        ] {
            assert_eq!(eval(source).unwrap(), expected, "{source:?}");
        }
    }

    #[test]
    fn test_try_statements_reuse_their_hidden_slots() {
        let mut source = String::new();
        for _ in 0..100 {
            source.push_str("try { 1 } catch (e) { 2 } finally { 3 } ");
        }
        let program = Parser::new(&source).parse_program().unwrap();
        let script = crate::compiler::Compiler::new()
            .compile_script(&program)
            .unwrap();
        // The completion value, a saved value and a finally block's value,
        // and the catch parameters.
        assert!(script.local_count < 110, "{}", script.local_count);
        assert_eq!(eval(&source).unwrap(), crate::OwnedValue::Number(1.0));
    }

    #[test]
    fn test_switch_rejects_a_second_default_clause() {
        let err = Parser::new("switch (x) { default: break; case 1: default: }")
            .parse_program()
            .unwrap_err();
        assert!(format!("{err:?}").contains("More than one default clause"));
        assert!(
            Parser::new("switch (x) { case 1: default: case 2: }")
                .parse_program()
                .is_ok()
        );
    }

    #[test]
    fn test_set_strict_applies_strict_rules_from_the_start() {
        assert!(Parser::new("010").parse_program().is_ok());
        let mut strict = Parser::new("010");
        strict.set_strict(true);
        assert!(strict.parse_program().is_err());
        let mut sloppy = Parser::new("010");
        sloppy.set_strict(false);
        assert!(sloppy.parse_program().is_ok());
    }

    #[test]
    fn test_escaped_reserved_word_is_only_a_property_name() {
        for src in [
            r"o.\u0069f = 1;",
            r"({ d\u0065fault: 1, get \u0069n() { return 1; } });",
            r"o.cl\u0061ss;",
        ] {
            assert!(Parser::new(src).parse_program().is_ok(), "{src}");
        }
        for src in [
            r"var \u0069f = 1;",
            r"\u0069f (x) {}",
            r"v\u0061r x;",
            r"x = \u0074rue;",
        ] {
            assert!(Parser::new(src).parse_program().is_err(), "{src}");
        }
    }
}
