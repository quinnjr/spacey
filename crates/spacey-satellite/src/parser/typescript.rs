//! TypeScript parsing support and documentation.
//!
//! This module documents the TypeScript parsing extensions in `parser.rs`.
//! TypeScript syntax is handled by parsing and skipping type annotations,
//! producing a standard JavaScript AST.
//!
//! ## Approach: Type Erasure
//!
//! Unlike traditional TypeScript tooling that transpiles `.ts` to `.js`,
//! Spacey **natively parses TypeScript** by:
//! 1. Recognizing TypeScript-specific tokens (lexer extensions)
//! 2. Parsing type syntax and skipping it (parser extensions)
//! 3. Outputting the same AST as if parsing JavaScript
//!
//! ## Supported TypeScript Features
//!
//! ### Type Annotations (Skipped)
//!
//! ```typescript
//! let x: number = 42;
//! function add(a: number, b: number): number { return a + b; }
//! const fn: (x: number) => number = (x) => x * 2;
//! ```
//!
//! ### Type Declarations (Skipped entirely)
//!
//! ```typescript
//! type ID = string | number;
//! interface User { name: string; age: number; }
//! ```
//!
//! ### Generics (Skipped)
//!
//! ```typescript
//! function identity<T>(x: T): T { return x; }
//! class Box<T> { value: T; }
//! ```
//!
//! ### Type Assertions (Converted)
//!
//! ```typescript
//! const x = value as string;  // Becomes: const x = value;
//! const y = <string>value;    // Becomes: const y = value;
//! ```
//!
//! ### Enums (Compiled to Objects)
//!
//! ```typescript
//! enum Color { Red, Green, Blue }
//! ```
//! Becomes:
//! ```javascript
//! var Color = {};
//! Color[Color["Red"] = 0] = "Red";
//! Color[Color["Green"] = 1] = "Green";
//! Color[Color["Blue"] = 2] = "Blue";
//! ```
//!
//! ### Access Modifiers (Skipped)
//!
//! ```typescript
//! class Foo {
//!     private x: number;
//!     public y: string;
//!     protected z: boolean;
//! }
//! ```
//!
//! ### Decorators (Skipped)
//!
//! ```typescript
//! @decorator
//! class Foo {
//!     @readonly
//!     prop: number;
//! }
//! ```
//!
//! ## Parser Methods
//!
//! | Method | Purpose |
//! |--------|---------|
//! | `skip_type_annotation` | Skip `: type` after identifiers |
//! | `skip_type_parameters` | Skip `<T, U>` generic parameters |
//! | `skip_type_arguments` | Skip `<number, string>` type arguments |
//! | `skip_type` | Skip a complete type expression |
//! | `skip_type_alias` | Skip `type Foo = ...;` |
//! | `skip_interface` | Skip `interface Foo { ... }` |
//! | `skip_declare_statement` | Skip `declare ...` ambient declarations |
//! | `parse_namespace_declaration` | Lower `namespace Foo { ... }` to JavaScript |
//! | `skip_decorators` | Skip `@decorator` annotations |
//! | `skip_access_modifiers` | Skip `public/private/protected` |
//! | `parse_enum_declaration` | Convert enum to JavaScript |
//!
//! ## Type Syntax Complexity
//!
//! The parser handles these type constructs:
//!
//! - Union types: `string | number`
//! - Intersection types: `A & B`
//! - Array types: `number[]`, `Array<number>`
//! - Tuple types: `[string, number]`
//! - Object types: `{ x: number; y: string }`
//! - Function types: `(x: number) => string`
//! - Conditional types: `T extends U ? X : Y`
//! - Mapped types: `{ [K in keyof T]: ... }`
//! - Index signatures: `{ [key: string]: number }`
//! - Literal types: `'foo' | 'bar'`, `1 | 2 | 3`

// This module serves as documentation. The actual implementation is in parser.rs.
// Future refactoring could move TypeScript parsing methods here.

#[cfg(test)]
mod tests {
    use crate::ast::{Program, Statement};
    use crate::parser::Parser;

    fn parse_ts(src: &str) -> Program {
        let mut parser = Parser::new_typescript(src);
        parser.parse_program().expect("Should parse")
    }

    #[test]
    fn test_parse_ts_variable_annotation() {
        let program = parse_ts("let x: number = 42;");
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::VariableDeclaration(_)));
    }

    #[test]
    fn test_parse_ts_function_types() {
        let program = parse_ts("function add(a: number, b: number): number { return a + b; }");
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::FunctionDeclaration(_)));
    }

    #[test]
    fn test_parse_ts_generic_function() {
        let program = parse_ts("function identity<T>(x: T): T { return x; }");
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::FunctionDeclaration(_)));
    }

    #[test]
    fn test_parse_ts_type_alias_skipped() {
        let program = parse_ts("type ID = string | number;");
        // Type aliases are skipped, producing Empty statement
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::Empty));
    }

    #[test]
    fn test_parse_ts_interface_skipped() {
        let program = parse_ts("interface User { name: string; age: number; }");
        // Interfaces are skipped, producing Empty statement
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::Empty));
    }

    #[test]
    fn test_parse_ts_declare_skipped() {
        let program = parse_ts("declare const x: number;");
        // Declare statements are skipped
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::Empty));
    }

    #[test]
    fn test_parse_ts_namespace_lowered_to_block() {
        let program = parse_ts("namespace Utils { export function helper() {} }");
        // `var Utils; (function (Utils) { ... })(Utils || (Utils = {}));`
        assert_eq!(program.body.len(), 1);
        let Statement::Block(block) = &program.body[0] else {
            panic!("expected a block, got {:?}", program.body[0]);
        };
        assert!(matches!(block.body[0], Statement::VariableDeclaration(_)));
        assert!(matches!(block.body[1], Statement::Expression(_)));
    }

    #[test]
    fn test_parse_ts_optional_param() {
        let program = parse_ts("function greet(name?: string) { }");
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::FunctionDeclaration(_)));
    }

    #[test]
    fn test_parse_ts_array_type() {
        let program = parse_ts("let arr: number[] = [];");
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::VariableDeclaration(_)));
    }

    #[test]
    fn test_parse_ts_union_type() {
        let program = parse_ts("let value: string | number = 'hello';");
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::VariableDeclaration(_)));
    }

    #[test]
    fn test_parse_ts_intersection_type() {
        let program = parse_ts("let obj: A & B = {};");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_ts_object_type() {
        let program = parse_ts("let obj: { x: number; y: string } = { x: 1, y: 'a' };");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_ts_function_type() {
        let program = parse_ts("let fn: (x: number) => string = (x) => x.toString();");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_ts_enum() {
        let program = parse_ts("enum Color { Red, Green, Blue }");
        assert_eq!(program.body.len(), 1);
        // Enums are compiled to a block with var + assignment statements
        assert!(matches!(program.body[0], Statement::Block(_)));
    }

    #[test]
    fn test_parse_ts_string_enum() {
        let program = parse_ts("enum Status { Active = 'active', Inactive = 'inactive' }");
        assert_eq!(program.body.len(), 1);
        // String enums also become blocks
        assert!(matches!(program.body[0], Statement::Block(_)));
    }

    #[test]
    fn test_parse_ts_mixed_with_js() {
        let program = parse_ts(
            r#"
            type ID = number;
            interface User { name: string; }

            function greet(name: string): void {
                console.log('Hello, ' + name);
            }

            greet('World');
        "#,
        );
        // Should have: Empty (type), Empty (interface), FunctionDecl, Expression
        assert!(program.body.len() >= 2);
    }

    #[test]
    fn test_parse_ts_as_assertion() {
        let program = parse_ts("let x = value as string;");
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::VariableDeclaration(_)));
    }

    #[test]
    fn test_parse_ts_multiple_generics() {
        let program = parse_ts("function map<T, U>(arr: T[], fn: (x: T) => U): U[] { return []; }");
        assert_eq!(program.body.len(), 1);
        assert!(matches!(program.body[0], Statement::FunctionDeclaration(_)));
    }

    #[test]
    fn test_parse_ts_readonly() {
        let program = parse_ts("let arr: readonly number[] = [1, 2, 3];");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_ts_tuple() {
        // Tuple types are a complex TypeScript feature
        // The parser skips them as type annotations
        let program = parse_ts("let tuple = ['a', 1];"); // Without type annotation
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_parse_ts_literal_type() {
        let program = parse_ts("let dir: 'north' | 'south' | 'east' | 'west' = 'north';");
        assert_eq!(program.body.len(), 1);
    }

    #[test]
    fn test_set_typescript_mode_relexes_leading_type_keyword() {
        // `new` lexes the first token before the mode is switched on.
        let mut parser = Parser::new("type ID = number; interface A {}");
        parser.set_typescript_mode(true);
        let program = parser.parse_program().expect("Should parse");
        assert_eq!(program.body.len(), 2);
        assert!(matches!(program.body[0], Statement::Empty));
        assert!(matches!(program.body[1], Statement::Empty));
    }

    #[test]
    fn test_set_typescript_mode_off_relexes_leading_type_as_identifier() {
        let mut parser = Parser::new_typescript("type = 1;");
        parser.set_typescript_mode(false);
        let program = parser.parse_program().expect("Should parse");
        assert!(matches!(program.body[0], Statement::Expression(_)));
    }

    #[test]
    fn test_set_typescript_mode_mid_parse_applies_to_later_tokens() {
        // Mid-parse, the current token (`0`) is already lexed; the mode
        // applies from the token after it.
        let mut parser = Parser::new("var a = 1; 0; type B = number;");
        parser.parse_statement().expect("Should parse");
        parser.set_typescript_mode(true);
        let rest = parser.parse_program().expect("Should parse");
        assert_eq!(rest.body.len(), 2);
        assert!(matches!(rest.body[0], Statement::Expression(_)));
        assert!(matches!(rest.body[1], Statement::Empty));
    }

    #[test]
    fn test_set_typescript_mode_same_mode_keeps_current_token() {
        // Setting the mode the parser already has must not lex again.
        let mut parser = Parser::new_typescript("type A = number;");
        parser.set_typescript_mode(true);
        let program = parser.parse_program().expect("Should parse");
        assert!(matches!(program.body[0], Statement::Empty));
    }

    #[test]
    fn test_set_typescript_mode_off_mid_parse_lexes_type_as_identifier() {
        let mut parser = Parser::new_typescript("let a: number = 1; 0; type = 2;");
        parser.parse_statement().expect("Should parse");
        parser.set_typescript_mode(false);
        let rest = parser.parse_program().expect("Should parse");
        assert_eq!(rest.body.len(), 2);
        assert!(matches!(rest.body[1], Statement::Expression(_)));
    }
}

/// TypeScript syntax evaluated end to end, so the erased or lowered program
/// is checked by what it does.
#[cfg(test)]
mod eval_tests {
    use crate::{Engine, Error, OwnedValue};

    /// Asserts that less than `seconds` passed since `started`: a bound on
    /// the parser's cost, which a run under GC zeal, collecting at every
    /// allocation of the program run after it, does not measure.
    fn assert_fast(started: std::time::Instant, seconds: u64) {
        let took = started.elapsed();
        if !cfg!(spacey_gc_zeal) {
            assert!(
                took < std::time::Duration::from_secs(seconds),
                "took {took:?}"
            );
        }
    }

    fn eval_ts(source: &str) -> Result<OwnedValue, Error> {
        Engine::new().eval_typescript(source)
    }

    fn number(source: &str) -> f64 {
        match eval_ts(source) {
            Ok(OwnedValue::Number(n)) => n,
            other => panic!("{source}: expected a number, got {other:?}"),
        }
    }

    #[test]
    fn test_namespace_exported_const_is_a_property() {
        assert_eq!(number("namespace N { export const a = 1; } N.a;"), 1.0);
    }

    #[test]
    fn test_namespace_catch_pattern_defaults_see_the_pattern() {
        assert_eq!(
            number(
                "namespace N { export var a = 1; export var r = 0; \
                 try { throw { a: 2 }; } catch ({ a, b = a }) { r = b; } } N.r;"
            ),
            2.0
        );
    }

    #[test]
    fn test_namespace_exported_function_is_callable() {
        assert_eq!(
            number("namespace N { export function f() { return 2; } } N.f();"),
            2.0
        );
    }

    #[test]
    fn test_namespace_unexported_names_stay_private() {
        assert_eq!(
            number(
                "namespace N { const hidden = 1; export var v = hidden + 1; } \
                 N.v + (typeof N.hidden === 'undefined' ? 0 : 100);"
            ),
            2.0
        );
    }

    #[test]
    fn test_namespace_dotted_name_nests_objects() {
        assert_eq!(
            number("namespace A.B { export function f() { return 3; } } A.B.f();"),
            3.0
        );
    }

    #[test]
    fn test_namespace_declarations_merge() {
        assert_eq!(
            number(
                "namespace N { export const a = 1; } namespace N { export const b = 2; } \
                 N.a + N.b;"
            ),
            3.0
        );
    }

    #[test]
    fn test_namespace_exported_nested_namespace_and_enum() {
        assert_eq!(
            number(
                "namespace Outer { export namespace Inner { export const x = 4; } \
                 export enum E { A, B } } Outer.Inner.x + Outer.E.B;"
            ),
            5.0
        );
    }

    #[test]
    fn test_namespace_exported_function_sees_its_namespace() {
        assert_eq!(
            number(
                "namespace N { export const base = 10; \
                 export function add(n: number): number { return N.base + n; } } N.add(5);"
            ),
            15.0
        );
    }

    #[test]
    fn test_typescript_keywords_are_identifiers_in_bindings() {
        assert_eq!(
            number(
                "var type = 1, is = 2, namespace = 3, declare = 4, readonly = 5, \
                 keyof = 6, any = 7; type + is + namespace + declare + readonly + keyof + any;"
            ),
            28.0
        );
    }

    #[test]
    fn test_typescript_keywords_are_identifiers_as_parameters() {
        assert_eq!(
            number("function f(type: number, is: number) { return type * is; } f(3, 4);"),
            12.0
        );
    }

    #[test]
    fn test_type_keyword_starts_an_assignment_when_not_an_alias() {
        assert_eq!(number("var type = 1; type = 5; type;"), 5.0);
    }

    #[test]
    fn test_type_keyword_before_a_newline_is_an_identifier() {
        assert_eq!(number("var type = 2, Foo = 3; type\nFoo;"), 3.0);
    }

    #[test]
    fn test_angle_bracket_assertion_is_erased() {
        assert_eq!(number("var x = <number>(1 + 1); x;"), 2.0);
    }

    #[test]
    fn test_this_parameter_is_erased() {
        assert_eq!(
            number("function f(this: any, a: number) { return a; } f(3);"),
            3.0
        );
    }

    #[test]
    fn test_arrow_parameter_and_return_annotations_are_erased() {
        assert_eq!(
            number("var g = (a: number, b?: number): number => a * 2; g(4);"),
            8.0
        );
    }

    #[test]
    fn test_type_predicate_return_type_is_erased() {
        assert_eq!(
            number(
                "function isS(x: unknown): x is string { return typeof x === 'string'; } \
                 isS('a') ? 1 : 0;"
            ),
            1.0
        );
    }

    #[test]
    fn test_tuple_type_is_erased() {
        assert_eq!(
            number("var t: [string, number, ...boolean[]] = ['a', 1]; t[1];"),
            1.0
        );
    }

    #[test]
    fn test_satisfies_is_erased() {
        assert_eq!(number("var s = (1 + 1) satisfies number; s;"), 2.0);
    }

    #[test]
    fn test_generic_arrow_function_type_parameters_are_erased() {
        assert_eq!(number("var id = <T,>(x: T): T => x; id(6);"), 6.0);
    }

    #[test]
    fn test_asserts_return_type_is_erased() {
        assert_eq!(
            number(
                "function check(x: unknown): asserts x is number { if (typeof x !== 'number') \
                 { throw new Error('no'); } } check(1); 1;"
            ),
            1.0
        );
    }

    #[test]
    fn test_nested_generic_assertion_is_erased() {
        assert_eq!(number("var a = <Array<number>>[7]; a[0];"), 7.0);
    }

    #[test]
    fn test_nested_parentheses_are_not_reparsed_exponentially() {
        // Each `(` is first tried as a typed arrow function; without
        // remembering the failures this took minutes at this depth.
        let depth = 40;
        let source = format!("{}1{};", "(a = ".repeat(depth), ")".repeat(depth));
        let started = std::time::Instant::now();
        assert_eq!(number(&source), 1.0);
        assert_fast(started, 5);
    }

    #[test]
    fn test_typed_arrow_parameter_defaults() {
        assert_eq!(
            number("var g = (a: number = 4, b?: number): number => a; g();"),
            4.0
        );
    }

    #[test]
    fn test_typed_arrow_body_error_is_reported() {
        let error = eval_ts("var g = (a: number) => { var = 1; };").unwrap_err();
        assert!(!error.to_string().contains("RightParen"), "{error}");
    }

    #[test]
    fn test_conditional_consequent_is_not_an_arrow_with_return_type() {
        assert_eq!(
            number("var c = false, a = 1, b = 2; var r = c ? (a) : b => 9; r(0);"),
            9.0
        );
        assert_eq!(
            number("var c = true; var r = c ? (a): number => a : null; r(3);"),
            3.0
        );
        assert_eq!(
            number(
                "var c = true; var f = c ? g((a): number => a) : 0; function g(h) { return h(5); } f;"
            ),
            5.0
        );
    }

    #[test]
    fn test_import_alias_is_a_variable() {
        assert_eq!(
            number(
                "namespace A.B { export const x = 8; } import X = A.B; \
                 namespace N { export import Y = A.B; } X.x + N.Y.x;"
            ),
            16.0
        );
    }

    #[test]
    fn test_import_require_is_rejected() {
        assert!(eval_ts("import fs = require('fs');").is_err());
    }

    #[test]
    fn test_typed_arrow_inside_arrow_block_in_conditional_consequent() {
        assert_eq!(
            number(
                "var c = true; var f = c ? x => { var g = (a): number => a; return g(3); } \
                 : null; f(0);"
            ),
            3.0
        );
    }

    #[test]
    fn test_namespace_exported_nested_namespaces_merge() {
        assert_eq!(
            number(
                "namespace O { export namespace I { export const a = 1; } } \
                 namespace O { export namespace I { export const b = 2; } } O.I.a + O.I.b;"
            ),
            3.0
        );
    }

    #[test]
    fn test_enums_merge() {
        assert_eq!(
            number(
                "namespace N { export enum E { A, B } } namespace N { export enum E { C = 2 } } \
                 enum T { X } enum T { Y = 1 } N.E.A + N.E.C + T.X + T.Y;"
            ),
            3.0
        );
    }

    #[test]
    fn test_namespace_merged_declaration_sees_earlier_exports() {
        assert_eq!(
            number(
                "namespace N { export const a = 1; export function f() { return 10; } } \
                 namespace N { export const b = a + f(); } N.b;"
            ),
            11.0
        );
    }

    #[test]
    fn test_namespace_exported_variable_is_live() {
        assert_eq!(
            number(
                "namespace N { export var count = 0; export function inc() { count++; } \
                 export function get() { return count; } } \
                 N.inc(); N.inc(); N.count = N.count + 10; N.get();"
            ),
            12.0
        );
    }

    #[test]
    fn test_namespace_local_names_shadow_exports() {
        assert_eq!(
            number(
                "namespace N { export var x = 1; \
                 export function f(x: number) { return x; } \
                 export function g() { var x = 5; return x; } \
                 export function h() { try { throw 7; } catch (x) { return x; } } } \
                 N.f(2) + N.g() + N.h() + N.x;"
            ),
            15.0
        );
    }

    #[test]
    fn test_module_keyword_declares_a_namespace() {
        assert_eq!(number("module M { export const v = 4; } M.v;"), 4.0);
        assert_eq!(number("var module = 2; module;"), 2.0);
    }

    #[test]
    fn test_as_after_a_newline_starts_a_new_statement() {
        // `as` on the next line is not an assertion: ASI ends `var o = 1`.
        assert_eq!(number("var as = 5; var o = 1\nas;"), 5.0);
    }

    #[test]
    fn test_typed_rest_parameters_gather_the_arguments() {
        assert_eq!(
            number("var g = (a: number, ...args: number[]): number => args.length; g(1, 2, 3);"),
            2.0
        );
        assert_eq!(
            number("function f(...args: any[]) { return args[1]; } f(4, 5);"),
            5.0
        );
    }

    #[test]
    fn test_namespace_sees_exports_of_later_declarations() {
        assert_eq!(
            number(
                "namespace N { export function f() { return x + g(); } } \
                 namespace N { export var x = 1; export function g() { return 6; } } N.f();"
            ),
            7.0
        );
    }

    #[test]
    fn test_namespace_parameter_cannot_be_shadowed() {
        assert_eq!(
            number(
                "namespace N { export var x = 1; \
                 export function f(N) { return x; } \
                 export function g() { var N = 5; return x; } \
                 export function h() { return [1].map(function (N) { return x; })[0]; } } \
                 namespace N { try { throw 0; } catch (N) { N = x; } } \
                 N.f(5) + N.g() + N.h();"
            ),
            3.0
        );
    }

    #[test]
    fn test_namespace_nested_namespace_with_the_same_name() {
        assert_eq!(
            number(
                "namespace N { export var x = 1; function f() { return x; } \
                 export namespace N { export var v = 2; } export var w = 3; \
                 export var r = f(); } N.w + N.r + N.N.v;"
            ),
            6.0
        );
    }

    #[test]
    fn test_namespace_dotted_name_exports_inner_namespace() {
        assert_eq!(
            number("namespace A.B { export var x = 7; } namespace A { export var y = B.x; } A.y;"),
            7.0
        );
    }

    #[test]
    fn test_namespace_unexported_nested_namespaces_stay_separate() {
        assert_eq!(
            number(
                "var x = 5; namespace A { namespace B { export var x = 1; } } \
                 namespace A { namespace B { export function f() { return x; } } \
                 export var g = B.f; } A.g();"
            ),
            5.0
        );
    }

    #[test]
    fn test_namespace_use_strict_directive_with_exported_function() {
        assert_eq!(
            number(
                "namespace N { 'use strict'; export function f() { return this === undefined; } } \
                 N.f.call(undefined) ? 1 : 0;"
            ),
            1.0
        );
    }

    #[test]
    fn test_namespace_export_declare_is_qualified() {
        assert_eq!(
            number(
                "namespace N { export declare var x: number; export declare function d(): void; \
                 export function f() { return x; } } N.x = 4; N.f();"
            ),
            4.0
        );
    }

    #[test]
    fn test_function_overload_signatures_are_erased() {
        assert_eq!(
            number(
                "function f(a: string): number; function f(a: number): number; \
                 function f(a: any): number { return 9; } f(1);"
            ),
            9.0
        );
    }

    #[test]
    fn test_modifier_keywords_as_parameter_names() {
        assert_eq!(
            number("function f(readonly: number, public) { return readonly + public; } f(1, 2);"),
            3.0
        );
    }

    #[test]
    fn test_const_enum_is_lowered() {
        assert_eq!(number("const enum E { A = 2, B } E.B;"), 3.0);
    }

    #[test]
    fn test_non_null_assertion_respects_asi() {
        assert_eq!(number("var x = 1, y = false; var r = x\n!y; r;"), 1.0);
    }

    #[test]
    fn test_typed_arrow_attempt_does_not_lower_the_nesting_limit() {
        let depth = 25;
        let source = format!(
            "var a = 1; var r = {}1{}; r;",
            "(a, (a = ".repeat(depth),
            "))".repeat(depth)
        );
        let (t, j) = (eval_ts(&source), crate::Engine::new().eval(&source));
        assert!(t.is_ok() == j.is_ok(), "ts {t:?} js {j:?}");
    }

    #[test]
    fn test_namespace_exported_const_enum() {
        assert_eq!(
            number(
                "namespace N { export const enum E { A = 1 } } \
                 namespace N { export var v = E.A; } N.E.A + N.v;"
            ),
            2.0
        );
    }

    #[test]
    fn test_namespace_export_declare_forms() {
        assert_eq!(
            number(
                // As `tsc`, the block refers to what it declares by its
                // bare name: here the global `D`, and `K` and `E` undeclared.
                "var D = { v: 3 }; namespace N { export declare const enum C { A } \
                 export declare namespace D { var v: number; } \
                 export declare class K {} export declare enum E { X } \
                 export function f() { return D.v + (typeof K) .length + (typeof E).length; } } \
                 N.f();"
            ),
            21.0
        );
    }

    #[test]
    fn test_rest_parameters_in_erased_signatures() {
        assert_eq!(
            number(
                "function f(...a: number[]): number; function f(): number { return arguments.length; } \
                 namespace N { export declare function g(...a: any[]): void; } \
                 interface I { m(...a: any[]): void } f(1, 2, 3);"
            ),
            3.0
        );
    }

    #[test]
    fn test_import_alias_of_a_type_is_harmless() {
        assert_eq!(
            number("declare namespace D { interface X {} } import X = D.X; var v: X = null; 1;"),
            1.0
        );
        assert_eq!(
            number("var A = { B: null }; import Y = A.B.C; typeof Y === 'undefined' ? 1 : 0;"),
            1.0
        );
    }

    #[test]
    fn test_exported_function_is_assigned_after_its_declaration() {
        assert_eq!(
            eval_ts(
                "namespace N { var g = N.f; export function f() {} export var r = typeof g; } N.r;"
            )
            .unwrap(),
            OwnedValue::String("undefined".into())
        );
    }

    #[test]
    fn test_namespace_of_types_is_erased() {
        assert_eq!(
            eval_ts("namespace T { export interface X {} namespace U { type Y = 1; } } typeof T;")
                .unwrap(),
            OwnedValue::String("undefined".into())
        );
    }

    #[test]
    fn test_namespace_use_strict_applies_to_octal_literals() {
        assert!(eval_ts("namespace N { 'use strict'; var s = 07; }").is_err());
        assert!(eval_ts("namespace N { var s = 07; } namespace M { 'use strict'; } 1;").is_ok());
    }

    #[test]
    fn test_merging_many_namespace_declarations_is_fast() {
        let source: String = (0..3000)
            .map(|i| format!("namespace N {{ export var v{i} = {i}; }}"))
            .collect::<String>()
            + "N.v2999;";
        let started = std::time::Instant::now();
        assert_eq!(number(&source), 2999.0);
        assert_fast(started, 20);
    }

    #[test]
    fn test_enum_members_refer_to_each_other() {
        assert_eq!(
            number(
                "namespace N { export var A = 10; export enum E { A = 1, B = A * 2, C } } \
                 enum F { X = 3, Y = -2, Z } N.E.B * 10 + N.E.C + F.Z * 100 + F[3].length;"
            ),
            -76.0
        );
    }

    #[test]
    fn test_interface_members_of_every_kind() {
        assert_eq!(
            number(
                "interface I { m(a: any): void; type: string; readonly [k: string]: any; \
                 (x: number): string; new (x: number): I; get v(): number; set v(n: number); \
                 g<T>(this: I, type: T): asserts type is T; f: (type: string, ...r: any[]) => void } \
                 type M = { readonly [K in keyof I]-?: I[K] }; 1;"
            ),
            1.0
        );
    }

    #[test]
    fn test_generic_calls_are_erased() {
        assert_eq!(
            number(
                "function f(x) { return x; } function C(v) { this.v = v; } \
                 var a = 1, b = 2, c = 3; var lt = a < b; \
                 f<number>(4) + new C<string>(5).v + f<Array<number>>(1) + (lt ? 1 : 0);"
            ),
            11.0
        );
    }

    /// Runs `f` on a thread with a stack large enough to reach the parser's
    /// own nesting limit, as the engine's callers do.
    fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn test_defaults_nested_past_the_limit_fail_fast() {
        // Where the stack budget ends depends on frame sizes, which differ
        // between debug and release builds: shallower nestings may parse,
        // the deepest cannot, and none takes long.
        let started = std::time::Instant::now();
        for depth in [60, 200, 20_000] {
            let source = format!("{}1{};", "(a = ".repeat(depth), ")".repeat(depth));
            match eval_ts(&source) {
                Ok(value) => {
                    assert!(depth < 20_000, "depth {depth} parsed");
                    assert_eq!(value, OwnedValue::Number(1.0));
                }
                Err(Error::SyntaxError(message)) => assert_eq!(message, "nesting too deep"),
                Err(other) => panic!("depth {depth}: {other:?}"),
            }
        }
        assert_fast(started, 5);
    }

    #[test]
    fn test_long_chains_in_namespaces_and_enums_do_not_overflow() {
        on_big_stack(|| {
            let chain = vec!["x"; 3000].join("+");
            let namespace = format!("namespace N {{ export var x = 1; var y = {chain}; }} 1;");
            let chain = vec!["A"; 3000].join("+");
            let enumeration = format!("enum E {{ A = 1, B = {chain} }} E.B;");
            for source in [namespace, enumeration] {
                // Parsed as outside a namespace: either result, but no abort.
                let _ = Engine::new().eval_typescript(&source);
            }
        });
    }

    #[test]
    fn test_dotted_namespace_sees_outer_exports() {
        assert_eq!(
            number(
                "namespace A { export var y = 1; export namespace C { export var q = 2; } } \
                 namespace A.B { export var z = y + C.q; } A.B.z;"
            ),
            3.0
        );
    }

    #[test]
    fn test_same_named_inner_namespaces_merge_within_one_parent() {
        assert_eq!(
            eval_ts(
                "namespace Outer { namespace Inner { export var a = 1; } \
                 namespace Inner { export var b = typeof a; } export var r = Inner.b; } Outer.r;"
            )
            .unwrap(),
            OwnedValue::String("number".into())
        );
    }

    #[test]
    fn test_enum_members_of_earlier_declarations() {
        assert_eq!(number("enum E { A = 1 } enum E { B = A + 1 } E.B;"), 2.0);
    }

    #[test]
    fn test_less_than_chains_stay_linear() {
        let chain = vec!["a"; 2000].join("<");
        let source = format!("var a = 1; var r = String({chain}<2); r.length;");
        let started = std::time::Instant::now();
        let ts = eval_ts(&source);
        assert_fast(started, 5);
        assert_eq!(ts, Engine::new().eval(&source), "TS and JS agree");
    }

    #[test]
    fn test_template_literal_types_are_erased() {
        assert_eq!(
            number("type L = `a${string}`; var l: `x${number}` | 'y' = 'y'; l.length;"),
            1.0
        );
    }

    #[test]
    fn test_declare_const_enum_members_are_usable() {
        assert_eq!(
            number(
                "declare const enum E { A = 1, B } \
                 namespace N { export declare const enum F { X = 5 } export var v = F.X; } \
                 E.A + E.B + N.v + N.F.X;"
            ),
            13.0
        );
    }

    #[test]
    fn test_deeply_nested_template_types_do_not_overflow() {
        let depth = 60_000;
        let source = format!(
            "var v: {}string{} = 1; v;",
            "`${".repeat(depth),
            "}`".repeat(depth)
        );
        assert_eq!(number(&source), 1.0);
    }

    #[test]
    fn test_template_types_skip_strings_and_comments_in_substitutions() {
        assert_eq!(
            number("var v: `a${ /* ` } */ 'x}' | \"`\" // `\n }b` = 1; v;"),
            1.0
        );
    }

    #[test]
    fn test_same_named_enums_in_different_functions_stay_apart() {
        assert_eq!(
            eval_ts(
                "var A = 5; function f() { enum E { A = 1 } return E.A; } \
                 function g() { enum E { B = A } return E.B; } f() + ',' + g();"
            )
            .unwrap(),
            OwnedValue::String("1,5".into())
        );
        assert_eq!(
            number(
                "enum E { A = 1 } function g() { var A = 7; enum E { B = A } return E.B; } g();"
            ),
            7.0
        );
        assert_eq!(
            number("var A = 3; { enum E { A = 1 } } { enum E { B = A } } 1;"),
            1.0
        );
    }

    #[test]
    fn test_same_named_namespaces_in_different_functions_stay_apart() {
        assert_eq!(
            number(
                "var x = 9; function f() { namespace N { export var x = 1; } return N.x; } \
                 function g() { namespace N { export var y = x; } return N.y; } f() + g();"
            ),
            10.0
        );
    }

    #[test]
    fn test_parenthesized_types() {
        assert_eq!(
            number(
                "type A = { a: 1 }; type B = { b: 2 }; \
                 var v: (string | number)[] = [1]; var w: (A & B) | (Array<number>) = [2]; \
                 var f = (x: (string | number)): number => +x; v[0] + w[0] + f(3);"
            ),
            6.0
        );
    }

    #[test]
    fn test_const_assertions() {
        assert_eq!(
            number("var a = ['x', 'y'] as const; var b = <const>[1]; a.length + b[0];"),
            3.0
        );
    }

    #[test]
    fn test_more_type_forms() {
        assert_eq!(
            number(
                "let x: -1 | 1 = -1; let f: <T>(y: T) => T = (y) => y; \
                 let c: new <T>() => object; let d: abstract new () => object; \
                 type K = abstract new () => object; x + f(3);"
            ),
            2.0
        );
    }

    #[test]
    fn test_catch_annotation_and_definite_assignment() {
        assert_eq!(
            number(
                "let x!: number; x = 2; try { throw 1; } catch (e: unknown) { x += e as number; } x;"
            ),
            3.0
        );
    }

    #[test]
    fn test_keyword_labels_in_break_and_continue() {
        assert_eq!(
            number(
                "var n = 0; type: for (;;) { module: for (;;) { n++; if (n > 2) { break type; } continue type; } } n;"
            ),
            3.0
        );
    }

    #[test]
    fn test_type_alias_must_end_its_statement() {
        assert!(eval_ts("type T = number 5").is_err());
        assert_eq!(number("type T = number\n5"), 5.0);
    }

    #[test]
    fn test_new_with_type_arguments_and_no_arguments() {
        assert_eq!(
            number(
                "function C() { this.v = 4; } var c = new C<number>; var d = new C<number>\n(c.v); d.v;"
            ),
            4.0
        );
    }

    #[test]
    fn test_nesting_out_of_stack_in_a_tried_reading_is_reported() {
        on_big_stack(|| {
            let depth = 2000;
            let source = format!(
                "{}1{};",
                "(x = (y: number) => ".repeat(depth),
                ")".repeat(depth)
            );
            match Engine::new().eval_typescript(&source) {
                Err(Error::SyntaxError(message)) => assert_eq!(message, "nesting too deep"),
                other => panic!("expected nesting too deep, got {other:?}"),
            }
        });
    }

    #[test]
    fn test_type_parameter_modifiers_and_unique_symbol() {
        assert_eq!(
            number(
                "function f<const T, in out U, out>(x: T): T { return x; } \
                 declare const s: unique symbol; var u: unique; f<number, 1, 2>(4);"
            ),
            4.0
        );
    }

    #[test]
    fn test_long_dotted_names_fail_fast() {
        let started = std::time::Instant::now();
        let path = vec!["A"; 20_000].join(".");
        assert!(eval_ts(&format!("var A = {{}}; import X = {path}; 1;")).is_err());
        assert!(eval_ts(&format!("namespace {path} {{ export var x = 1; }} 1;")).is_err());
        assert_fast(started, 5);
    }

    #[test]
    fn test_import_alias_of_a_long_path() {
        let path = vec!["A"; 200].join(".");
        let source = format!("var A: any = {{}}; A.A = A; import X = {path}; X === A;");
        assert_eq!(eval_ts(&source).unwrap(), OwnedValue::Boolean(true));
        assert_eq!(
            eval_ts("var A: any = { B: null }; import X = A.B.C; typeof X;").unwrap(),
            OwnedValue::String("undefined".into())
        );
    }

    #[test]
    fn test_namespace_exporting_an_uninitialised_variable_is_instantiated() {
        assert_eq!(
            number("namespace N { export var count: number; } N.count = 1; N.count;"),
            1.0
        );
        assert_eq!(
            eval_ts("namespace N { export var x: number; } 'x' in N;").unwrap(),
            OwnedValue::Boolean(false)
        );
    }

    #[test]
    fn test_block_function_shadows_namespace_export_as_it_is_scoped() {
        let body = "export let v = 1; { function v() {} } export const w = typeof v;";
        // Strict code keeps the function in its block; otherwise Annex
        // B.3.3 also gives the body a `var` of its name, unless a `let`
        // between them forbids it.
        for (source, expected) in [
            (
                format!("'use strict'; namespace N {{ {body} }} N.w"),
                "number",
            ),
            (
                format!("namespace N {{ 'use strict'; {body} }} N.w"),
                "number",
            ),
            (format!("namespace N {{ {body} }} N.w"), "function"),
            (
                "namespace N { export let v = 1; { let v; { function v() {} } } \
                 export const w = typeof v; } N.w"
                    .to_owned(),
                "number",
            ),
            (
                "namespace N { export let v = 1; export function f() { 'use strict'; \
                 { function v() {} } return typeof v; } } N.f()"
                    .to_owned(),
                "number",
            ),
            (
                "namespace N { export let v = 1; \
                 export function f(a = function () { { function v() {} } return typeof v; }) \
                 { 'use strict'; return a(); } } N.f()"
                    .to_owned(),
                "number",
            ),
            (
                "namespace N { export let v = 1; export let w = ''; \
                 { function v() {} w = typeof v; } } N.w"
                    .to_owned(),
                "function",
            ),
            (
                "'use strict'; namespace N { export let v = 1; export let w = ''; \
                 switch (1) { case 1: function v() {} w = typeof v; } } N.w"
                    .to_owned(),
                "function",
            ),
        ] {
            assert_eq!(
                eval_ts(&source).unwrap(),
                OwnedValue::String(expected.into()),
                "{source}"
            );
        }
    }

    #[test]
    fn test_block_functions_hide_constants_from_enum_values() {
        for (source, expected) in [
            (
                "const k = 3; var r; { function k() {} enum F { B = k } r = typeof F.B; } r",
                "function",
            ),
            (
                "const k = 3; var r; { enum F { B = k } r = typeof F.B; function k() {} } r",
                "function",
            ),
            (
                "const k = 3; var r; switch (1) { case 1: function k() {} \
                 enum F { B = k } r = typeof F.B; } r",
                "function",
            ),
            (
                "enum E { A = 1 } var r; { function E() {} \
                 enum F { B = E['A'] } r = typeof F.B; } r",
                "undefined",
            ),
            // Outside the block the constant is seen again.
            (
                "const k = 3; { function k() {} } enum F { B = k } typeof F.B + F[3]",
                "numberB",
            ),
            // A block that does not declare the name sees it too.
            (
                "const k = 3; var r; { let j = 1; enum F { B = k } r = F[3]; } r",
                "B",
            ),
        ] {
            assert_eq!(
                eval_ts(source).unwrap(),
                OwnedValue::String(expected.into()),
                "{source}"
            );
        }
    }

    #[test]
    fn test_namespace_in_a_block_is_a_var() {
        for (source, expected) in [
            ("{ namespace M { export let q = 4; } } M.q", 4.0),
            ("{ namespace M { export let q = 4; } eval('M.q'); }", 4.0),
            (
                "{ var M = { a: 1 }; namespace M { export let q = 4; } M.a + M.q; }",
                5.0,
            ),
            (
                "for (let i = 0; i < 1; i++) namespace M { export let q = 4; } M.q",
                4.0,
            ),
            // At the top level of a body, functions are `var`-scoped too.
            (
                "function M() { return 1; } namespace M { export let q = 4; } M.q + M()",
                5.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
        // It may not cross a `let`, `const` or block function of its name,
        // as no `var` may. `tsc` allows no namespace in a block at all.
        for source in [
            "let M = {}; namespace M { export let q = 4; }",
            "{ const M = {}; namespace M { export let q = 4; } }",
            "{ let M = 1; { namespace M { export let q = 4; } } }",
            "{ let M = 1; if (1) namespace M { export let q = 4; } }",
            "{ function M() {} namespace M { export let q = 4; } }",
            "switch (1) { case 1: function M() {} namespace M { export let q = 4; } }",
        ] {
            assert!(
                matches!(eval_ts(source), Err(Error::SyntaxError(_))),
                "{source}"
            );
        }
    }

    #[test]
    fn test_many_declarations_of_one_enum_stay_linear() {
        let source: String = (0..20_000)
            .map(|i| format!("enum E {{ A{i} = {i} }}\n"))
            .collect();
        let started = std::time::Instant::now();
        assert!(eval_ts(&format!("{source}E.A19999;")).is_ok());
        assert_fast(started, 10);
    }

    #[test]
    fn test_declare_without_semicolons() {
        assert_eq!(
            number("declare var process: any\nvar count = 0\ncount = count + 1\ncount"),
            1.0
        );
        assert_eq!(
            number(
                "declare var x: { a: number }, y: { b: string };\n\
                 declare function f(a: string): void\ndeclare let z: number\n\
                 declare type T = number\ndeclare interface I { a: 1 }\n\
                 declare namespace D { var q: number }\n2"
            ),
            2.0
        );
    }

    #[test]
    fn test_array_type_does_not_cross_a_line_break() {
        assert_eq!(number("var v: number\n[1, 2].length"), 2.0);
    }

    #[test]
    fn test_type_predicates_patterns_and_infer_constraints_in_types() {
        assert_eq!(
            number(
                "var t: (x: number) => x is 5; var u: (x: any) => asserts x; \
                 var p: ({ a }: { a: number }, [b]: number[]) => void; \
                 var o: ({ a: number })[] = []; \
                 type F<T> = T extends [infer U extends string] ? U : never; \
                 type G<T> = T extends infer U extends string ? U : never; 3"
            ),
            3.0
        );
    }

    #[test]
    fn test_enum_string_constants_have_no_reverse_mapping() {
        assert_eq!(
            eval_ts("enum E { A = 'a' + 'b', B = A, C = A + 1 } Object.keys(E).join();").unwrap(),
            OwnedValue::String("A,B,C".into())
        );
        assert_eq!(
            eval_ts("enum E { A = 1 + 1 } Object.keys(E).join();").unwrap(),
            OwnedValue::String("2,A".into())
        );
    }

    #[test]
    fn test_enum_declaration_leaves_no_value() {
        assert_eq!(eval_ts("enum E { A }").unwrap(), OwnedValue::Undefined);
    }

    #[test]
    fn test_running_out_of_stack_in_a_tried_reading_never_changes_meaning() {
        on_big_stack(|| {
            // Somewhere in this range the typed-arrow attempt runs out of
            // stack inside `f<Object>(1)` while the plain reading does not.
            for depth in (50..400).step_by(7) {
                let source = format!(
                    "function f(v) {{ return 'called'; }} var a; String({}f<Object>(1){});",
                    "(a = ".repeat(depth),
                    ")".repeat(depth)
                );
                match Engine::new().eval_typescript(&source) {
                    Ok(value) => assert_eq!(value, OwnedValue::String("called".into())),
                    Err(Error::SyntaxError(message)) => assert_eq!(message, "nesting too deep"),
                    Err(other) => panic!("unexpected error {other:?}"),
                }
            }
        });
    }

    #[test]
    fn test_destructuring_parameters_in_signatures() {
        assert_eq!(
            number(
                "declare function df({ a, b }: { a: number; b: number }): void; \
                 interface I { m({ a }: { a: number }): void } \
                 type T = { m([a, b]: number[]): void }; \
                 function ov({ a }: { a: number }): number; function ov(o) { return o.a; } \
                 ov({ a: 5 });"
            ),
            5.0
        );
        // With a body, too, now that patterns are read (ES2015 slice 3).
        assert_eq!(
            number(
                "function g({ a }: { a: number }, [b]: number[] = [2], ...[c]: number[]) \
                 { return a + b + c; } \
                 g({ a: 1 }, undefined, 4);"
            ),
            7.0
        );
        assert_eq!(
            number(
                "let f = ({ a }: { a: number }, [b]: number[]): number => a + b; f({ a: 1 }, [2]);"
            ),
            3.0
        );
    }

    #[test]
    fn test_set_typescript_mode_reads_async_and_let_as_names() {
        for source in [
            "var async = 1; async + 1;",
            "async + 1;",
            "var await = 2; await;",
        ] {
            let mut parser = crate::parser::Parser::new(source);
            parser.set_typescript_mode(true);
            assert!(parser.parse_program().is_ok(), "{source}");
        }
    }

    #[test]
    fn test_empty_types_are_rejected() {
        assert!(eval_ts("var x: = 5;").is_err());
        assert!(eval_ts("let y: ;").is_err());
        assert!(eval_ts("1 as ;").is_err());
        assert_eq!(
            number("type T =\n  | 'a'\n  | 'b';\ntype U = & { a: 1 };\n1"),
            1.0
        );
    }

    #[test]
    fn test_typeof_this_type() {
        assert_eq!(number("let t: typeof this; 1"), 1.0);
    }

    #[test]
    fn test_enum_string_members_across_declarations_and_enums() {
        assert_eq!(
            eval_ts(
                "enum E { A = 'a' } enum E { B = A } enum F { C = E.A, D = E.B + 'x' } \
                 Object.keys(E).join() + '/' + Object.keys(F).join();"
            )
            .unwrap(),
            OwnedValue::String("A,B/C,D".into())
        );
    }

    #[test]
    fn test_dotted_namespace_with_a_large_body_is_qualified_once() {
        let names: Vec<String> = (0..48).map(|i| format!("A{i}")).collect();
        let body = "x = x + 1;\n".repeat(50_000);
        let source = format!(
            "namespace {} {{ export var x = 0; {body} }} {}.x;",
            names.join("."),
            names.join(".")
        );
        let started = std::time::Instant::now();
        assert_eq!(number(&source), 50_000.0);
        assert_fast(started, 10);
    }

    #[test]
    fn test_multi_line_template_type_ends_at_its_backtick() {
        assert_eq!(number("var v: `a\nb`\n[1, 2].length"), 2.0);
    }

    #[test]
    fn test_enum_string_constants_resolve_through_scopes() {
        let cases = [
            (
                "namespace App { export enum Kind { A = 'a' } export namespace Sub { \
                 export enum K2 { B = Kind.A } } } Object.keys(App.Sub.K2).join();",
                "B",
            ),
            (
                "enum E { A = 'a' } namespace N { enum F { B = E.A } \
                 export var k = Object.keys(F).join(); } N.k;",
                "B",
            ),
            (
                "function f() { enum E { A = 'a' } function g() { enum F { B = E.A } \
                 return Object.keys(F).join(); } return g(); } f();",
                "B",
            ),
            // `tsc` 5: in `E.A`, `E` is the enum; in `E["A"]`, the parameter.
            (
                "enum E { A = 'a' } function g(E: any) { enum F { B = E.A } \
                 return Object.keys(F).join(); } g({ A: 'z' });",
                "B",
            ),
            (
                "enum E { A = 'a' } function g(E: any) { enum F { B = E['A'] } \
                 return Object.keys(F).join(); } g({ A: 'z' });",
                "B,z",
            ),
            (
                "enum A { X = 'x' } enum B { Y = A['X'] } String(B['x']);",
                "undefined",
            ),
            (
                "enum E { A = 's', B = E['A'] } String(E['s']);",
                "undefined",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(
                eval_ts(source).unwrap(),
                OwnedValue::String(expected.into()),
                "{source}"
            );
        }
    }

    #[test]
    fn test_enum_constants_are_folded() {
        assert_eq!(
            eval_ts(
                "enum E { A = 1 << 3, B = A | 1, C = ~B, D = -A % 3, S = 'n' + A } \
                 [E.A, E.B, E.C, E.D, E.S, E[9]].join();"
            )
            .unwrap(),
            OwnedValue::String("8,9,-10,-2,n8,B".into())
        );
    }

    #[test]
    fn test_same_named_nested_namespaces_keep_their_own_objects() {
        for (source, expected) in [
            (
                "namespace A { export var x = 1; export namespace A { export var y = x; } } A.A.y;",
                1.0,
            ),
            (
                "namespace A { export var x = 1; export namespace A { export function g() { return x } } } A.A.g();",
                1.0,
            ),
            (
                "namespace A { export var y = 2 } namespace A.A { export var z = y } A.A.z;",
                2.0,
            ),
            (
                "namespace A { export var x = 1; export namespace B { export namespace A { \
                 export var y = x; } } } A.B.A.y;",
                1.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_enum_initialiser_function_parameter_named_like_the_enum() {
        assert_eq!(
            number("enum E { A = 1, B = (function (E) { return A; })(0) } E.B;"),
            1.0
        );
    }

    #[test]
    fn test_ambient_enum_members_fold_into_other_enums() {
        assert_eq!(
            number("declare enum D { X = 1 } enum E { A = D.X } E.A;"),
            1.0
        );
        assert_eq!(
            number(
                "namespace N { export declare enum D { X = 2 } export enum E { A = D.X + 1 } } N.E.A;"
            ),
            3.0
        );
    }

    #[test]
    fn test_rarer_type_forms() {
        assert_eq!(
            number(
                "type C = 1n | -1n; function a(this: any): asserts this {} \
                 function b(this: any): asserts this is object {} \
                 declare const x = 1; var o = { y: 1 }; var t: typeof o.y; \
                 function f<T>(v: T) { return v; } var g: typeof f<number>; 4"
            ),
            4.0
        );
    }

    #[test]
    fn test_hoisted_declarations_hide_enums_in_constants_by_value_only() {
        // `tsc` 5: a variable or function hides an outer enum in `E["A"]`,
        // wherever in the function it is declared, but not in `E.A`.
        for (source, expected) in [
            (
                "enum E { A = 1 } function f() { if (true) { var E = {A: 7} } \
                 enum F { B = E['A'] } return F.B } f();",
                7.0,
            ),
            (
                "enum E { A = 1 } function f() { if (true) { var E = {A: 7} } \
                 enum F { B = E.A } return F.B } f();",
                1.0,
            ),
            (
                "enum E { A = 1 } function h() { enum F { B = E['A'] } function E() {} \
                 return F.B === undefined ? 5 : 6 } h();",
                5.0,
            ),
            (
                "enum E { A = 1 } function g() { enum F { B = E.A } return F.B; \
                 var E = { A: 2 }; } g();",
                1.0,
            ),
            (
                "enum E { A = 1 } function k() { enum F { B = E.A } return F.B } k();",
                1.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
        assert!(
            eval_ts(
                "enum E { A = 1 } function g() { enum F { B = E['A'] } var E = { A: 9 }; \
                 return F.B } g();"
            )
            .is_err()
        );
    }

    #[test]
    fn test_namespace_exports_hide_enums_in_constants() {
        for (source, expected) in [
            // A value another declaration exports hides it in `E["A"]`.
            (
                "enum E { A = 1 } namespace N { export var E = { A: 9 }; } \
                 namespace N { enum F { B = E['A'] } export var r = F.B } N.r;",
                9.0,
            ),
            (
                "enum E { A = 1 } namespace N { export var E = { A: 9 }; } \
                 namespace N { enum F { B = E.A } export var r = F.B } N.r;",
                1.0,
            ),
            // A namespace or an enum it exports hides it in either form.
            (
                "enum E { A = 1 } namespace N { export namespace E { export var A = 9 } } \
                 namespace N { enum F { B = E.A } export var r = F.B } N.r;",
                9.0,
            ),
            (
                "enum E { A = 1 } namespace N { export enum E { A = 4 } } \
                 namespace N { enum F { B = E.A } export var r = F.B } N.r;",
                4.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
        assert!(
            eval_ts(
                "enum E { A = 1 } namespace N { enum F { B = E['A'] } export var r = F.B } \
                 namespace N { export var E = { A: 9 }; } N.r;"
            )
            .is_err()
        );
    }

    #[test]
    fn test_import_aliases_resolve_to_their_enums_in_constants() {
        for (source, expected) in [
            (
                "namespace N { export enum E { A = 's' } } import X = N.E; \
                 enum F { B = X.A } Object.keys(F).join();",
                "B",
            ),
            (
                "namespace N { export enum E { A = 's' } } import X = N.E; import Y = X; \
                 enum F { B = Y['A'] } Object.keys(F).join();",
                "B",
            ),
            (
                "enum E { A = 's' } namespace M { export var E = { A: 't' }; } \
                 function f() { import E = M.E; enum F { B = E.A } return Object.keys(F).join(); } f();",
                "B,t",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
        // An alias of itself is followed only so far, and is not constant.
        assert!(matches!(
            eval_ts("import Z = Z; enum F { B = Z.A }"),
            Err(crate::Error::TypeError(_))
        ));
    }

    #[test]
    fn test_block_enums_are_their_own() {
        let cases = [
            ("enum E { A } { enum E { B } } E[0];", "A"),
            ("enum E { A } { enum E { B } var r = E[0]; } r;", "B"),
            (
                "function f() { let E = 7; if (true) { enum E { A } } return String(E) } f();",
                "7",
            ),
            (
                "var r = []; for (var i = 0; i < 2; i++) { enum E { A } r.push(E) } \
                 String(r[0] !== r[1]);",
                "true",
            ),
            (
                "{ enum E { A = 3 } enum E { B = A + 1 } var s = E.B + ',' + E[4]; } s;",
                "4,B",
            ),
            (
                "{ enum E { A } function g() { return E[0] } var t = g(); } t;",
                "A",
            ),
            (
                "{ enum E { A } { let E = 'inner'; var u = E; } } u;",
                "inner",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(
                eval_ts(source).unwrap(),
                OwnedValue::String(expected.into()),
                "{source}"
            );
        }
    }

    #[test]
    fn test_trailing_commas_in_parameters_and_arguments() {
        assert_eq!(
            number(
                "function f(x: number, y: number,) { return x + y } \
                 var g = (x: number,) => x; var h = (x,) => x; f(1, 2,) + g(3,) + h(4)"
            ),
            10.0
        );
    }

    #[test]
    fn test_keyword_types_take_no_type_arguments() {
        assert_eq!(
            eval_ts("var x: any = 1; String(x as number < 2);").unwrap(),
            OwnedValue::String("true".into())
        );
        assert_eq!(
            eval_ts("var y: any = 'a'; String(y as string > 'b');").unwrap(),
            OwnedValue::String("false".into())
        );
    }

    #[test]
    fn test_long_less_than_chains() {
        let mut source = String::from("var a = 1, b = 2; String(a");
        // As long as plain JavaScript reads: type arguments are not tried
        // past a nesting limit of their own.
        for _ in 0..1000 {
            source.push_str(" < b");
        }
        source.push_str(");");
        let result = on_big_stack(move || eval_ts(&source));
        assert_eq!(result.unwrap(), OwnedValue::String("true".into()));
    }

    #[test]
    fn test_erased_declarations_keep_the_completion_value() {
        assert_eq!(
            number(
                // A namespace runs code, as `tsc` emits it: it goes first.
                "namespace Q { export var q = 1 } 1; type T = number; \
                 interface I { a: T } declare var d: any; \
                 function f(x: number): number; function f(x: any) { return x } \
                 import R = Q.q;"
            ),
            1.0
        );
    }

    #[test]
    fn test_namespaces_hide_enums_in_constants() {
        for (source, expected) in [
            (
                "enum E { A = 1 } namespace N { namespace E { export var A = 14; } \
                 enum F { X = E.A } export var r = F.X; } N.r;",
                14.0,
            ),
            (
                "enum E { A = 1 } function f() { namespace E { export var A = 14; } \
                 enum F { X = E.A } return F.X; } f();",
                14.0,
            ),
            (
                "namespace N { export enum E { A = 6 } } enum F { X = N.E.A } F[6] === 'X' ? 1 : 0;",
                1.0,
            ),
            (
                "enum E { A = 2 } namespace E { export var b = 1; } enum F { X = E.A } F[2] === 'X' ? 1 : 0;",
                1.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
        assert!(
            eval_ts(
                "enum E { A = 1 } namespace N { enum F { X = E.A } export var r = F.X; \
                 namespace E { export var A = 11; } } N.r;"
            )
            .is_err()
        );
    }

    #[test]
    fn test_dotted_namespaces_see_outer_exports_in_constants() {
        for (source, expected) in [
            (
                "enum E { A = 1 } namespace N { export enum E { A = 5 } } \
                 namespace N.M { enum F { X = E.A } export var r = F.X; } N.M.r;",
                5.0,
            ),
            (
                "enum E { A = 1 } namespace N { export var E = { A: 6 }; } \
                 namespace N.M { enum F { X = E['A'] } export var r = F.X; } N.M.r;",
                6.0,
            ),
            (
                "enum E { A = 1 } namespace N { export var E = { A: 6 }; } \
                 namespace N.M { enum F { X = E.A } export var r = F.X; } N.M.r;",
                1.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_many_enums_in_one_block_parse_in_linear_time() {
        let mut source = String::from("{ ");
        for i in 0..10_000 {
            source.push_str(&format!("enum E{i} {{ A }} "));
        }
        for i in 0..10_000 {
            source.push_str(&format!("E{i}.A; "));
        }
        source.push_str("} 1");
        let started = std::time::Instant::now();
        assert_eq!(number(&source), 1.0);
        assert_fast(started, 10);
    }

    #[test]
    fn test_namespaces_are_instantiated_as_tsc_decides() {
        for (source, expected) in [
            (
                "namespace N { export declare var x: number; } typeof N;",
                "object",
            ),
            ("namespace N { ; } typeof N;", "object"),
            ("namespace N { declare var y: number; } typeof N;", "object"),
            (
                "namespace N { interface I {} type T = 1; } typeof N;",
                "undefined",
            ),
            ("namespace N { import X = Math; } typeof N;", "undefined"),
            (
                "namespace N { namespace M { interface I {} } } typeof N;",
                "undefined",
            ),
            (
                "namespace N { namespace M { var z = 1; } } typeof N;",
                "object",
            ),
            (
                "namespace N { export import X = Math; } typeof N.X;",
                "object",
            ),
        ] {
            assert_eq!(
                eval_ts(source).unwrap(),
                OwnedValue::String(expected.into()),
                "{source}"
            );
        }
    }

    #[test]
    fn test_enum_member_after_a_string_member_needs_a_value() {
        assert!(eval_ts("enum E { A = 's', B }").is_err());
        assert_eq!(number("enum E { A = 's', B = 2 } E.B;"), 2.0);
        assert_eq!(number("var v = 3; enum E { A = v, B } E.B;"), 4.0);
    }

    #[test]
    fn test_enum_negative_zero_is_written_zero() {
        assert_eq!(number("enum E { A = -0 } 1 / E.A;"), f64::INFINITY);
    }

    #[test]
    fn test_for_in_variable_rejects_a_type_annotation() {
        assert!(eval_ts("var o = {}; for (var k: string in o) {}").is_err());
        assert_eq!(
            number("var o = { a: 1 }; var n = 0; for (var k in o) { n++ } n;"),
            1.0
        );
        assert_eq!(number("for (var i: number = 0; i < 2; i++) {} i;"), 2.0);
    }

    #[test]
    fn test_use_strict_with_parameter_defaults_is_allowed() {
        assert_eq!(
            number(
                "function f(a = 1) { 'use strict'; return a; } \
                 var g = (b = 2) => { 'use strict'; return b; }; f() + g();"
            ),
            3.0
        );
    }

    #[test]
    fn test_exported_import_aliases_resolve_across_declarations() {
        for (source, expected) in [
            // Chains of aliases, in any order and across declarations.
            (
                "enum Y { A = 100 } namespace M { export enum E { A = 1 } } \
                 namespace N { export import X = Y; } namespace N { export import Y = M.E; } \
                 namespace N { export enum F { B = X.A } } N.F.B;",
                1.0,
            ),
            (
                "enum Y { A = 100 } namespace M { export enum E { A = 1 } } \
                 namespace N { export import X = Y; export import Y = M.E; } \
                 namespace N { export enum F { B = X.A } } N.F.B;",
                1.0,
            ),
            (
                "enum Z { A = 100 } namespace M { export enum E { A = 1 } } \
                 namespace N { export import X = Y; export import Y = Z; export import Z = M.E; } \
                 namespace N { export enum F { B = X.A } } N.F.B;",
                1.0,
            ),
            (
                "namespace M { export enum E { A = 's' } } \
                 namespace N { export import X = Y; export import Y = M.E; } \
                 enum G { B = N.X.A } G.B === 's' && G['s'] === undefined ? 1 : 0;",
                1.0,
            ),
            // What an alias names is found where it is declared.
            (
                "namespace L { export enum E { A = 1 } } \
                 namespace N { namespace L { export enum E { A = 7 } } export import X = L.E; } \
                 namespace N { export enum F { B = X.A, C } } N.F.B * 10 + N.F.C;",
                78.0,
            ),
            (
                "namespace M { export enum E { A = 2 } } namespace N { export import X = M.E; } \
                 namespace N { namespace M { export enum E { A = 5 } } export enum F { B = X.A } } N.F.B;",
                2.0,
            ),
            (
                "namespace N { export import X = N.G; export enum G { A = 's' } } \
                 namespace N { export enum F { B = X.A } } N.F.B === 's' && N.F['s'] === undefined ? 1 : 0;",
                1.0,
            ),
            (
                "enum X { A = 1 } namespace M { export enum E { A = 2 } } \
                 namespace N { export import X = M.E; } \
                 namespace N { export enum F { B = X.A } } N.F.B;",
                2.0,
            ),
            (
                "enum X { A = 1 } namespace M { export enum E { A = 2 } } \
                 namespace N { export import X = M.E; } \
                 namespace N.Q { export enum F { B = X.A } } N.Q.F.B;",
                2.0,
            ),
            (
                "enum X { A = 1 } namespace M { export enum E { A = 's' } } \
                 namespace N { export enum F { B = X.A } } \
                 namespace N { export import X = M.E; } N.F.B === 's' && N.F['s'] === undefined ? 1 : 0;",
                1.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_alias_chains_resolve_in_linear_time() {
        let mut source = String::from(
            "namespace N { export enum E { A = 1 } } namespace N { export import L0 = N; } ",
        );
        for i in 1..16 {
            let previous = i - 1;
            source.push_str(&format!(
                "namespace N {{ export import L{i} = L{previous}.L{previous}; }} "
            ));
        }
        source.push_str("enum G { ");
        for i in 0..300 {
            source.push_str(&format!("M{i} = N.L15.E.A, "));
        }
        source.push_str("} G.M0;");
        let started = std::time::Instant::now();
        // However many aliases a name's lookup would take, it follows only
        // so many, and the value is then not constant.
        assert_eq!(number(&source), 1.0);
        assert_fast(started, 5);
    }

    #[test]
    fn test_alias_to_a_namespace_declared_further_on_folds() {
        assert_eq!(
            eval_ts(
                "namespace N { export import X = E; namespace E { export enum A { Q = 't' } } } \
                 namespace N { export enum G { B = X.A.Q } } [N.G.B, N.G['t']] + '';"
            )
            .unwrap(),
            OwnedValue::String("t,".into())
        );
    }

    #[test]
    fn test_function_enums_fold_enums_declared_further_on() {
        for (source, expected) in [
            (
                "function f() { enum F { X = E.S } return F; } enum E { S = 's' } \
                 var r = f(); [r.X, r['s']] + '';",
                "s,",
            ),
            (
                "namespace M { export function f() { enum F { X = N.E.A } return F; } \
                 namespace N { export enum E { A = 'a' } } } var q = M.f(); [q.X, q['a']] + '';",
                "a,",
            ),
            (
                "function g() { enum F { X = E.N + 1 } return F.X; } enum E { N = 4 } String(g());",
                "5",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_types_only_namespaces_do_not_hide_enums_as_values() {
        for (source, expected) in [
            (
                "enum E { S = 's' } namespace M { export enum G { X = E['S'] } \
                 namespace E { export type T = 1 } } [M.G.X, M.G['s']] + '';",
                "s,",
            ),
            (
                "enum E { S = 's' } namespace M { namespace E { export type T = 1 } \
                 export enum G { X = E['S'] } } [M.G.X, M.G['s']] + '';",
                "s,",
            ),
            (
                "enum E { S = 's' } namespace M { namespace E { export var S = 't' } \
                 export enum G { X = E['S'] } } [M.G.X, M.G['t']] + '';",
                "t,X",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_declared_values_hide_enums_as_values() {
        for (source, expected) in [
            (
                "var E = { S: 's' }; enum E2 { S = 's' } \
                 namespace M { declare var E2: any; export enum G { X = E2['S'] } } \
                 [M.G.X, M.G['s']] + '';",
                // Not folded: `E2` is the declared variable, which at run
                // time is the global one.
                "s,X",
            ),
            (
                "enum E { S = 's' } namespace M { export enum G { X = E['S'] } \
                 declare function E(): void; } [M.G.X, M.G['s']] + '';",
                "s,X",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_ambient_namespace_enums_fold_into_other_enums() {
        for (source, expected) in [
            (
                "declare namespace D { export const enum E { A = 1, B = A << 3 } } \
                 enum F { X = D.E.B } String(F.X);",
                "8",
            ),
            (
                "declare namespace D { enum E { A = 'a' } } enum F { X = D.E.A } \
                 [F.X, F['a']] + '';",
                "a,",
            ),
            (
                "declare namespace D.Q { export enum E { A = 2 } } enum F { X = D.Q.E.A } String(F.X);",
                "2",
            ),
            (
                "declare module D { export var v: number\n export enum E { A = 3 } \
                 export class C { m(): void; } interface I { x: { y: number } } \
                 namespace Inner { enum K { Z = 4 } } } \
                 enum F { X = D.E.A, Y = D.Inner.K.Z } String(F.X + F.Y);",
                "7",
            ),
            ("declare namespace T { type X = 1 } typeof T;", "undefined"),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_deeply_nested_ambient_namespaces_fail_cleanly() {
        let mut source = String::from("declare namespace D ");
        for _ in 0..50_000 {
            source.push_str("{ namespace N ");
        }
        source.push_str("{ ");
        for _ in 0..50_001 {
            source.push('}');
        }
        let result = on_big_stack(move || eval_ts(&source));
        assert!(
            matches!(&result, Err(crate::Error::SyntaxError(message)) if message.contains("nesting too deep")),
            "{result:?}"
        );
    }

    #[test]
    fn test_declarations_skip_template_literal_and_generic_types() {
        for source in [
            "declare namespace D { type S = `a${string}` } 1;",
            "declare namespace D { function f(x: `a${string}`): void } 1;",
            "declare class C { x: `a${string}` } 1;",
            "declare abstract class C { x: `a${string}` } 1;",
            "namespace N { export declare class C { x: `a${string}` } } 1;",
            "declare module 'm' { type S = `a${string}` } 1;",
            "declare global { type S = `a${string}` } 1;",
            "declare class C<T extends { a: number }> { m(): void } 1;",
            "declare class C<T extends A<{ a: number }>> extends B<T> { m(): Map<string, Set<T>>; } 1;",
            "declare namespace D { class C<T extends { a: number }> { m(): void } export enum E { A = 1 } } 1;",
        ] {
            assert_eq!(number(source), 1.0, "{source}");
        }
    }

    #[test]
    fn test_ambient_const_enums_number_their_members() {
        for (source, expected) in [
            (
                "declare namespace N { export const enum D { A, B } } enum E { X = N.D.B } E.X;",
                1.0,
            ),
            (
                "declare module N { const enum D { A = 4, B } } enum E { X = N.D.B } E.X;",
                5.0,
            ),
            (
                "namespace M { export declare namespace Q { const enum D { A, B } } } \
                 enum E { X = M.Q.D.B } E.X;",
                1.0,
            ),
            (
                "declare const enum D { A = 2, B } enum E { X = D.B } E.X;",
                3.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_ambient_namespaces_with_nested_values_hide_enums_as_values() {
        for source in [
            "enum E { A = 's' } namespace X { declare namespace E { namespace I { var v: number } } \
             enum F { B = E['A'] } export var r = F['s']; } String(X.r);",
            "enum E { A = 's' } namespace X { declare namespace E { namespace I { enum Q { Z } } } \
             enum F { B = E['A'] } export var r = F['s']; } String(X.r);",
            "enum E { A = 's' } namespace X { declare namespace E { export import Y = Math; } \
             enum F { B = E['A'] } export var r = F['s']; } String(X.r);",
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String("B".into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_skipped_declarations_close_angles_on_greater_than_tokens() {
        for (source, expected) in [
            (
                "declare class C<T extends Array<number>= number[]> { m(): void }\nvar z = 3; z;",
                3.0,
            ),
            (
                "declare namespace N {\n  type T<X extends A<B>= C> = X\n  enum E { A = 5 }\n}\n\
                 enum F { B = N.E.A }\nF.B;",
                5.0,
            ),
            (
                "declare namespace N { export function f<T extends Array<A<number>>= B>(): void\n \
                 enum E { A = 6 } } enum F { B = N.E.A } F.B;",
                6.0,
            ),
            (
                "declare namespace N { type T<X extends A<B<C>>>= D> = X\n enum E { A = 7 } } \
                 enum F { B = N.E.A } F.B;",
                7.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
        assert_eq!(
            eval_ts(
                "enum E { A = 1 } (E as any).A = 5; namespace M { declare namespace E { \
                 export type T<X extends A<B>= C> = X\n let x: number } \
                 export enum F { B = E['A'] } } String(M.F.B);"
            )
            .unwrap(),
            OwnedValue::String("5".into())
        );
    }

    #[test]
    fn test_declare_module_without_a_body_ends_at_the_line() {
        assert_eq!(number("declare module \"foo\"\nvar x = 1;\nx;"), 1.0);
        assert_eq!(number("declare module \"foo\";\nvar y = 2;\ny;"), 2.0);
        assert_eq!(
            number("declare module \"foo\" { export var a: number; }\n3;"),
            3.0
        );
    }

    #[test]
    fn test_skipped_declarations_are_bounded_and_balanced() {
        let mut source = String::from("declare class C ");
        for _ in 0..50_000 {
            source.push('(');
        }
        for _ in 0..50_000 {
            source.push_str("{}");
        }
        let started = std::time::Instant::now();
        let result = eval_ts(&source);
        assert_fast(started, 5);
        assert!(
            matches!(&result, Err(crate::Error::SyntaxError(message)) if message.contains("nesting too deep")),
            "{result:?}"
        );
        assert!(eval_ts("declare class C [[[ ))) 1;").is_err());
        assert!(eval_ts("declare class C { m(): void ] } 1;").is_err());
    }

    #[test]
    fn test_ambient_types_continue_past_new_lines() {
        assert_eq!(
            eval_ts(
                "enum E { A = 's' } namespace X { declare namespace E { type C =\n  abstract new () => object } \
                 enum F { B = E['A'] } export var r = F['s']; } String(X.r);"
            )
            .unwrap(),
            OwnedValue::String("undefined".into())
        );
    }

    #[test]
    fn test_enum_members_fold_constant_consts() {
        for (source, expected) in [
            (
                "const PREFIX = 'app/'; enum Action { Load = PREFIX + 'load', Save = PREFIX + 'save' } \
                 Object.keys(Action).join();",
                "Load,Save",
            ),
            (
                "const s = 'q'; enum E { A = s } Object.keys(E).join();",
                "A",
            ),
            (
                "const s = 'q'; enum E { A = s } enum F { B = E.A + 'x' } Object.keys(F).join();",
                "B",
            ),
            (
                "namespace N { export const p = 'z'; } enum E { A = N.p } Object.keys(E).join();",
                "A",
            ),
            (
                "namespace N { export const p = 'z'; export enum E { A = p } } \
                 Object.keys(N.E).join();",
                "A",
            ),
            (
                "namespace N { export const p = 'z'; } namespace N { export enum E { A = p } } \
                 Object.keys(N.E).join();",
                "A",
            ),
            ("declare const s = 'q'; enum E { A = s } E.A;", "q"),
            (
                "declare namespace D { const p = 'w'; } enum E { A = D.p } [E.A, Object.keys(E)].join();",
                "w,A",
            ),
            // Not constants, as `tsc` finds them.
            (
                "const s: string = 'q'; enum E { A = s } Object.keys(E).join();",
                "A,q",
            ),
            (
                "const s = 'q' as string; enum E { A = s } Object.keys(E).join();",
                "A,q",
            ),
            (
                "const s = <const>'q'; enum E { A = s } Object.keys(E).join();",
                "A,q",
            ),
            (
                "let s = 'q'; enum E { A = s } Object.keys(E).join();",
                "A,q",
            ),
            (
                "const s = 'q'; function f() { var s = 'r'; enum E { A = s } \
                 return Object.keys(E).join(); } f();",
                "A,r",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
        assert_eq!(number("declare const n = 4; enum E { A = n, B } E.B;"), 5.0);
        assert_eq!(
            number("const n = 2 * 3; enum E { A = n << 1, B } E.B;"),
            13.0
        );
    }

    #[test]
    fn test_namespace_blocks_leave_their_declared_names_bare() {
        for (source, expected) in [
            (
                "var g = function () { return 9; }; namespace A { export declare function g(): number; \
                 export function h() { return g(); } } A.h();",
                9.0,
            ),
            (
                "var E = { X: 42 }; namespace A { export declare enum E { X = 1 } \
                 export const v = E.X; } A.v;",
                42.0,
            ),
            (
                "var K = 8; namespace A { export declare class K {} export const k = K; } A.k;",
                8.0,
            ),
            (
                "var D = 5; namespace A { export declare namespace D { var x: number } \
                 export const d = D; } A.d;",
                5.0,
            ),
            // Another block of the namespace refers to the export.
            (
                "var g = function () { return 9; }; namespace A { export declare function g(): number; } \
                 namespace A { export function h() { return typeof g; } } (A as any).g = 1; \
                 A.h() === 'number' ? 1 : 0;",
                1.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_import_types_are_erased() {
        for source in [
            "let x: import('./m').T = 3; x;",
            "let x: import('./m').N.T<number> = 3; x;",
            "type W = typeof import('x'); 3;",
            "let x: typeof import('x').y = 3; x;",
            "let x: import('m', { with: { 'resolution-mode': 'import' } }).T = 3; x;",
            "declare class C { m(): import('m').T } 3;",
        ] {
            assert_eq!(number(source), 3.0, "{source}");
        }
        assert!(eval_ts("let x: import(y).T = 3;").is_err());
    }

    #[test]
    fn test_enum_members_may_have_string_names_in_brackets() {
        assert_eq!(
            eval_ts("enum E { ['A'] = 1, [\"B\"] } [E.A, E.B, E[2]].join();").unwrap(),
            OwnedValue::String("1,2,B".into())
        );
        assert!(eval_ts("enum E { [x] = 1 }").is_err());
    }

    #[test]
    fn test_later_lexical_declarations_hide_outer_consts() {
        for (source, expected) in [
            (
                "const x = 1; function f() { function g() { enum E { A = x } return E.A; } \
                 const x = 2; return g(); } f();",
                2.0,
            ),
            (
                "const x = 1; var f = () => { function g() { enum E { A = x } return E.A; } \
                 let x = 2; return g(); }; f();",
                2.0,
            ),
            (
                "const x = 1; namespace N { export function g() { enum E { A = x } return E.A; } \
                 const x = 2; } N.g();",
                2.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
        // A later `const` of a constant value is folded where it is used
        // from a function, as `tsc` does.
        assert_eq!(
            eval_ts(
                "function f() { function g() { enum E { A = x } return Object.keys(E).join(); } \
                 const x = 'b'; return g(); } f();"
            )
            .unwrap(),
            OwnedValue::String("A".into())
        );
    }

    #[test]
    fn test_for_in_variables_hide_outer_consts() {
        for source in [
            "function f(o) { const x = 1; var r; for (const x in o) { enum E { A = <any>x } \
             r = Object.keys(E).join(); } return r; } f({ q: 1 });",
            "function f(o) { const x = 1; var r; for (let x in o) { enum E { A = <any>x } \
             r = Object.keys(E).join(); } return r; } f({ q: 1 });",
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String("A,q".into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_constant_folding_is_bounded() {
        // Strings that double, in a function never called.
        let mut source = String::from("function f() { const c0 = 'xxxxxxxx'; ");
        for i in 1..=40 {
            source.push_str(&format!("const c{i} = c{} + c{}; ", i - 1, i - 1));
        }
        source.push_str("} 'done';");
        assert_eq!(eval_ts(&source).unwrap(), OwnedValue::String("done".into()));
        // Too deep to evaluate: fails as the same `var` does.
        let sum = vec!["1"; 3000].join("+");
        for source in [
            format!("const x = {sum}; x;"),
            format!("enum E {{ A = {sum} }} E.A;"),
        ] {
            let result = on_big_stack(move || eval_ts(&source));
            assert!(
                matches!(&result, Ok(OwnedValue::Number(n)) if *n == 3000.0)
                    || matches!(&result, Err(crate::Error::SyntaxError(_))),
                "{result:?}"
            );
        }
    }

    #[test]
    fn test_consts_fold_through_later_blocks_and_aliases() {
        for (source, expected) in [
            (
                "namespace N { export function g() { enum E { A = x } return Object.keys(E).join(); } } \
                 namespace N { export const x = 'b'; } N.g();",
                "A",
            ),
            (
                "namespace N { export const p = 'a'; } import q = N.p; enum E { X = q } \
                 Object.keys(E).join();",
                "X",
            ),
            (
                "namespace N { export const p = 'a'; } namespace M { export import q = N.p; } \
                 namespace M { export enum E { X = q } } Object.keys(M.E).join();",
                "X",
            ),
            (
                "const a = 'o'; namespace N { namespace a { } export enum E { X = a } } \
                 Object.keys(N.E).join();",
                "X",
            ),
            // A namespace with a value hides the outer `const`.
            (
                "const a = 'o'; namespace N { namespace a { var v = 1; } export enum E { X = <any>a } } \
                 typeof N.E.X;",
                "object",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_ambient_namespace_functions_and_classes_are_members() {
        for (source, expected) in [
            (
                "function f() { return 'global'; } namespace D { export var d = 1; } \
                 (D as any).f = () => 'member'; declare namespace D { function f(): string } \
                 namespace D { export var r = f(); } D.r;",
                "member",
            ),
            (
                "var C = 1; declare namespace D { class C {} } namespace D { export var r = typeof C; } \
                 D.r;",
                "undefined",
            ),
            (
                "var C = 1; declare namespace D { abstract class C {} } \
                 namespace D { export var r = typeof C; } D.r;",
                "undefined",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_enum_values_with_assertions_are_not_folded() {
        for (source, expected) in [
            ("enum E { A = 'a' as any } Object.keys(E).join();", "A,a"),
            ("enum E { A = <any>'a' } Object.keys(E).join();", "A,a"),
            ("enum E { A = ('a') } Object.keys(E).join();", "A"),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_statements_at_the_start_of_a_block_keep_their_own_scopes() {
        for source in [
            "const c = 'x'; function f() { for (const c = 'y'; ;) { break; } enum E { A = c } \
             return E; } f().A;",
            "const c = 'x'; function f() { for (let c = 0; c < 1; c++) {} enum E { A = c } \
             return E; } f().A;",
            "const c = 'x'; var g = () => { for (const c = 'y'; ;) { break; } enum E { A = c } \
             return E; }; g().A;",
            "const c = 'x'; function f() { switch (1) { case 1: let c = 0; } enum E { A = c } \
             return E; } f().A;",
            "const c = 'x'; function f() { switch (1) { case 1: const c = 'y'; } enum E { A = c } \
             return E; } f().A;",
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String("x".into())),
                "{source}"
            );
        }
        // An enum declared in a case is the switch's own.
        assert_eq!(
            eval_ts(
                "function f(n) { switch (n) { case 1: enum E { A = 'a' } return E.A; } \
                 return typeof E; } f(1) + f(2);"
            )
            .unwrap(),
            OwnedValue::String("aundefined".into())
        );
    }

    #[test]
    fn test_later_namespace_consts_fold_only_in_functions() {
        for (source, expected) in [
            (
                "namespace N { export enum E { A = N.c } } namespace N { export const c = 1; } \
                 typeof N.E.A + ':' + N.E.A;",
                "undefined:undefined",
            ),
            (
                "namespace N { export var z = 0; } namespace M { import q = N.p; export enum E { A = q } } \
                 namespace N { export const p = 1; } String(M.E.A);",
                "undefined",
            ),
            (
                "namespace N { export function g() { enum E { A = N.c } return Object.keys(E).join(); } } \
                 namespace N { export const c = 's'; } N.g();",
                "A",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_both_passes_have_the_whole_string_budget() {
        // Twelve folds of 1 MiB, over half the budget, then an enum, which
        // takes a second pass.
        let mut source = format!("const a = '{}';", "x".repeat(512 * 1024));
        for i in 0..12 {
            source.push_str(&format!("const b{i} = a + a; "));
        }
        source.push_str("enum E { A = b11 } Object.keys(E).length;");
        assert_eq!(number(&source), 1.0);
    }

    #[test]
    fn test_switch_discriminants_are_outside_the_cases_scope() {
        assert_eq!(
            eval_ts(
                "enum E { A = 1 } var r = []; switch (E.A) { case 1: enum E { A = 5 } r.push(E.A); } \
                 r.join(',');"
            )
            .unwrap(),
            OwnedValue::String("5".into())
        );
        assert_eq!(
            eval_ts(
                "const k = 1; function f() { switch ((() => { enum E { A = k } return E.A; })()) { \
                 case 1: const k = 5; return 'one'; default: return 'other'; } } f();"
            )
            .unwrap(),
            OwnedValue::String("one".into())
        );
    }

    #[test]
    fn test_switch_case_enums_are_their_own() {
        for (source, expected) in [
            (
                "var r = []; switch (1) { case 1: enum E { A = 3 } r.push(E.A); } \
                 switch (1) { case 1: enum E { B = 9 } r.push(E.A, E.B); } \
                 { enum F { A = 1 } switch (1) { case 1: enum F { B = 2 } r.push(F.A, F.B); } \
                 r.push(F.B); } r.join(',');",
                "3,,9,,2,",
            ),
            (
                "var r = []; switch (0) { case 0: enum E { A = 1 } switch (0) { case 0: enum E { A = 7 } } \
                 r.push(E.A); } r.join(',');",
                "1",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
        // `A` is not the first switch's enum's: unfolded, and not defined.
        assert!(
            eval_ts(
                "switch (1) { case 1: enum E { A = 3 } } switch (1) { case 1: enum E { B = A } } 1;"
            )
            .is_err()
        );
    }

    #[test]
    fn test_arrow_functions_with_parenthesized_return_types() {
        for (source, expected) in [
            ("var c = (): (string | number) => 1; c();", 1.0),
            ("var c = (): (number[]) => [1]; c()[0];", 1.0),
            ("var c = (): ('a' | 'b') => 'a'; c().length;", 1.0),
            (
                "var c = (x: number): (() => number) => () => x; c(2)();",
                2.0,
            ),
            ("var c = <T,>(x: T): (T | null) => x; c(3);", 3.0),
            ("var c = (): (readonly number[]) => [4]; c()[0];", 4.0),
            // Function types in parentheses still take their `=>`.
            (
                "var c = (): ((a: number) => number) => (a) => a; c()(5);",
                5.0,
            ),
            ("var f: (x: number) => number = (x) => x; f(6);", 6.0),
            (
                "var f: ({ a }: { a: number }) => number = (o) => o.a; f({ a: 7 });",
                7.0,
            ),
            ("var f: () => number = () => 8; f();", 8.0),
            (
                "var f: (...a: number[]) => number = function () { return 9; }; f();",
                9.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_consts_of_namespaces_merged_with_enums_fold() {
        for source in [
            "enum F { X = 1 } namespace F { export const y = 't'; } enum E { A = F.y } \
             Object.keys(E).join();",
            "namespace Q { export enum F { X = 1 } export namespace F { export const y = 't'; } } \
             enum E { A = Q.F.y } Object.keys(E).join();",
            "enum F { X = 1 } namespace F { export const y = 't'; } \
             function f() { enum E { A = F.y } return Object.keys(E).join(); } f();",
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String("A".into())),
                "{source}"
            );
        }
    }

    #[test]
    fn test_parentheses_in_types_follow_tsc() {
        for (source, expected) in [
            (
                "var f: (readonly: boolean) => number = function () { return 1; }; f(true);",
                1.0,
            ),
            (
                "var f: (public: number) => number = function () { return 2; }; f(1);",
                2.0,
            ),
            (
                "var f: (private, x) => number = function () { return 3; }; f(1, 2);",
                3.0,
            ),
            (
                "var f: (protected?: number) => number = function () { return 4; }; f();",
                4.0,
            ),
            (
                "var f: (readonly) => number = function () { return 5; }; f(1);",
                5.0,
            ),
            ("type O = { p: (readonly: boolean) => void }; 6;", 6.0),
            (
                "function g(cb: (readonly: boolean, private: number) => void) { return 7; } g(null);",
                7.0,
            ),
            ("var h = (): (void) => { }; h() === undefined ? 9 : 0;", 9.0),
            ("var h = (): (null) => null; h() === null ? 10 : 0;", 10.0),
            ("var h = (): (true) => true; h() ? 11 : 0;", 11.0),
            ("var h = true ? (): (void) => 12 : null; h();", 12.0),
            (
                "var h = (): ({ a: number; b: string }) => ({ a: 13, b: 'x' }); h().a;",
                13.0,
            ),
            ("var h = (): ({ a?: number }) => ({ a: 14 }); h().a;", 14.0),
            (
                "var h = (): ({ m(): void }) => ({ m: function () {} }); typeof h().m === 'function' ? 15 : 0;",
                15.0,
            ),
            (
                "var h = (): ({ [k: string]: number }) => ({ z: 16 }); h().z;",
                16.0,
            ),
            (
                "var h = (): ({ readonly a: number }) => ({ a: 17 }); h().a;",
                17.0,
            ),
            (
                "var h = (): ([string?]) => ['y']; h()[0].length + 17;",
                18.0,
            ),
            (
                "var h = (): ([a: number, b?: string]) => [19]; h()[0];",
                19.0,
            ),
            ("var h = (): ([...number[]]) => [20]; h()[0];", 20.0),
            ("var h = (): ([a: number]) => [21]; h()[0];", 21.0),
            // Patterns start function types.
            (
                "var f: ({ a, b }) => number = function (o) { return o.a + o.b; }; f({ a: 10, b: 12 });",
                22.0,
            ),
            (
                "var f: ([a, b]) => number = function (o) { return o[0] + o[1]; }; f([11, 12]);",
                23.0,
            ),
            (
                "var f: ({ a: { b } = {} }, [, c]) => number = function () { return 24; }; f({}, []);",
                24.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
        for source in [
            "var f: (readonly a: number[]) => number = function () { return 8; }; f([]);",
            "var f: (public a: number, private b) => number = function () { return 8; }; f(1, 2);",
            "var f: (a: number = 1, b = [2, 3]) => number = function () { return 8; }; f();",
        ] {
            assert_eq!(number(source), 8.0, "{source}");
        }
        // A type predicate in parentheses is not a type.
        assert!(eval_ts("var c = (x: unknown): (x is string) => true;").is_err());
    }

    #[test]
    fn test_function_type_lookahead_reads_computed_names_as_expressions() {
        for (source, expected) in [
            (
                "function labels<T>(o: T) { var f = (): ({ [K in keyof T]: string }) => ({} as any); \
                 return typeof f(); } labels({ a: 1 }) === 'object' ? 1 : 0;",
                1.0,
            ),
            (
                "var f: ({ [a ? 'b' : 'c']: x }) => number = function () { return 2; }; f({});",
                2.0,
            ),
            (
                "var f: (private yield: number) => number = function () { return 3; }; f(1);",
                3.0,
            ),
            (
                "var f: (readonly async: number[]) => number = function () { return 4; }; f([]);",
                4.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
        let mut pattern = String::from("type T = (");
        for _ in 0..100 {
            pattern.push_str("{ a: ");
        }
        pattern.push('b');
        for _ in 0..100 {
            pattern.push_str(" }");
        }
        pattern.push_str(") => void; 5;");
        assert_eq!(on_big_stack(move || number(&pattern)), 5.0);
    }

    #[test]
    fn test_function_types_take_trailing_commas() {
        for source in [
            "let t: (x: number,) => void; 1;",
            "type F = new (x: number, y: string,) => void; 1;",
            "type G = <T>(x: T,) => T; 1;",
            "let a: Array<(a: number, b: number,) => number> = []; a.length + 1;",
            "type H = (a,) => void; 1;",
            "type I = ([a],) => void; 1;",
            "declare var a: any; type J = ({ [a as any]: { b } }: any) => void; 1;",
            "declare var a: any; type K = ({ [a satisfies any]: b }: any) => void; 1;",
            "type L = ({ [x as const]: b }: any) => void; 1;",
        ] {
            assert_eq!(number(source), 1.0, "{source}");
        }
    }

    #[test]
    fn test_type_member_return_types_take_predicates_as_tsc() {
        for (source, expected) in [
            ("interface A { m(): asserts this is B; } 1;", 1.0),
            ("interface A { m(): asserts this; } 2;", 2.0),
            ("type T = { m(): asserts this }; 3;", 3.0),
            ("interface A { (): asserts this; } 4;", 4.0),
            ("declare var o: { m(): asserts this is any }; 5;", 5.0),
            (
                "interface A { m(x): x is string; n(): asserts x is number } 6;",
                6.0,
            ),
            ("interface A { m(): number\n  is: string } 7;", 7.0),
            ("type T = { m(): void\n  is(): void }; 8;", 8.0),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_types_end_at_line_breaks_as_tsc() {
        for (source, expected) in [
            ("interface A { m(): Foo\n<T>(x: T): T }\n1;", 1.0),
            ("interface A { m(): this\n(x: number): void }\n2;", 2.0),
            ("type T = { a: Foo\n<U>(x: U): U }; 3;", 3.0),
            ("var x: Foo\n<number>4;", 4.0),
            (
                "interface L { item(i: number): Element\n<T extends Element>(sel: string): T }\n5;",
                5.0,
            ),
            ("interface A { a: Foo.Bar\n<T>(): void } 7;", 7.0),
            ("declare var v: Foo\n<T>(x: T) => T\n8;", 8.0),
            ("interface A { readonly\n a: number } 9;", 9.0),
            (
                "interface A { m(): Foo<T>; n(): Foo.Bar<T>; o(): this } 10;",
                10.0,
            ),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_parameters_named_asserts_take_predicates() {
        for (source, expected) in [
            (
                "function f(asserts: any): asserts is string { return typeof asserts === 'string'; } \
                 f('x') ? 1 : 0;",
                1.0,
            ),
            (
                "var g = (asserts: unknown): asserts is number => true; g(1) ? 2 : 0;",
                2.0,
            ),
            ("interface I { m(asserts: any): asserts is string } 3;", 3.0),
            (
                "function h(asserts: any): asserts asserts is string {} 4;",
                4.0,
            ),
            ("function k(x: any): asserts x {} 5;", 5.0),
        ] {
            assert_eq!(number(source), expected, "{source}");
        }
    }

    #[test]
    fn test_declarations_may_be_named_by_contextual_words() {
        for source in [
            "type async = number; 'ok';",
            "interface await { } 'ok';",
            "namespace async { export var q = 1; } async.q === 1 ? 'ok' : 'no';",
            "module async { } 'ok';",
            "type yield = 1; 'ok';",
            "type static = 1; type let = 2; 'ok';",
            "function f(async: any): asserts async { } 'ok';",
            "function g(yield: any): asserts yield is string { } 'ok';",
            "declare let x: number; 'ok';",
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String("ok".into())),
                "{source}"
            );
        }
        assert_eq!(
            number("namespace A { export var b = 1; } import async = A.b; async;"),
            1.0
        );
    }

    #[test]
    fn test_arrow_functions_use_this_and_arguments_of_the_code_around() {
        for (source, expected) in [
            (
                "var inner = function () { return () => this; }; var o = { w: 1 }; \
                 inner.call(o)() === o;",
                true,
            ),
            (
                "var o = { n: 2, f: function () { return [1, 2].map((x: number) => x * this.n); } }; \
                 o.f().join() === '2,4';",
                true,
            ),
            (
                "function f() { return (() => () => arguments.length)()(); } f(1, 2, 3) === 3;",
                true,
            ),
            (
                "function g() { var h = (a, b) => arguments[0]; return h(9, 9); } g('x') === 'x';",
                true,
            ),
            ("var t = () => this; t.call({}) === this;", true),
            (
                "var o = { f: function () { var self = this; return (() => { with ({}) { return this; } })() \
                 === self; } }; o.f();",
                true,
            ),
            (
                "function k() { return () => { var g = function () { return this; }; return g.call(1) == 1; }; } \
                 k()();",
                true,
            ),
            ("var a = () => typeof arguments; a() === 'undefined';", true),
            (
                "var o = {}; function f() { var a = () => eval('this'); return a.call(1); } \
                 f.call(o) === o;",
                true,
            ),
            (
                "var o = {}; (function () { return () => eval('this'); }).call(o)() === o;",
                true,
            ),
            (
                "var o = {}; function f() { var a = () => eval('() => this'); return a.call(1).call(2); } \
                 f.call(o) === o;",
                true,
            ),
            (
                "function f() { return (() => eval('arguments.length'))(); } f(1, 2, 3) === 3;",
                true,
            ),
            (
                "var o = {}; function f() { return (() => eval('eval(\"this\")'))(); } f.call(o) === o;",
                true,
            ),
            (
                "var o = {}; function f() { return eval('(() => this)').call(1); } f.call(o) === o;",
                true,
            ),
            ("var e = () => eval('this'); e.call(1) === this;", true),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::Boolean(expected)),
                "{source}"
            );
        }
    }

    #[test]
    fn test_var_arguments_keeps_the_arguments_object() {
        for (source, expected) in [
            (
                "function f() { var arguments; return typeof arguments; } f();",
                "object",
            ),
            (
                "function f(a) { var arguments; return String(arguments[0]); } f('x');",
                "x",
            ),
            (
                "function f() { var arguments = 3; return typeof arguments; } f();",
                "number",
            ),
            (
                "function f(arguments) { var arguments; return String(arguments); } f(7);",
                "7",
            ),
            (
                "function f() { var arguments; function arguments() {} return typeof arguments; } f();",
                "function",
            ),
            (
                "var g = () => { var arguments; return typeof arguments; }; g();",
                "undefined",
            ),
            (
                "var f = function arguments() { return typeof arguments; }; f();",
                "object",
            ),
            (
                "function f(a) { arguments = 3; return typeof arguments; } f(1);",
                "number",
            ),
            (
                "function f(a) { arguments++; return typeof arguments; } f(1);",
                "number",
            ),
            (
                "function f(a) { for (arguments in { p: 1 }); return arguments; } f(1);",
                "p",
            ),
            (
                "function f(a) { var g = () => { arguments = 'x'; }; g(); return arguments; } f(1);",
                "x",
            ),
        ] {
            assert_eq!(
                eval_ts(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
            assert_eq!(
                Engine::new().eval(source).map_err(|e| format!("{e:?}")),
                Ok(OwnedValue::String(expected.into())),
                "{source}"
            );
        }
    }
}
