//! Tests for the bytecode compiler.

use super::*;
use crate::parser::Parser;

fn compile_source(src: &str) -> Result<Bytecode, Error> {
    let mut parser = Parser::new(src);
    let program = parser.parse_program()?;
    let mut compiler = Compiler::new();
    compiler.compile(&program)
}

fn compile_ok(src: &str) -> Bytecode {
    compile_source(src).expect("Compilation should succeed")
}

#[test]
fn test_compiler_new() {
    let compiler = Compiler::new();
    assert!(compiler.bytecode.instructions.is_empty());
}

#[test]
fn test_compiler_default() {
    let compiler = Compiler::default();
    assert!(compiler.bytecode.instructions.is_empty());
}

#[test]
fn test_compile_empty_program() {
    let bytecode = compile_ok("");
    // Should emit LoadUndefined and Halt
    assert!(!bytecode.instructions.is_empty());
}

#[test]
fn test_compile_number_literal() {
    let bytecode = compile_ok("42;");
    assert!(!bytecode.instructions.is_empty());
}

#[test]
fn test_compile_string_literal() {
    let bytecode = compile_ok("'hello';");
    assert!(!bytecode.instructions.is_empty());
}

#[test]
fn test_compile_boolean_literals() {
    compile_ok("true;");
    compile_ok("false;");
}

#[test]
fn test_compile_null_undefined() {
    compile_ok("null;");
}

#[test]
fn test_compile_binary_add() {
    let bytecode = compile_ok("1 + 2;");
    assert!(!bytecode.instructions.is_empty());
}

#[test]
fn test_compile_binary_sub() {
    compile_ok("5 - 3;");
}

#[test]
fn test_compile_binary_mul() {
    compile_ok("2 * 3;");
}

#[test]
fn test_compile_binary_div() {
    compile_ok("10 / 2;");
}

#[test]
fn test_compile_comparison_operators() {
    compile_ok("1 < 2;");
    compile_ok("1 > 2;");
    compile_ok("1 <= 2;");
    compile_ok("1 >= 2;");
    compile_ok("1 == 2;");
    compile_ok("1 != 2;");
    compile_ok("1 === 2;");
    compile_ok("1 !== 2;");
}

#[test]
fn test_compile_unary_minus() {
    compile_ok("-42;");
}

#[test]
fn test_compile_unary_not() {
    compile_ok("!true;");
}

#[test]
fn test_compile_variable_declaration() {
    compile_ok("let x = 1;");
    compile_ok("const y = 2;");
    compile_ok("var z = 3;");
}

#[test]
fn test_compile_variable_use() {
    compile_ok("let x = 1; x;");
}

#[test]
fn test_compile_variable_assignment() {
    compile_ok("let x = 1; x = 2;");
}

#[test]
fn test_compile_multiple_variables() {
    compile_ok("let a = 1; let b = 2; a + b;");
}

#[test]
fn test_compile_if_statement() {
    compile_ok("if (true) { 1; }");
}

#[test]
fn test_compile_if_else() {
    compile_ok("if (true) { 1; } else { 2; }");
}

#[test]
fn test_compile_while_loop() {
    compile_ok("while (false) { 1; }");
}

#[test]
fn test_compile_for_loop() {
    compile_ok("for (let i = 0; i < 10; i = i + 1) { }");
}

#[test]
fn test_compile_function_declaration() {
    compile_ok("function f() { return 1; }");
}

#[test]
fn test_compile_function_call() {
    compile_ok("function f() { return 1; } f();");
}

#[test]
fn test_compile_function_with_params() {
    compile_ok("function add(a, b) { return a + b; }");
}

#[test]
fn test_compile_return_statement() {
    compile_ok("function f() { return; }");
    compile_ok("function f() { return 42; }");
}

#[test]
fn test_compile_block_statement() {
    compile_ok("{ let x = 1; }");
}

#[test]
fn test_compile_nested_blocks() {
    compile_ok("{ let x = 1; { let y = 2; } }");
}

#[test]
fn test_compile_expression_statement() {
    compile_ok("1 + 2;");
    compile_ok("f();");
}

#[test]
fn test_compile_array_literal() {
    compile_ok("let arr = [1, 2, 3];");
}

#[test]
fn test_compile_object_literal() {
    compile_ok("let obj = { x: 1 };");
}

#[test]
fn test_compile_member_expression() {
    compile_ok("let obj = { x: 1 }; obj.x;");
}

#[test]
fn test_compile_complex_expression() {
    compile_ok("1 + 2 * 3;");
    compile_ok("(1 < 2) === true;");
}

#[test]
fn test_compile_switch_debug() {
    let bytecode = compile_ok("var x; switch (1) { case 1: x = 'yes'; break; default: x = 'no'; }");
    println!("Switch bytecode:");
    for (i, inst) in bytecode.instructions.iter().enumerate() {
        println!("{}: {:?}", i, inst);
    }
    println!("\nConstants:");
    for (i, c) in bytecode.constants.iter().enumerate() {
        println!("{}: {:?}", i, c);
    }
}

#[test]
fn test_compile_no_return_function_debug() {
    let bytecode = compile_ok("function foo() { var x = 1; }");
    println!("Function bytecode:");
    for (i, inst) in bytecode.instructions.iter().enumerate() {
        println!("{}: {:?}", i, inst);
    }
}

#[test]
fn test_compile_call_nested() {
    let bytecode = compile_ok("function foo() { var x = 1; } function bar(x) { } bar(foo());");
    println!("Main bytecode:");
    for (i, inst) in bytecode.instructions.iter().enumerate() {
        println!("{}: {:?}", i, inst);
    }
    println!("\nConstants:");
    for (i, c) in bytecode.constants.iter().enumerate() {
        println!("{}: {:?}", i, c);
    }
}

#[test]
fn test_compile_function_with_var() {
    let bytecode = compile_ok("function foo() { var x; }");
    println!("Main bytecode:");
    for (i, inst) in bytecode.instructions.iter().enumerate() {
        println!("{}: {:?}", i, inst);
    }
    // Get the function from constant 0
    if let Some(Constant::Function(func)) = bytecode.constants.first() {
        println!("\nFunction foo() bytecode:");
        for (i, inst) in func.code.instructions.iter().enumerate() {
            println!("{}: {:?}", i, inst);
        }
    }
}

#[test]
fn test_compile_obj_assign() {
    let bytecode = compile_ok("var obj = { city: 'NYC' }; obj.city = 'LA';");
    println!("Object assign bytecode:");
    for (i, inst) in bytecode.instructions.iter().enumerate() {
        println!("{}: {:?}", i, inst);
    }
    println!("\nConstants:");
    for (i, c) in bytecode.constants.iter().enumerate() {
        println!("{}: {:?}", i, c);
    }
}

#[test]
fn test_compile_closure_inner_function() {
    let bytecode = compile_ok(
        "function makeCounter() { var count = 0; return function() { count = count + 1; return count; }; }",
    );
    // Get the makeCounter function
    if let Some(Constant::Function(make_counter)) = bytecode.constants.first() {
        println!("makeCounter bytecode:");
        for (i, inst) in make_counter.code.instructions.iter().enumerate() {
            println!("{}: {:?}", i, inst);
        }
        // Find the inner function in makeCounter's constants
        for c in make_counter.code.constants.iter() {
            if let Constant::Function(inner) = c {
                println!("\nInner function bytecode:");
                for (j, inst) in inner.code.instructions.iter().enumerate() {
                    println!("{}: {:?}", j, inst);
                }
            }
        }
    }
}

// ============================================================================
// Engine-independent constants, function templates and handler tables
// ============================================================================

use crate::compiler::bytecode::{Capture, Constant, FunctionTemplate, Handler};
use std::sync::Arc;

fn opcodes(bytecode: &Bytecode) -> Vec<OpCode> {
    bytecode.instructions.iter().map(|i| i.opcode).collect()
}

fn templates(bytecode: &Bytecode) -> Vec<Arc<FunctionTemplate>> {
    bytecode
        .constants
        .iter()
        .filter_map(|c| match c {
            Constant::Function(t) => Some(Arc::clone(t)),
            _ => None,
        })
        .collect()
}

fn only_template(bytecode: &Bytecode) -> Arc<FunctionTemplate> {
    let all = templates(bytecode);
    assert_eq!(all.len(), 1, "expected exactly one function template");
    Arc::clone(&all[0])
}

fn compile_script_ok(src: &str) -> FunctionTemplate {
    let mut parser = Parser::new(src);
    let program = parser.parse_program().expect("should parse");
    Compiler::new()
        .compile_script(&program)
        .expect("should compile")
}

fn string_index(bytecode: &Bytecode, s: &str) -> u32 {
    bytecode
        .constants
        .iter()
        .position(|c| *c == Constant::String(s.to_string()))
        .expect("string constant present") as u32
}

#[test]
fn test_constants_are_engine_independent() {
    let bytecode = compile_ok("\"a\" + 1;");
    assert!(bytecode.constants.contains(&Constant::String("a".into())));
    assert!(bytecode.constants.contains(&Constant::Number(1.0)));
}

#[test]
fn test_closure_capture_resolved_at_compile_time() {
    let bytecode = compile_ok("function o(){ var x; return function(){ return x; }; }");
    let outer = only_template(&bytecode);
    let inner = only_template(&outer.code);
    assert_eq!(
        inner.captures,
        vec![Capture {
            from_parent_local: true,
            index: 0
        }]
    );
    assert_eq!(outer.captured_locals, vec![0]);
    assert!(outer.captures.is_empty());
    assert!(opcodes(&inner.code).contains(&OpCode::LoadUpvalue));
    assert!(!opcodes(&inner.code).contains(&OpCode::LoadGlobal));
}

#[test]
fn test_try_emits_handler() {
    let bytecode = compile_ok("try { a(); } catch (e) { b(); } finally { c(); }");
    assert_eq!(bytecode.handlers.len(), 1);
    let h = bytecode.handlers[0];
    assert!(h.catch_target.is_some());
    assert!(h.finally_target.is_some());
    assert_eq!(h.stack_depth, 0);
    let catch = h.catch_target.unwrap() as usize;
    let finally = h.finally_target.unwrap() as usize;
    assert!(h.start < h.end);
    assert_eq!(catch, h.end as usize);
    assert!(catch < finally);
    assert_eq!(bytecode.instructions[catch].opcode, OpCode::ResetLocal);
    assert_eq!(
        bytecode.instructions[catch + 1].opcode,
        OpCode::LoadException
    );
    assert_eq!(
        bytecode.instructions[finally - 1].opcode,
        OpCode::NormalCompletion
    );
    assert!(opcodes(&bytecode).contains(&OpCode::EndFinally));
}

#[test]
fn test_new_emits_new_opcode() {
    let bytecode = compile_ok("new Foo(1, 2);");
    let new = bytecode
        .instructions
        .iter()
        .find(|i| i.opcode == OpCode::New)
        .expect("New emitted");
    assert_eq!(new.operand, Some(Operand::ArgCount(2)));
    assert!(!opcodes(&bytecode).contains(&OpCode::Call));
}

#[test]
fn test_method_call_emits_call_method() {
    let bytecode = compile_ok("o.m(1);");
    let ops = opcodes(&bytecode);
    let call = ops
        .iter()
        .position(|op| *op == OpCode::CallMethod)
        .expect("CallMethod emitted");
    assert_eq!(
        bytecode.instructions[call].operand,
        Some(Operand::ArgCount(1))
    );
    assert_eq!(
        &ops[..call],
        &[
            OpCode::LoadGlobal,
            OpCode::Dup,
            OpCode::GetProperty,
            OpCode::LoadConst
        ]
    );
    assert!(!ops.contains(&OpCode::Call));
}

#[test]
fn test_computed_method_call_emits_call_method() {
    let bytecode = compile_ok("o['m']();");
    assert!(opcodes(&bytecode).contains(&OpCode::CallMethod));
}

#[test]
fn test_plain_call_emits_call() {
    let bytecode = compile_ok("f(1);");
    assert!(opcodes(&bytecode).contains(&OpCode::Call));
    assert!(!opcodes(&bytecode).contains(&OpCode::CallMethod));
}

#[test]
fn test_typeof_identifier_emits_typeof_global() {
    let bytecode = compile_ok("typeof x;");
    let name = string_index(&bytecode, "x");
    assert_eq!(
        bytecode.instructions[0],
        Instruction::with_operand(OpCode::TypeOfGlobal, Operand::Property(name))
    );
    assert!(!opcodes(&bytecode).contains(&OpCode::LoadGlobal));
}

#[test]
fn test_typeof_local_loads_then_typeof() {
    let bytecode = compile_ok("function f(a) { return typeof a; }");
    let f = only_template(&bytecode);
    let ops = opcodes(&f.code);
    assert_eq!(
        &ops[..3],
        &[OpCode::LoadLocal, OpCode::TypeOf, OpCode::Return]
    );
}

#[test]
fn test_typeof_expression_emits_typeof() {
    let bytecode = compile_ok("typeof (1 + 2);");
    assert!(opcodes(&bytecode).contains(&OpCode::TypeOf));
}

#[test]
fn test_top_level_vars_are_declared_by_declare_globals() {
    let bytecode = compile_ok("var a = 1; var b;");
    assert_eq!(
        bytecode.instructions[0],
        Instruction::with_operand(OpCode::DeclareGlobals, Operand::Constant(0))
    );
    let Constant::GlobalDeclarations(decls) = &bytecode.constants[0] else {
        panic!("DeclareGlobals names global declarations");
    };
    assert_eq!(decls.vars, ["a", "b"]);
    assert!(decls.lexicals.is_empty() && decls.functions.is_empty());
    assert!(!decls.deletable);
    // `var b;` has no initialiser and so stores nothing.
    let stores = bytecode
        .instructions
        .iter()
        .filter(|i| i.opcode == OpCode::StoreGlobal)
        .count();
    assert_eq!(stores, 1);
}

#[test]
fn test_top_level_function_declaration_is_hoisted_to_global() {
    let bytecode = compile_ok("f(); function f() { return 1; }");
    let f = string_index(&bytecode, "f");
    assert_eq!(bytecode.instructions[0].opcode, OpCode::DeclareGlobals);
    let Constant::GlobalDeclarations(decls) = &bytecode.constants[0] else {
        panic!("DeclareGlobals names global declarations");
    };
    assert_eq!(decls.functions, ["f"]);
    assert_eq!(bytecode.instructions[1].opcode, OpCode::Closure);
    assert_eq!(
        bytecode.instructions[2],
        Instruction::with_operand(OpCode::StoreGlobal, Operand::Property(f))
    );
    assert_eq!(only_template(&bytecode).name.as_deref(), Some("f"));
}

#[test]
fn test_nested_function_declaration_is_hoisted_to_local() {
    let bytecode = compile_ok("function o() { return g(); function g() {} }");
    let o = only_template(&bytecode);
    let ops = opcodes(&o.code);
    assert_eq!(&ops[..2], &[OpCode::Closure, OpCode::StoreLocal]);
    assert_eq!(o.local_count, 1);
}

#[test]
fn test_function_var_is_hoisted_before_use() {
    let bytecode = compile_ok("function f() { x = 1; var x; return x; }");
    let f = only_template(&bytecode);
    assert!(!opcodes(&f.code).contains(&OpCode::StoreGlobal));
    assert_eq!(f.local_count, 1);
}

#[test]
fn test_function_template_records_params_and_locals() {
    let bytecode = compile_ok("function add(a, b) { var c = a + b; return c; }");
    let t = only_template(&bytecode);
    assert_eq!(t.params, vec!["a".to_string(), "b".to_string()]);
    assert_eq!(t.local_count, 3);
    assert!(!t.uses_arguments);
    assert!(!t.strict);
    assert!(t.captured_locals.is_empty());
}

#[test]
fn test_nested_capture_goes_through_parent_capture() {
    let bytecode = compile_ok(
        "function a(){ var x = 1; return function(){ return function(){ return x; }; }; }",
    );
    let a = only_template(&bytecode);
    let b = only_template(&a.code);
    let c = only_template(&b.code);
    assert_eq!(a.captured_locals, vec![0]);
    assert_eq!(
        b.captures,
        vec![Capture {
            from_parent_local: true,
            index: 0
        }]
    );
    assert!(b.captured_locals.is_empty());
    assert_eq!(
        c.captures,
        vec![Capture {
            from_parent_local: false,
            index: 0
        }]
    );
}

#[test]
fn test_captures_are_deduplicated() {
    let bytecode = compile_ok("function o(a, b){ return function(){ return a + b + a; }; }");
    let inner = only_template(&only_template(&bytecode).code);
    assert_eq!(inner.captures.len(), 2);
    assert_eq!(inner.captures[0].index, 0);
    assert_eq!(inner.captures[1].index, 1);
}

#[test]
fn test_store_to_captured_variable_emits_store_upvalue() {
    let bytecode = compile_ok("function o(){ var n = 0; return function(){ n = n + 1; }; }");
    let inner = only_template(&only_template(&bytecode).code);
    assert!(opcodes(&inner.code).contains(&OpCode::StoreUpvalue));
}

#[test]
fn test_update_of_captured_variable_emits_store_upvalue() {
    let bytecode = compile_ok("function o(){ var n = 0; return function(){ return ++n + n--; }; }");
    let inner = only_template(&only_template(&bytecode).code);
    let stores = inner
        .code
        .instructions
        .iter()
        .filter(|i| i.opcode == OpCode::StoreUpvalue)
        .count();
    assert_eq!(stores, 2);
}

#[test]
fn test_top_level_function_does_not_capture_globals() {
    let bytecode = compile_ok("var g = 1; function f(){ return g; }");
    let f = only_template(&bytecode);
    assert!(f.captures.is_empty());
    assert!(opcodes(&f.code).contains(&OpCode::LoadGlobal));
}

#[test]
fn test_script_local_captured_by_function() {
    // A block's `let` is a local of the script frame; a top-level one
    // would be global.
    let script = compile_script_ok("{ let x = 1; var f = function(){ return x; }; }");
    assert_eq!(script.captured_locals, vec![0]);
    assert_eq!(script.local_count, 1);
    let f = only_template(&script.code);
    assert_eq!(
        f.captures,
        vec![Capture {
            from_parent_local: true,
            index: 0
        }]
    );
}

#[test]
fn test_compile_script_matches_compile() {
    let script = compile_script_ok("var a = 1; a + 2;");
    assert_eq!(script.code, compile_ok("var a = 1; a + 2;"));
    assert_eq!(script.name, None);
    assert!(script.params.is_empty());
    assert!(script.captures.is_empty());
}

#[test]
fn test_arguments_sets_uses_arguments() {
    let bytecode = compile_ok("function f(){ return arguments.length; }");
    let f = only_template(&bytecode);
    assert!(f.uses_arguments);
    assert!(opcodes(&f.code).contains(&OpCode::LoadArguments));
}

#[test]
fn test_arguments_is_not_captured_from_parent() {
    let bytecode = compile_ok("function f(){ return function(){ return arguments; }; }");
    let f = only_template(&bytecode);
    let inner = only_template(&f.code);
    assert!(!f.uses_arguments);
    assert!(inner.uses_arguments);
    assert!(inner.captures.is_empty());
}

#[test]
fn test_arguments_at_top_level_is_global() {
    let bytecode = compile_ok("arguments;");
    assert_eq!(bytecode.instructions[0].opcode, OpCode::LoadGlobal);
}

#[test]
fn test_assignment_to_arguments_stores_to_a_local() {
    // Non-strict code may assign `arguments` (ES5 10.5): a local holds it.
    assert!(compile_source("function f(){ arguments = 1; }").is_ok());
    assert!(compile_source("'use strict'; function f(){ arguments = 1; }").is_err());
}

#[test]
fn test_named_function_expression_binds_itself_after_params() {
    let bytecode = compile_ok("(function fact(n){ return fact(n); });");
    let t = only_template(&bytecode);
    assert_eq!(t.name.as_deref(), Some("fact"));
    assert_eq!(
        &t.code.instructions[..2],
        &[
            Instruction::simple(OpCode::LoadCallee),
            Instruction::with_operand(OpCode::StoreLocal, Operand::Local(1)),
        ]
    );
    assert_eq!(t.local_count, 2);
}

#[test]
fn test_named_function_expression_shadowed_by_param() {
    let bytecode = compile_ok("(function f(f){ return f; });");
    let t = only_template(&bytecode);
    assert!(!opcodes(&t.code).contains(&OpCode::LoadCallee));
    assert_eq!(t.local_count, 1);
}

#[test]
fn test_arrow_function_is_a_template_with_captures() {
    let bytecode = compile_ok("function o(k){ return (x) => x + k; }");
    let arrow = only_template(&only_template(&bytecode).code);
    assert_eq!(arrow.name, None);
    assert_eq!(arrow.params, vec!["x".to_string()]);
    assert_eq!(arrow.captures.len(), 1);
}

#[test]
fn test_arrow_with_block_body() {
    let bytecode = compile_ok("var f = (x) => { return x; };");
    let arrow = only_template(&bytecode);
    assert_eq!(
        opcodes(&arrow.code),
        vec![
            OpCode::LoadLocal,
            OpCode::Return,
            OpCode::LoadUndefined,
            OpCode::Return
        ]
    );
}

#[test]
fn test_use_strict_directive_marks_template_strict() {
    let bytecode = compile_ok("function f(){ 'use strict'; return function(){}; }");
    let f = only_template(&bytecode);
    assert!(f.strict);
    assert!(only_template(&f.code).strict);
    assert!(compile_script_ok("'use strict'; 1;").strict);
    assert!(!compile_script_ok("1; 'use strict';").strict);
}

#[test]
fn test_closure_opcode_references_function_constant() {
    let bytecode = compile_ok("var f = function(){};");
    let closure = bytecode
        .instructions
        .iter()
        .find(|i| i.opcode == OpCode::Closure)
        .expect("Closure emitted");
    let Some(Operand::Constant(idx)) = closure.operand else {
        panic!("Closure needs a constant operand");
    };
    assert!(matches!(
        bytecode.constants[idx as usize],
        Constant::Function(_)
    ));
}

#[test]
fn test_string_constants_are_deduplicated() {
    let bytecode = compile_ok("x = x + x;");
    let count = bytecode
        .constants
        .iter()
        .filter(|c| **c == Constant::String("x".into()))
        .count();
    assert_eq!(count, 1);
}

fn compile_program(body: Vec<Statement>) -> Bytecode {
    Compiler::new()
        .compile(&Program { body })
        .expect("should compile")
}

fn expression_statement(expression: Expression) -> Statement {
    Statement::Expression(ExpressionStatement {
        line: 0,
        expression,
        directive: None,
    })
}

#[test]
fn test_regexp_and_bigint_constants() {
    let bytecode = compile_ok("/ab+c/gi;");
    assert!(bytecode.constants.contains(&Constant::RegExp {
        pattern: "ab+c".into(),
        flags: "gi".into()
    }));
    // The parser does not produce BigInt literals yet; build the AST directly.
    let bytecode = compile_program(vec![expression_statement(Expression::Literal(
        Literal::BigInt("12".into()),
    ))]);
    assert!(bytecode.constants.contains(&Constant::BigInt("12".into())));
}

#[test]
fn test_try_catch_without_finally() {
    let bytecode = compile_ok("try { a(); } catch (e) { e; }");
    assert_eq!(bytecode.handlers.len(), 1);
    let h = bytecode.handlers[0];
    assert_eq!(h.catch_target, Some(h.end));
    assert_eq!(h.finally_target, None);
    assert!(!opcodes(&bytecode).contains(&OpCode::EndFinally));
    assert!(!opcodes(&bytecode).contains(&OpCode::NormalCompletion));
}

#[test]
fn test_try_finally_without_catch() {
    let bytecode = compile_ok("try { a(); } finally { c(); }");
    let h = bytecode.handlers[0];
    assert_eq!(h.catch_target, None);
    assert_eq!(h.finally_target, Some(h.end));
    assert_eq!(
        bytecode.instructions[h.end as usize - 1].opcode,
        OpCode::NormalCompletion
    );
}

#[test]
fn test_catch_parameter_does_not_leak() {
    let bytecode = compile_ok("function f(){ var e = 1; try {} catch (e) { e; } return e; }");
    let f = only_template(&bytecode);
    // `e` (slot 0) and the catch parameter (slot 1) are distinct.
    assert_eq!(f.local_count, 2);
    let ret = f
        .code
        .instructions
        .iter()
        .position(|i| i.opcode == OpCode::Return)
        .unwrap();
    assert_eq!(
        f.code.instructions[ret - 1],
        Instruction::with_operand(OpCode::LoadLocal, Operand::Local(0))
    );
}

#[test]
fn test_catch_parameter_slots_are_not_reused() {
    let bytecode = compile_ok(
        "function f(){ try {} catch (a) { g = function(){ return a; }; } { let b = 2; } }",
    );
    let f = only_template(&bytecode);
    assert_eq!(f.captured_locals, vec![0]);
    assert_eq!(f.local_count, 2);
}

#[test]
fn test_nested_handlers_are_innermost_first() {
    let bytecode = compile_ok("try { try { a(); } catch (e) {} } finally {}");
    assert_eq!(bytecode.handlers.len(), 2);
    let inner = bytecode.handlers[0];
    let outer = bytecode.handlers[1];
    assert!(outer.start <= inner.start && inner.end <= outer.end);
}

#[test]
fn test_handler_stack_depth_counts_enclosing_for_in_and_finally() {
    let bytecode =
        compile_ok("for (var k in o) { try { a(); } finally { try { b(); } catch (e) {} } }");
    assert_eq!(bytecode.handlers.len(), 2);
    // Inner try lives in the finally block: for-in state (2) + completion (2).
    assert_eq!(bytecode.handlers[0].stack_depth, 4);
    assert_eq!(bytecode.handlers[1].stack_depth, 2);
}

#[test]
fn test_break_out_of_try_finally_emits_leave() {
    let bytecode = compile_ok("while (true) { try { break; } finally { f(); } }");
    let leave = bytecode
        .instructions
        .iter()
        .find(|i| i.opcode == OpCode::Leave)
        .expect("Leave emitted");
    let end = bytecode.instructions.len() as u32 - 1; // the Halt
    assert_eq!(
        leave.operand,
        Some(Operand::Leave {
            target: end - 1,
            depth: 0
        })
    );
}

#[test]
fn test_continue_out_of_try_finally_emits_leave_to_loop_start() {
    let bytecode = compile_ok("for (var k in o) { try { continue; } finally {} }");
    let start = bytecode
        .instructions
        .iter()
        .position(|i| i.opcode == OpCode::ForInNext)
        .unwrap() as u32;
    let leave = bytecode
        .instructions
        .iter()
        .find(|i| i.opcode == OpCode::Leave)
        .expect("Leave emitted");
    assert_eq!(
        leave.operand,
        Some(Operand::Leave {
            target: start,
            depth: 2
        })
    );
}

#[test]
fn test_labelled_break_out_of_try_crosses_inner_for_in() {
    let bytecode =
        compile_ok("L: while (true) { for (var k in o) { try { break L; } finally {} } }");
    let leave = bytecode
        .instructions
        .iter()
        .find(|i| i.opcode == OpCode::Leave)
        .expect("Leave emitted");
    let Some(Operand::Leave { depth, .. }) = leave.operand else {
        panic!("Leave operand expected");
    };
    assert_eq!(depth, 0);
}

#[test]
fn test_break_inside_try_without_finally_is_a_plain_jump() {
    let bytecode = compile_ok("while (true) { try { break; } catch (e) {} }");
    assert!(!opcodes(&bytecode).contains(&OpCode::Leave));
}

#[test]
fn test_break_inside_loop_inside_try_is_a_plain_jump() {
    let bytecode = compile_ok("try { while (true) { break; } } finally {}");
    assert!(!opcodes(&bytecode).contains(&OpCode::Leave));
}

#[test]
fn test_break_out_of_finally_pops_completion() {
    let bytecode = compile_ok("while (true) { try {} finally { break; } }");
    let end_finally = bytecode
        .instructions
        .iter()
        .position(|i| i.opcode == OpCode::EndFinally)
        .unwrap();
    let ops = opcodes(&bytecode);
    // The break inside the finally block drops the two completion slots.
    assert_eq!(
        &ops[end_finally - 3..end_finally],
        &[OpCode::Pop, OpCode::Pop, OpCode::Jump]
    );
}

#[test]
fn test_break_out_of_for_in_targets_for_in_done() {
    let bytecode = compile_ok("for (var k in o) { break; }");
    let done = bytecode
        .instructions
        .iter()
        .position(|i| i.opcode == OpCode::ForInDone)
        .unwrap() as i32;
    let jumps: Vec<_> = bytecode
        .instructions
        .iter()
        .filter(|i| i.opcode == OpCode::Jump)
        .map(|i| i.operand.clone())
        .collect();
    assert!(jumps.contains(&Some(Operand::Jump(done))));
}

#[test]
fn test_break_out_of_switch_targets_discriminant_pop() {
    let bytecode = compile_ok("switch (x) { case 1: break; }");
    let ops = opcodes(&bytecode);
    let pop = ops.iter().rposition(|op| *op == OpCode::Pop).unwrap() as i32;
    let jumps: Vec<_> = bytecode
        .instructions
        .iter()
        .filter(|i| i.opcode == OpCode::Jump)
        .map(|i| i.operand.clone())
        .collect();
    assert!(jumps.contains(&Some(Operand::Jump(pop))));
}

#[test]
fn test_labelled_break_from_switch_inside_loop_pops_discriminant() {
    let bytecode = compile_ok("L: while (true) { switch (x) { case 1: break L; } }");
    let ops = opcodes(&bytecode);
    let first_jump_after_pop = ops
        .windows(2)
        .position(|w| w == [OpCode::Pop, OpCode::Jump])
        .expect("pop then jump");
    assert!(first_jump_after_pop > 0);
}

#[test]
fn test_labelled_block_break() {
    let bytecode = compile_ok("L: { a(); break L; b(); }");
    assert!(opcodes(&bytecode).contains(&OpCode::Jump));
}

#[test]
fn test_unlabelled_break_does_not_target_labelled_block() {
    assert!(compile_source("L: { break; }").is_err());
    assert!(compile_source("L: { continue L; }").is_err());
}

#[test]
fn test_with_emits_push_pop_and_cleanup_handler() {
    let bytecode = compile_ok("with (o) { x; }");
    let ops = opcodes(&bytecode);
    assert!(ops.contains(&OpCode::PushWith));
    assert_eq!(bytecode.handlers.len(), 1);
    let h = bytecode.handlers[0];
    assert_eq!(h.catch_target, None);
    let fin = h.finally_target.unwrap() as usize;
    assert_eq!(fin, h.end as usize);
    assert_eq!(ops[fin - 1], OpCode::NormalCompletion);
    assert_eq!(&ops[fin..fin + 2], &[OpCode::PopWith, OpCode::EndFinally]);
}

#[test]
fn test_with_identifier_emits_with_base() {
    let bytecode = compile_ok("with (o) { x = y; f(); typeof z; }");
    let count = bytecode
        .instructions
        .iter()
        .filter(|i| i.opcode == OpCode::WithBase)
        .count();
    assert_eq!(count, 4);
    assert!(opcodes(&bytecode).contains(&OpCode::CallMethod));
}

#[test]
fn test_function_inside_with_uses_with_base() {
    let bytecode = compile_ok("with (o) { var f = function(){ return x; }; }");
    let f = only_template(&bytecode);
    assert!(opcodes(&f.code).contains(&OpCode::WithBase));
}

#[test]
fn test_identifier_outside_with_has_no_with_base() {
    let bytecode = compile_ok("with (o) {} x;");
    assert_eq!(
        opcodes(&bytecode)
            .iter()
            .filter(|op| **op == OpCode::WithBase)
            .count(),
        0
    );
}

#[test]
fn test_break_out_of_with_emits_leave() {
    let bytecode = compile_ok("while (true) { with (o) { break; } }");
    assert!(opcodes(&bytecode).contains(&OpCode::Leave));
}

#[test]
fn test_for_in_member_target_stores_property() {
    // The parser does not accept member targets in for-in yet.
    let ident = |name: &str| {
        Expression::Identifier(Identifier {
            name: name.to_string(),
        })
    };
    let target = |property| {
        ForInLeft::Expression(Expression::Member(MemberExpression {
            object: Box::new(ident("o")),
            property,
            computed: false,
        }))
    };
    let for_in = |left| {
        Statement::ForIn(ForInStatement {
            line: 0,
            left,
            right: ident("x"),
            body: Box::new(Statement::Empty),
        })
    };
    let named = compile_program(vec![for_in(target(MemberProperty::Identifier(
        Identifier {
            name: "p".to_string(),
        },
    )))]);
    let ops = opcodes(&named);
    let set = ops
        .iter()
        .position(|op| *op == OpCode::SetProperty)
        .unwrap();
    // The reference first, then the value picked up from under it.
    assert_eq!(&ops[set - 2..set], &[OpCode::LoadGlobal, OpCode::Pick]);
    assert_eq!(ops[set + 1], OpCode::Pop);

    let computed = compile_program(vec![for_in(target(MemberProperty::Expression(Box::new(
        ident("k"),
    ))))]);
    let set = computed
        .instructions
        .iter()
        .position(|i| i.opcode == OpCode::SetProperty)
        .unwrap();
    assert_eq!(computed.instructions[set].operand, None);
}

#[test]
fn test_for_in_let_declares_local() {
    // `k`, and the hidden completion value the loop makes `undefined`.
    let script = compile_script_ok("for (let k in o) {}");
    assert_eq!(script.local_count, 2);
}

#[test]
fn test_for_of_closes_on_break_but_not_on_continue() {
    let ops = opcodes(&compile_ok(
        "for (var v of a) { if (v) { continue; } break; }",
    ));
    assert_eq!(
        ops.iter().filter(|op| **op == OpCode::GetIterator).count(),
        1
    );
    // One close for `break` and one on an abrupt completion; `continue`
    // stays in the loop.
    assert_eq!(
        ops.iter()
            .filter(|op| **op == OpCode::IteratorClose)
            .count(),
        1
    );
    assert_eq!(
        ops.iter()
            .filter(|op| **op == OpCode::IteratorCloseCompletion)
            .count(),
        1
    );
    let script = compile_ok("for (x of [5, 6]) {}");
    assert!(!script.handlers.is_empty());
}

#[test]
fn test_for_of_declaration_rules() {
    for src in [
        "for (var v = 1 of a) {}",
        "for (let a, b of c) {}",
        "for (let [a] = 1 of c) {}",
        "'use strict'; for (f() of a) {}",
        "for ((a, b) of c) {}",
    ] {
        assert!(compile_source(src).is_err(), "{src}");
    }
    for src in [
        "for (let [a, b] of c) {}",
        "for (const {a} of c) {}",
        // Annex B: a ReferenceError once the call is made.
        "for (f() of a) {}",
        "for ([a, b] of c) {}",
        "for ({a: o.b} of c) {}",
        "for (o[k] of c) {}",
    ] {
        assert!(compile_source(src).is_ok(), "{src}");
    }
}

#[test]
fn test_object_literal_early_errors_outside_patterns() {
    for (src, message) in [
        ("({a = 1});", "Invalid shorthand property initializer"),
        ("f({a: {b = 1}});", "Invalid shorthand property initializer"),
        (
            "({__proto__: 1, __proto__: 2});",
            "Duplicate __proto__ fields are not allowed in object literals",
        ),
        (
            "({__proto__: 1, '__proto__': 2});",
            "Duplicate __proto__ fields are not allowed in object literals",
        ),
    ] {
        let err = compile_source(src).unwrap_err();
        assert!(
            matches!(&err, Error::SyntaxError(m) if m == message),
            "{src}: {err:?}"
        );
    }
    for src in [
        "({a = 1} = {});",
        "({a: {b = 1}} = {});",
        "({__proto__: a, __proto__: b} = {});",
        "[{a = 1}] = [{}];",
        "for ({a = 1} of []) {}",
        "(({a = 1}) => a);",
    ] {
        assert!(compile_source(src).is_ok(), "{src}");
    }
}

#[test]
fn test_destructuring_declarations_bind_every_name() {
    let f = only_template(&compile_ok(
        "function f() { let [a, {b, c: [d]}, ...e] = x; }",
    ));
    // a, b, d and e, and the hidden handler depth slots of the outer
    // array pattern and of the nested one.
    assert_eq!(f.local_count, 6);
}

#[test]
fn test_spread_call_uses_the_spread_opcodes() {
    let ops = opcodes(&compile_ok(
        "f(...a); o.m(1, ...b); new C(...c); [...d, 1];",
    ));
    for opcode in [
        OpCode::CallSpread,
        OpCode::CallMethodSpread,
        OpCode::NewSpread,
        OpCode::AppendSpread,
        OpCode::AppendElement,
    ] {
        assert!(ops.contains(&opcode), "{opcode:?}");
    }
}

#[test]
fn test_for_in_declaration_rules() {
    for src in [
        "for (var j, k in o) {}",
        "for (let k = 5 in o) {}",
        "for (const k = 5 in o) {}",
    ] {
        assert!(
            matches!(compile_source(src), Err(Error::SyntaxError(_))),
            "{src}"
        );
    }
    compile_ok("for (var k = 5 in o) {}");
    compile_ok("for (let k in o) {}");
}

#[test]
fn test_handler_and_template_derives() {
    let h = Handler {
        start: 0,
        end: 1,
        catch_target: None,
        finally_target: Some(1),
        stack_depth: 0,
        depth_local: None,
    };
    let copy = h;
    assert_eq!(h, copy);
    assert!(format!("{h:?}").contains("finally_target"));
    let c = Capture {
        from_parent_local: false,
        index: 3,
    };
    assert_eq!(c, c.clone());
}

#[test]
fn test_catch_without_parameter_binds_hidden_slot() {
    let script = Compiler::new()
        .compile_script(&Program {
            body: vec![Statement::Try(TryStatement {
                block: BlockStatement { body: vec![] },
                handler: Some(CatchClause {
                    param: None,
                    body: BlockStatement { body: vec![] },
                }),
                finalizer: None,
            })],
        })
        .expect("should compile");
    // The catch slot, and in script code the completion value.
    assert_eq!(script.local_count, 2);
    let catch = script.code.handlers[0].catch_target.unwrap() as usize;
    assert_eq!(
        script.code.instructions[catch + 1].opcode,
        OpCode::LoadException
    );
}

#[test]
fn test_compile_error_inside_function_restores_parent() {
    let mut compiler = Compiler::new();
    let program = Parser::new("function f(a){ break; }")
        .parse_program()
        .unwrap();
    assert!(compiler.compile_script(&program).is_err());
    // The function's scope (depth 1, holding `a`) was discarded.
    assert_eq!(compiler.scope.depth, 0);
    assert_eq!(compiler.scope.resolve("a"), None);
}

// ----------------------------------------------------------------------------
// `with` guards are scoped to the bindings they can shadow
// ----------------------------------------------------------------------------

/// `(name, count)` of every `WithBase` in `bytecode`.
fn with_guards(bytecode: &Bytecode) -> Vec<(String, u16)> {
    bytecode
        .instructions
        .iter()
        .filter(|i| i.opcode == OpCode::WithBase)
        .map(|i| match i.operand {
            Some(Operand::With { name, count }) => match &bytecode.constants[name as usize] {
                Constant::String(s) => (s.clone(), count),
                other => panic!("WithBase name must be a string, got {other:?}"),
            },
            ref other => panic!("WithBase needs a With operand, got {other:?}"),
        })
        .collect()
}

#[test]
fn test_with_does_not_guard_inner_function_var() {
    let bytecode = compile_ok("with ({x: 5}) { (function(){ var x = 2; return x; })(); }");
    assert!(with_guards(&bytecode).is_empty());
    assert!(with_guards(&only_template(&bytecode).code).is_empty());
}

#[test]
fn test_with_does_not_guard_inner_function_parameter() {
    let bytecode = compile_ok("with ({x: 5}) { (function(x){ return x; })(3); }");
    assert!(with_guards(&only_template(&bytecode).code).is_empty());
}

#[test]
fn test_with_does_not_guard_catch_parameter_declared_inside() {
    let bytecode = compile_ok("with ({x: 5}) { try { throw 1; } catch (x) { x; } }");
    assert!(with_guards(&bytecode).is_empty());
}

#[test]
fn test_with_does_not_guard_let_declared_inside() {
    let bytecode = compile_ok("with (a) { let q = 1; with (b) { q; } }");
    // `b` is evaluated inside `with (a)`; `q` is shadowable only by `b`.
    assert_eq!(
        with_guards(&bytecode),
        vec![("b".to_string(), 1), ("q".to_string(), 1)]
    );
}

#[test]
fn test_with_guard_counts_nested_withs_for_global() {
    let bytecode = compile_ok("with (a) { with (b) { y; } }");
    assert_eq!(
        with_guards(&bytecode),
        vec![("b".to_string(), 1), ("y".to_string(), 2)]
    );
}

#[test]
fn test_with_guards_function_var_declared_before_with() {
    let bytecode = compile_ok("function f(){ var v; with (o) { v; arguments; } }");
    let f = only_template(&bytecode);
    assert_eq!(
        with_guards(&f.code),
        vec![("v".to_string(), 1), ("arguments".to_string(), 1)]
    );
}

#[test]
fn test_with_guard_count_for_captures_and_globals_across_functions() {
    let bytecode = compile_ok(
        "function f(){ var v; with (o) { return function(){ var w; with (p) { return v + w + g; } }; } }",
    );
    let inner = only_template(&only_template(&bytecode).code);
    assert_eq!(
        with_guards(&inner.code),
        vec![
            ("p".to_string(), 1),
            ("v".to_string(), 2),
            ("w".to_string(), 1),
            ("g".to_string(), 2)
        ]
    );
}

#[test]
fn test_with_does_not_guard_capture_declared_inside_with() {
    let bytecode =
        compile_ok("function f(){ with (o) { let z = 1; return function(){ return z; }; } }");
    let inner = only_template(&only_template(&bytecode).code);
    assert!(with_guards(&inner.code).is_empty());
}

#[test]
fn test_call_inside_with_of_unshadowable_local_is_plain_call() {
    let bytecode = compile_ok("with (o) { let h = 1; h(); g(); }");
    let ops = opcodes(&bytecode);
    assert_eq!(
        ops.iter().filter(|op| **op == OpCode::Call).count(),
        1,
        "h() is a plain call"
    );
    assert_eq!(
        ops.iter().filter(|op| **op == OpCode::CallMethod).count(),
        1,
        "g() may be shadowed"
    );
}

/// The line of the first instruction with `opcode`.
fn line_of(template: &FunctionTemplate, opcode: OpCode) -> u32 {
    let pc = template
        .code
        .instructions
        .iter()
        .position(|i| i.opcode == opcode)
        .expect("the opcode is emitted");
    template.line_at(pc)
}

#[test]
fn test_lines_after_nested_bodies_belong_to_the_loop() {
    // `for` update (its `GetProperty` is the only one in this script).
    let t = compile_script_ok("for (var i = 0; i < 1;\n i.q) {\n i = 1;\n}\n");
    assert_eq!(line_of(&t, OpCode::GetProperty), 1);
    // `do`-`while` test.
    let t = compile_script_ok("var a;\ndo {\n a = 1;\n} while (a < 0);");
    assert_eq!(line_of(&t, OpCode::Lt), 2);
    // `for`-`in` back edge and `ForInDone`.
    let t = compile_script_ok("var o = {};\nfor (var k in o) {\n o.x = 1;\n}");
    assert_eq!(line_of(&t, OpCode::ForInDone), 2);
    // `while` back edge.
    let t = compile_script_ok("var n = 0;\nwhile (n < 1) {\n n = 1;\n}");
    let back_edge = t
        .code
        .instructions
        .iter()
        .rposition(|i| i.opcode == OpCode::Jump)
        .unwrap();
    assert_eq!(t.line_at(back_edge), 2);
}

#[test]
fn test_hoisted_function_nesting_respects_stack_budget() {
    // Nested declarations are compiled by hoisting, before any statement
    // of their body; that path must check the budget itself. The program
    // is parsed and dropped on a large stack and compiled on a 1 MiB one.
    let outcome = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(|| {
            let depth = 20_000;
            let src = format!("{}{}", "function f(){".repeat(depth), "}".repeat(depth));
            let mut parser = Parser::new(&src);
            parser.set_stack_budget(usize::MAX);
            let program = parser.parse_program().expect("parses on a large stack");
            let result = std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(1 << 20)
                    .spawn_scoped(scope, || {
                        let mut compiler = Compiler::new();
                        compiler.set_stack_budget(256 << 10);
                        compiler.compile_script(&program).map(|_| ())
                    })
                    .expect("a thread")
                    .join()
                    .expect("no panic")
            });
            drop(program);
            result
        })
        .expect("a thread")
        .join()
        .expect("no panic");
    assert!(
        matches!(&outcome, Err(Error::SyntaxError(m)) if m == "nesting too deep"),
        "{outcome:?}"
    );
}

#[test]
fn test_too_many_local_slots_is_syntax_error() {
    let vars = |n: usize| (0..n).map(|i| format!("var v{i};")).collect::<String>();
    let body = vars(70_000);
    let Err(err) = compile_source(&format!("function f() {{ {body} }}")) else {
        panic!("70,000 slots compiled");
    };
    assert!(
        matches!(&err, Error::SyntaxError(m) if m == "too many local variables"),
        "{err:?}"
    );
    // The limit itself still compiles.
    let body = vars(usize::from(u16::MAX));
    let script = compile_source(&format!("function f() {{ {body} }}")).unwrap();
    let Some(f) = script.constants.iter().find_map(|c| match c {
        Constant::Function(f) => Some(f),
        _ => None,
    }) else {
        panic!("a function constant");
    };
    assert_eq!(f.local_count, u16::MAX);
    // It limits the locals in scope together, not those of a whole script.
    for block in [
        "{ function a() {} }",
        "{ let a = 1; }",
        "{ let a; (() => a); }",
        "for (let i; 0; ) { const a = 1; }",
        "try {} catch (e) {}",
        "if (1) { let a; } else 2;",
        "try { 1; } finally { let a; }",
    ] {
        assert!(compile_source(&block.repeat(66_000)).is_ok(), "{block}");
    }
}

#[test]
fn test_many_default_parameters_compile_in_linear_time() {
    // `b` first, so that each default value that names it is looked into.
    for value in ["1", "b", "() => b"] {
        let params: String = (0..30_000).map(|i| format!(", a{i} = {value}")).collect();
        let start = std::time::Instant::now();
        assert!(compile_source(&format!("function f(b{params}) {{}}")).is_ok());
        let took = start.elapsed();
        assert!(
            took < std::time::Duration::from_secs(5),
            "30,000 default values `{value}` took {took:?}"
        );
    }
    // The arguments take no slots besides the parameters'.
    let params: String = (0..60_000).map(|i| format!(", a{i} = () => b")).collect();
    assert!(compile_source(&format!("function f(b{params}) {{}}")).is_ok());
}

/// `n` `var` statements, at the top level or in a function body.
fn many_vars(n: usize, in_function: bool) -> String {
    let vars: String = (0..n).map(|i| format!("var v{i} = {i};\n")).collect();
    if in_function {
        format!("function f() {{\n{vars}return v0; }}")
    } else {
        vars
    }
}

#[test]
fn test_many_declarations_compile_in_linear_time() {
    // Per-scope name lookups were linear scans, which made 40,000
    // declarations take seconds (quadratic); they are hash lookups now.
    for in_function in [false, true] {
        let src = many_vars(40_000, in_function);
        let start = std::time::Instant::now();
        let code = compile_source(&src).unwrap();
        let took = start.elapsed();
        assert!(!code.instructions.is_empty());
        assert!(
            took < std::time::Duration::from_secs(2),
            "40,000 declarations (in a function: {in_function}) took {took:?}"
        );
    }
}

#[test]
fn test_hoisting_keeps_declaration_order_and_slots() {
    let src = "function f(a) { var b; var a; function c() {} var b, d; return d; }";
    let script = compile_source(src).unwrap();
    let Some(f) = script.constants.iter().find_map(|c| match c {
        Constant::Function(f) => Some(f),
        _ => None,
    }) else {
        panic!("a function constant");
    };
    // `a` is the parameter's slot; `b`, `d` and `c` follow in order.
    assert_eq!(f.local_count, 4);
    let program = Parser::new("var x, y, x; function y() {} var z;")
        .parse_program()
        .unwrap();
    let code = Compiler::new().compile(&program).unwrap();
    let Some(Constant::GlobalDeclarations(decls)) = code.constants.first() else {
        panic!("DeclareGlobals names global declarations");
    };
    assert_eq!(decls.vars, ["x", "z"]);
    assert_eq!(decls.functions, ["y"]);
}

#[test]
fn test_interrupt_check_aborts_parse_and_compile() {
    let src = many_vars(5_000, true);
    // Parsing: the check runs, and `false` aborts.
    let mut calls = 0;
    let mut stop = || {
        calls += 1;
        false
    };
    let mut parser = Parser::new(&src);
    parser.set_interrupt_check(&mut stop);
    assert!(matches!(parser.parse_program(), Err(Error::Terminated)));
    drop(parser);
    assert_eq!(calls, 1);
    // Compiling: a check that says go on lets it finish.
    let program = Parser::new(&src).parse_program().unwrap();
    let mut calls = 0;
    let mut go_on = || {
        calls += 1;
        true
    };
    let mut compiler = Compiler::new();
    compiler.set_interrupt_check(&mut go_on);
    assert!(compiler.compile_script(&program).is_ok());
    drop(compiler);
    assert!(calls > 1, "{calls}");
    let mut stop = || false;
    let mut compiler = Compiler::new();
    compiler.set_interrupt_check(&mut stop);
    assert!(matches!(
        compiler.compile_script(&program),
        Err(Error::Terminated)
    ));
}

#[test]
fn test_return_outside_a_function_is_a_syntax_error() {
    for src in ["return;", "if (true) { return 1; }", "{ return }"] {
        assert!(
            matches!(compile_source(src), Err(Error::SyntaxError(m)) if m.contains("Illegal return")),
            "{src}"
        );
    }
    compile_ok("function f() { return 1; }");
    compile_ok("var f = function () { if (true) { return; } };");
}

/// The opcodes of the first function of `src`.
fn function_opcodes(src: &str) -> Vec<OpCode> {
    opcodes(&only_template(&compile_ok(src)).code)
}

fn count(opcodes: &[OpCode], opcode: OpCode) -> usize {
    opcodes.iter().filter(|&&o| o == opcode).count()
}

#[test]
fn test_check_init_is_left_out_after_the_declaration() {
    let checks = |src| count(&function_opcodes(src), OpCode::CheckInit);
    assert_eq!(checks("function f() { let x = 1; x; x = 2; { x; } }"), 0);
    assert_eq!(checks("function f() { x; let x; }"), 1);
    assert_eq!(checks("function f() { x = 1; let x; }"), 1);
    assert_eq!(checks("function f() { let x = x; }"), 1);
    assert_eq!(
        checks("function f() { for (let i = 0; i < 3; i++) { i; } }"),
        0
    );
    // A jump to a later case skips the declaration.
    assert_eq!(
        checks("function f(a) { switch (a) { case 0: let x; case 1: x; } }"),
        1
    );
    assert_eq!(checks("function f(a) { var v; v; a; }"), 0);
}

#[test]
fn test_for_let_renews_its_bindings_and_for_const_does_not() {
    let renewals = |src| count(&function_opcodes(src), OpCode::RenewLocal);
    // After the initializer, and before the update.
    assert_eq!(renewals("function f() { for (let i = 0; ; i++) {} }"), 2);
    assert_eq!(
        renewals("function f() { for (let i = 0, j = 0; ; i++) {} }"),
        4
    );
    assert_eq!(renewals("function f() { for (const i = 0; ;) {} }"), 0);
    assert_eq!(renewals("function f() { for (var i = 0; ; i++) {} }"), 0);
}

#[test]
fn test_assignments_to_constants_throw_instead_of_storing() {
    let ops = function_opcodes("function f() { const c = 1; c = 2; }");
    assert_eq!(count(&ops, OpCode::ThrowConstAssign), 1);
    assert_eq!(count(&ops, OpCode::StoreLocal), 1);
    // The name of a function expression: ignored, or an error if strict.
    let ops = |src| opcodes(&only_template(&compile_ok(src)).code);
    let sloppy = ops("(function g() { g = 1; });");
    assert_eq!(count(&sloppy, OpCode::ThrowConstAssign), 0);
    assert_eq!(count(&sloppy, OpCode::StoreLocal), 1);
    let strict = ops("(function g() { 'use strict'; g = 1; });");
    assert_eq!(count(&strict, OpCode::ThrowConstAssign), 1);
}

#[test]
fn test_script_declarations_are_split_by_kind() {
    let bytecode = compile_ok(
        "let a; const b = 1; var c, d; function d() {} { function e() {} function a() {} function c() {} }",
    );
    let Constant::GlobalDeclarations(decls) = &bytecode.constants[0] else {
        panic!("DeclareGlobals names global declarations");
    };
    assert_eq!(decls.lexicals, [("a".into(), false), ("b".into(), true)]);
    assert_eq!(decls.functions, ["d"]);
    assert_eq!(decls.vars, ["c"]);
    assert_eq!(decls.annex_b, ["e", "c"]);
    assert_eq!(count(&opcodes(&bytecode), OpCode::InitGlobalLex), 2);
}

#[test]
fn test_simple_default_values_need_no_dead_zone() {
    let ops = function_opcodes("function f(a, b = 1, c = a + 2) {}");
    assert_eq!(count(&ops, OpCode::ResetLexical), 0);
    let bytecode = compile_ok("function f(a, b = 1) { return arguments; }");
    assert!(!only_template(&bytecode).simple_parameters);
    let ops = function_opcodes("function f(a, b = c, c) {}");
    assert_eq!(count(&ops, OpCode::ResetLexical), 2);
}

#[test]
fn test_early_errors_of_bodies_of_statements() {
    for src in [
        "while (0) function f() {}",
        "do function f() {} while (0);",
        "for (;;) function f() {}",
        "for (var k in {}) function f() {}",
        "with ({}) function f() {}",
        "if (1) l: function f() {}",
        "while (0) l: m: function f() {}",
        "'use strict'; l: function f() {}",
        "'use strict'; { l: function f() {} }",
        "if (1) const c = 1;",
        "{ function f() {} var f; }",
        "try {} catch (e) { function e() {} }",
        "function f() { { let x; { var x; } } }",
        "let x; { var x; }",
        "let x; for (var x;;) {}",
        "let x; for (var x in {}) {}",
    ] {
        assert!(
            matches!(compile_source(src), Err(Error::SyntaxError(_))),
            "{src:?} compiled"
        );
    }
    for src in [
        "l: function f() {}",
        "if (1) function f() {} else function g() {}",
        "{ function f() {} function f() {} }",
        "try {} catch (e) { var e; }",
        "function f() { var x; { let x; } var x; }",
        "function f(arguments) { }",
        "function f() { let arguments; }",
    ] {
        compile_ok(src);
    }
}

// ES2015 slice 2: templates, function kinds and lengths, new.target.

#[test]
fn test_template_literal_compiles_to_concatenation() {
    let ops = opcodes(&compile_ok("var x; `a${x}b`;"));
    assert!(ops.contains(&OpCode::ToString));
    assert!(ops.contains(&OpCode::Add));
    assert!(!opcodes(&compile_ok("`plain`;")).contains(&OpCode::Add));
}

#[test]
fn test_tagged_template_loads_its_site_object() {
    let bytecode = compile_ok("var f; f`a${1}b`;");
    assert!(opcodes(&bytecode).contains(&OpCode::GetTemplateObject));
    let strings = bytecode
        .constants
        .iter()
        .find_map(|c| match c {
            Constant::Template(t) => Some(Arc::clone(t)),
            _ => None,
        })
        .expect("a template constant");
    assert_eq!(strings.raw.len(), 2);
    assert_eq!(strings.cooked[0].as_deref(), Some(&[u16::from(b'a')][..]));
}

#[test]
fn test_function_template_kinds_and_lengths() {
    let normal = only_template(&compile_ok("(function (a, b = 1, c) {});"));
    assert_eq!((normal.kind, normal.length), (TemplateKind::Normal, 1));
    assert!(!normal.simple_parameters);
    let arrow = only_template(&compile_ok("((a, ...r) => r);"));
    assert_eq!((arrow.kind, arrow.length), (TemplateKind::Arrow, 1));
    assert!(opcodes(&arrow.code).contains(&OpCode::RestArguments));
    let method = only_template(&compile_ok("({ m(a, b) {} });"));
    assert_eq!((method.kind, method.length), (TemplateKind::Method, 2));
    assert_eq!(method.name.as_deref(), Some("m"));
    assert!(TemplateKind::Normal.is_constructor());
    assert!(!TemplateKind::Method.is_constructor());
    assert!(TemplateKind::Script.has_lexical_new_target());
    assert_eq!(TemplateKind::default(), TemplateKind::Script);
}

#[test]
fn test_new_target_is_rejected_outside_functions() {
    assert!(compile_source("new.target;").is_err());
    assert!(compile_source("() => new.target;").is_err());
    assert!(compile_source("function f() { return () => new.target; }").is_ok());
}

#[test]
fn test_computed_keys_name_their_functions_at_run_time() {
    let ops = opcodes(&compile_ok(
        "var k; ({ [k]: function () {}, get [k]() {} });",
    ));
    assert_eq!(
        ops.iter()
            .filter(|&&op| op == OpCode::SetFunctionName)
            .count(),
        2
    );
    assert!(ops.contains(&OpCode::ToPropertyKey));
    assert!(!opcodes(&compile_ok("var k; ({ [k]: 1 });")).contains(&OpCode::SetFunctionName));
    assert!(opcodes(&compile_ok("({ __proto__: null });")).contains(&OpCode::SetPrototypeLiteral));
}

#[test]
fn test_async_functions_reject_what_their_code_does_not_catch() {
    let bytecode = compile_ok("async function f(a = 1) { try { await a; } catch (e) {} }");
    let template = &templates(&bytecode)[0];
    assert!(template.is_async);
    assert_eq!(template.kind, TemplateKind::Method);
    let ops = opcodes(&template.code);
    assert_eq!(ops[0], OpCode::AsyncStart);
    assert_eq!(
        &ops[ops.len() - 2..],
        &[OpCode::LoadException, OpCode::AsyncReject]
    );
    assert!(ops.contains(&OpCode::Await));
    // The handler around the whole code is the last, after the `try`'s.
    let handlers = &template.code.handlers;
    let outer = handlers.last().expect("a handler");
    assert_eq!(outer.start, 1);
    assert_eq!(outer.catch_target, Some((ops.len() - 2) as u32));
    assert_eq!(handlers.len(), 2);
    let arrow = compile_ok("var f = async () => 1;");
    let arrow = &templates(&arrow)[0];
    assert!(arrow.is_async);
    assert_eq!(arrow.kind, TemplateKind::Arrow);
    // Plain functions have none of it.
    let plain = compile_ok("function f() { var await = 1; return await; }");
    let plain = &templates(&plain)[0];
    assert!(!plain.is_async);
    assert!(!opcodes(&plain.code).contains(&OpCode::AsyncStart));
}

#[test]
fn test_async_function_declarations_are_no_substatements() {
    for src in [
        "if (1) async function f() {}",
        "while (0) async function f() {}",
        "l: async function f() {}",
        "{ async function f() {} async function f() {} }",
        "{ function f() {} async function f() {} }",
    ] {
        assert!(compile_source(src).is_err(), "{src}");
    }
    // Not hoisted out of blocks as plain functions are (Annex B.3.3).
    assert!(compile_source("{ async function f() {} } f;").is_ok());
}

#[test]
fn test_call_assignment_targets_throw_after_the_call() {
    for src in [
        "f() = 1;",
        "f() += 1;",
        "f()++;",
        "--f();",
        "for (f() in o) {}",
    ] {
        let ops = opcodes(&compile_ok(src));
        let throw = ops
            .iter()
            .position(|op| *op == OpCode::ThrowCallAssign)
            .expect("the throw");
        assert_eq!(ops[throw - 1], OpCode::Pop, "{src}");
        assert!(
            compile_source(&format!("'use strict'; {src}")).is_err(),
            "{src}"
        );
    }
    assert!(compile_source("[f()] = [1];").is_err());
}

#[test]
fn test_generator_bodies_start_suspended_after_their_prologue() {
    let bytecode = compile_ok("function* g(a = 1) { var b; yield a; yield* b; }");
    let template = &templates(&bytecode)[0];
    assert_eq!(template.kind, TemplateKind::Generator);
    let ops = opcodes(&template.code);
    let start = ops
        .iter()
        .position(|op| *op == OpCode::GeneratorStart)
        .expect("a GeneratorStart");
    assert_eq!(
        ops.iter()
            .filter(|op| **op == OpCode::GeneratorStart)
            .count(),
        1
    );
    let first_yield = ops
        .iter()
        .position(|op| *op == OpCode::Yield)
        .expect("a Yield");
    assert!(start < first_yield);
    // `yield* e` is `e; GetIterator; LoadUndefined; YieldDelegate`.
    let delegate = ops
        .iter()
        .position(|op| *op == OpCode::YieldDelegate)
        .expect("a YieldDelegate");
    assert_eq!(
        &ops[delegate - 2..=delegate],
        &[
            OpCode::GetIterator,
            OpCode::LoadUndefined,
            OpCode::YieldDelegate
        ]
    );
    // Plain functions and generator-free code have none of them.
    let plain = compile_ok("function f() { var yield = 1; return yield; }");
    let ops = opcodes(&templates(&plain)[0].code);
    assert!(!ops.contains(&OpCode::GeneratorStart));
    assert!(!ops.contains(&OpCode::Yield));
}

#[test]
fn test_generator_declaration_rules() {
    for src in [
        "if (1) function* g() {}",
        "while (0) function* g() {}",
        "l: function* g() {}",
        "{ function* g() {} var g; }",
        "{ function* g() {} function g() {} }",
        "'use strict'; { function* g() {} function* g() {} }",
    ] {
        assert!(
            matches!(compile_source(src), Err(Error::SyntaxError(_))),
            "{src}"
        );
    }
    for src in [
        "function* g() {} function* g() {}",
        "{ function f() {} function f() {} }",
        "function f() { function* g() {} var g; }",
    ] {
        assert!(compile_source(src).is_ok(), "{src}");
    }
}

#[test]
fn test_class_definitions_compile_to_create_class() {
    let bytecode = compile_ok("class C extends B { m() {} static s() {} get [k]() {} }");
    let ops = opcodes(&bytecode);
    let create = ops
        .iter()
        .position(|op| *op == OpCode::CreateDerivedClass)
        .expect("a CreateDerivedClass");
    assert_eq!(
        ops[create - 1],
        OpCode::Closure,
        "the constructor comes first"
    );
    assert!(!ops.contains(&OpCode::CreateClass));
    let defines: Vec<_> = ops
        .iter()
        .filter(|op| {
            matches!(
                op,
                OpCode::DefineMethod | OpCode::DefineMethodGetter | OpCode::DefineMethodSetter
            )
        })
        .collect();
    assert_eq!(
        defines,
        [
            &OpCode::DefineMethod,
            &OpCode::DefineMethod,
            &OpCode::DefineMethodGetter
        ]
    );
    // No member uses `super`, so none gets a home object.
    assert!(!ops.contains(&OpCode::SetHomeObject));
    let kinds: Vec<_> = templates(&bytecode).iter().map(|t| t.kind).collect();
    assert_eq!(
        kinds,
        [
            TemplateKind::DerivedConstructor,
            TemplateKind::Method,
            TemplateKind::Method,
            TemplateKind::Method
        ]
    );
    assert!(templates(&compile_ok("(class {});"))[0].kind == TemplateKind::BaseConstructor);
}

#[test]
fn test_home_objects_are_set_only_where_super_may_be_used() {
    let count = |src: &str| {
        opcodes(&compile_ok(src))
            .iter()
            .filter(|op| **op == OpCode::SetHomeObject)
            .count()
    };
    assert_eq!(
        count("class C { a() {} b() { super.x; } c() { () => super.y; } }"),
        2
    );
    assert_eq!(
        count("class C { a() { eval(s); } b() { function f() {} } }"),
        1
    );
    assert_eq!(
        count("({ a() { super.x; }, b() {}, get [k]() { return super.k; } });"),
        2
    );
}

#[test]
fn test_derived_constructors_keep_this_in_a_local() {
    let bytecode = compile_ok("class C extends B { constructor() { super(); this.x = 1; } }");
    let template = &templates(&bytecode)[0];
    assert_eq!(template.kind, TemplateKind::DerivedConstructor);
    let slot = template.this_slot.expect("a this slot");
    let ops = opcodes(&template.code);
    assert!(!ops.contains(&OpCode::LoadThis), "{ops:?}");
    assert!(ops.contains(&OpCode::SuperCall));
    assert!(ops.contains(&OpCode::ThrowIfInitialized));
    assert!(
        template.code.instructions.iter().any(|i| {
            i.opcode == OpCode::ResetLexical && i.operand == Some(Operand::Local(slot))
        })
    );
    // The default derived constructor forwards its arguments.
    let default = &templates(&compile_ok("class C extends B {}"))[0];
    assert!(opcodes(&default.code).contains(&OpCode::SuperCallForward));
    let base = &templates(&compile_ok("class C {}"))[0];
    assert_eq!(base.this_slot, None);
    assert!(!opcodes(&base.code).contains(&OpCode::SuperCallForward));
}

#[test]
fn test_super_is_allowed_only_in_methods_and_constructors() {
    for src in [
        "super.x;",
        "super();",
        "function f() { super.x; }",
        "function f() { super(); }",
        "class C { m() { super(); } }",
        "class C { constructor() { super(); } }",
        "class C extends B { m() { super(); } }",
        "class C extends B { constructor() { function f() { super(); } } }",
        "class C { m() { function f() { super.x; } } }",
        "({ m() { super(); } });",
        "({ f: function () { super.x; } });",
        "() => super.x;",
        "delete super;",
    ] {
        assert!(
            matches!(compile_source(src), Err(Error::SyntaxError(_))),
            "{src}"
        );
    }
    for src in [
        "class C { m() { super.x; } static s() { super.y = 1; } get g() { return super.z; } }",
        "class C { constructor() { super.x; } }",
        "class C extends B { constructor() { super(); () => super(); () => () => super.x; } }",
        "class C extends B { constructor() { eval('super()'); } }",
        "({ m() { super.x++; delete super[y]; super.z(); } });",
        "class C { m() { ({ n() { super.x; } }); } }",
    ] {
        assert!(compile_source(src).is_ok(), "{src}");
    }
}

#[test]
fn test_class_declaration_rules() {
    for src in [
        "class C {} class C {}",
        "class C {} var C;",
        "let C; class C {}",
        "while (0) class C {}",
        "if (1) class C {}",
        "l: class C {}",
        "class C { m() { C = 1; } }",
        // All of a class is strict code, its heritage included.
        "class C { m() { with (a) {} } }",
        "class C extends (function () { with (a) {} }) {}",
        "class C { m(a, a) {} }",
        "class C { constructor() { arguments = 1; } }",
        "class C { m() { var yield; } }",
        "class let {}",
        "class yield {}",
        "class C { m() { var static; } }",
    ] {
        let result = compile_source(src);
        // Assigning to the class's inner binding is a TypeError at run
        // time; the rest are early errors.
        if src.contains("C = 1") {
            assert!(result.is_ok(), "{src}");
        } else {
            assert!(matches!(result, Err(Error::SyntaxError(_))), "{src}");
        }
    }
    assert!(compile_source("{ class C {} } class C {}").is_ok());
}
