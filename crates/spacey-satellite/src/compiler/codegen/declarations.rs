//! What a body or block declares, found before it is compiled (ES2015
//! 13.2.5 and 13.1.5-13.1.6: VarDeclaredNames, TopLevelFunctionDeclarations,
//! LexicallyScopedDeclarations), and the block functions Annex B.3.3 gives a
//! `var` binding.
//!
//! None of these look inside function literals: those have their own.

use rustc_hash::FxHashSet;

use crate::ast::*;

/// The `var` names declared anywhere in `body` outside nested functions,
/// each once, in source order: `var` statements and `var` heads of `for`
/// and `for`-`in`/`of`. Function declarations are not included (see
/// [`top_level_functions`] and [`annex_b_functions`]).
pub(crate) fn var_names(body: &[Statement]) -> Vec<String> {
    let mut names = VarNames::default();
    for stmt in body {
        collect_vars(stmt, &mut names);
    }
    names.order
}

/// The `var` names of a body, each once, in source order.
#[derive(Default)]
struct VarNames {
    order: Vec<String>,
    seen: FxHashSet<String>,
}

impl VarNames {
    fn push_declaration(&mut self, decl: &VariableDeclaration) {
        if decl.kind != VariableKind::Var {
            return;
        }
        for name in decl.declarations.iter().flat_map(|d| d.id.bound_names()) {
            if self.seen.insert(name.name.clone()) {
                self.order.push(name.name.clone());
            }
        }
    }
}

fn collect_vars(stmt: &Statement, names: &mut VarNames) {
    match stmt {
        Statement::VariableDeclaration(decl) => names.push_declaration(decl),
        Statement::Block(block) => block.body.iter().for_each(|s| collect_vars(s, names)),
        Statement::If(if_stmt) => {
            collect_vars(&if_stmt.consequent, names);
            if let Some(alt) = &if_stmt.alternate {
                collect_vars(alt, names);
            }
        }
        Statement::While(while_stmt) => collect_vars(&while_stmt.body, names),
        Statement::DoWhile(do_while) => collect_vars(&do_while.body, names),
        Statement::For(for_stmt) => {
            if let Some(ForInit::Declaration(decl)) = &for_stmt.init {
                names.push_declaration(decl);
            }
            collect_vars(&for_stmt.body, names);
        }
        Statement::ForIn(for_in) => {
            if let ForInLeft::Declaration(decl) = &for_in.left {
                names.push_declaration(decl);
            }
            collect_vars(&for_in.body, names);
        }
        Statement::ForOf(for_of) => {
            if let ForInLeft::Declaration(decl) = &for_of.left {
                names.push_declaration(decl);
            }
            collect_vars(&for_of.body, names);
        }
        Statement::Switch(switch_stmt) => switch_stmt
            .cases
            .iter()
            .flat_map(|case| case.consequent.iter())
            .for_each(|s| collect_vars(s, names)),
        Statement::Try(try_stmt) => {
            try_stmt
                .block
                .body
                .iter()
                .for_each(|s| collect_vars(s, names));
            if let Some(handler) = &try_stmt.handler {
                handler
                    .body
                    .body
                    .iter()
                    .for_each(|s| collect_vars(s, names));
            }
            if let Some(finalizer) = &try_stmt.finalizer {
                finalizer.body.iter().for_each(|s| collect_vars(s, names));
            }
        }
        Statement::With(with_stmt) => collect_vars(&with_stmt.body, names),
        Statement::Labeled(labeled) => collect_vars(&labeled.body, names),
        _ => {}
    }
}

/// The function declarations directly in `body`, also through labels, in
/// source order. At the top level of a function body or script they are
/// `var`-scoped; in a block they are lexical (see [`block_functions`]).
pub(crate) fn top_level_functions(body: &[Statement]) -> Vec<&FunctionDeclaration> {
    body.iter().filter_map(labelled_function).collect()
}

/// The function declarations directly in a block's `body` (also through
/// labels): lexical to the block.
pub(crate) fn block_functions(body: &[Statement]) -> Vec<&FunctionDeclaration> {
    top_level_functions(body)
}

/// Whether a generator declaration of the block `body` is named `name`,
/// which no other declaration of the block may share, even in non-strict
/// code (Annex B.3.3.4 covers only plain functions).
pub(crate) fn block_generator_named(body: &[&Statement], name: &str) -> bool {
    body.iter()
        .filter_map(|stmt| labelled_function(stmt))
        .any(|f| (f.is_generator || f.is_async) && f.id.name == name)
}

/// The function declaration `stmt` is, through any labels.
pub(crate) fn labelled_function(stmt: &Statement) -> Option<&FunctionDeclaration> {
    match stmt {
        Statement::FunctionDeclaration(f) => Some(f),
        Statement::Labeled(labeled) => labelled_function(&labeled.body),
        _ => None,
    }
}

/// The `let` and `const` declarations directly in `body`.
pub(crate) fn lexical_declarations(body: &[Statement]) -> Vec<&VariableDeclaration> {
    body.iter()
        .filter_map(|stmt| match stmt {
            Statement::VariableDeclaration(decl) if decl.kind != VariableKind::Var => Some(decl),
            _ => None,
        })
        .collect()
}

/// The names `body`'s `let`, `const` and (when `with_functions`) function
/// declarations bind in its scope.
fn lexical_names(body: &[Statement], with_functions: bool) -> FxHashSet<&str> {
    let mut names: FxHashSet<&str> = lexical_declarations(body)
        .into_iter()
        .flat_map(|decl| decl.declarations.iter())
        .flat_map(|declarator| declarator.id.bound_names())
        .map(|name| name.name.as_str())
        .collect();
    if with_functions {
        names.extend(
            block_functions(body)
                .into_iter()
                .map(|f| f.id.name.as_str()),
        );
    }
    names
}

/// The function declarations directly in blocks of the non-strict `body`
/// (not under a label) that also get a `var` binding in the body's scope (Annex B.3.3.1-3): those whose
/// name no enclosing scope between the block and the body declares
/// lexically (the body's own `let`/`const` included), and for which
/// `excluded` is false. Includes a function that is the branch of an `if`
/// (Annex B.3.4), which is treated as if in a block.
pub(crate) fn annex_b_functions<'a>(
    body: &'a [Statement],
    excluded: &dyn Fn(&str) -> bool,
) -> Vec<&'a FunctionDeclaration> {
    let mut walk = AnnexB {
        enclosing: vec![lexical_names(body, false)],
        excluded,
        found: Vec::new(),
    };
    for stmt in body {
        walk.statement(stmt);
    }
    walk.found
}

struct AnnexB<'a, 'e> {
    /// The lexical names of each scope around the current position, the
    /// body's first.
    enclosing: Vec<FxHashSet<&'a str>>,
    excluded: &'e dyn Fn(&str) -> bool,
    found: Vec<&'a FunctionDeclaration>,
}

impl<'a> AnnexB<'a, '_> {
    /// Visits the statements of a block-like scope.
    fn block(&mut self, body: &'a [Statement]) {
        // Only one directly in the block: a labelled function is the
        // block's alone.
        for stmt in body {
            let Statement::FunctionDeclaration(f) = stmt else {
                continue;
            };
            let name = f.id.name.as_str();
            if !f.is_generator
                && !f.is_async
                && !(self.excluded)(name)
                && !self.enclosing.iter().any(|names| names.contains(name))
            {
                self.found.push(f);
            }
        }
        self.enclosing.push(lexical_names(body, true));
        for stmt in body {
            self.statement(stmt);
        }
        self.enclosing.pop();
    }

    /// Visits a statement other than as a function declaration: those are
    /// found where they are directly in a block (see `block`).
    fn statement(&mut self, stmt: &'a Statement) {
        match stmt {
            Statement::Block(block) => self.block(&block.body),
            Statement::If(if_stmt) => {
                self.branch(&if_stmt.consequent);
                if let Some(alt) = &if_stmt.alternate {
                    self.branch(alt);
                }
            }
            Statement::While(while_stmt) => self.statement(&while_stmt.body),
            Statement::DoWhile(do_while) => self.statement(&do_while.body),
            Statement::For(for_stmt) => {
                let head = match &for_stmt.init {
                    Some(ForInit::Declaration(decl)) if decl.kind != VariableKind::Var => {
                        declarator_names(decl)
                    }
                    _ => FxHashSet::default(),
                };
                self.enclosing.push(head);
                self.statement(&for_stmt.body);
                self.enclosing.pop();
            }
            Statement::ForIn(ForInStatement { left, body, .. })
            | Statement::ForOf(ForOfStatement { left, body, .. }) => {
                let head = match left {
                    ForInLeft::Declaration(decl) if decl.kind != VariableKind::Var => {
                        declarator_names(decl)
                    }
                    _ => FxHashSet::default(),
                };
                self.enclosing.push(head);
                self.statement(body);
                self.enclosing.pop();
            }
            Statement::Switch(switch_stmt) => {
                let body: Vec<&'a Statement> = switch_stmt
                    .cases
                    .iter()
                    .flat_map(|case| case.consequent.iter())
                    .collect();
                self.switch_block(&body);
            }
            Statement::Try(try_stmt) => {
                self.block(&try_stmt.block.body);
                if let Some(handler) = &try_stmt.handler {
                    // A function named like the catch parameter is a
                    // SyntaxError (ES2015 13.15.1), found when compiled.
                    self.block(&handler.body.body);
                }
                if let Some(finalizer) = &try_stmt.finalizer {
                    self.block(&finalizer.body);
                }
            }
            Statement::With(with_stmt) => self.statement(&with_stmt.body),
            Statement::Labeled(labeled) => self.statement(&labeled.body),
            _ => {}
        }
    }

    /// Visits the branch of an `if`: a function declaration there is in a
    /// block of its own (Annex B.3.4).
    fn branch(&mut self, stmt: &'a Statement) {
        if matches!(stmt, Statement::FunctionDeclaration(_)) {
            self.block(std::slice::from_ref(stmt));
        } else {
            self.statement(stmt);
        }
    }

    /// Visits the case clauses of a `switch`, one scope for all of them.
    fn switch_block(&mut self, body: &[&'a Statement]) {
        let mut names = FxHashSet::default();
        for &stmt in body {
            if let Statement::VariableDeclaration(decl) = stmt
                && decl.kind != VariableKind::Var
            {
                names.extend(declarator_names(decl));
            }
            if let Some(f) = labelled_function(stmt) {
                let name = f.id.name.as_str();
                let direct = matches!(stmt, Statement::FunctionDeclaration(_));
                if direct
                    && !f.is_generator
                    && !f.is_async
                    && !(self.excluded)(name)
                    && !self.enclosing.iter().any(|n| n.contains(name))
                {
                    self.found.push(f);
                }
                names.insert(name);
            }
        }
        self.enclosing.push(names);
        for &stmt in body {
            self.statement(stmt);
        }
        self.enclosing.pop();
    }
}

/// The names a `let`/`const`/`var` declaration binds.
fn declarator_names(decl: &VariableDeclaration) -> FxHashSet<&str> {
    decl.declarations
        .iter()
        .flat_map(|declarator| declarator.id.bound_names())
        .map(|name| name.name.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Parser;

    fn parse(src: &str) -> Program {
        Parser::new(src).parse_program().unwrap()
    }

    fn names(functions: &[&FunctionDeclaration]) -> Vec<String> {
        functions.iter().map(|f| f.id.name.clone()).collect()
    }

    #[test]
    fn test_var_names_go_through_blocks_but_not_functions() {
        let program = parse(
            "var a; { var b; let c; } for (var d;;) {} for (var e in o) {} \
             try { var f } catch (x) { var g } finally { var h } \
             switch (1) { case 1: var i; } l: var j; with (o) var k; \
             function n() { var m; } if (1) var a;",
        );
        assert_eq!(
            var_names(&program.body),
            ["a", "b", "d", "e", "f", "g", "h", "i", "j", "k"]
        );
    }

    #[test]
    fn test_top_level_functions_and_lexical_declarations() {
        let program = parse(
            "function f() {} l: function g() {} { function h() {} } let x, y; const z = 1; var v;",
        );
        assert_eq!(names(&top_level_functions(&program.body)), ["f", "g"]);
        let lexical: Vec<_> = lexical_declarations(&program.body)
            .iter()
            .flat_map(|d| d.declarations.iter().flat_map(|d| d.id.bound_names()))
            .map(|n| n.name.clone())
            .collect();
        assert_eq!(lexical, ["x", "y", "z"]);
    }

    #[test]
    fn test_annex_b_skips_names_declared_lexically_around_the_block() {
        let program = parse(
            "{ function a() {} } \
             let b; { function b() {} } \
             { let c; { function c() {} } } \
             for (let d;;) { function d() {} } \
             try {} catch (e) { function e() {} } \
             if (1) function f() {} \
             switch (1) { case 1: function g() {} } \
             { l: for (;;) { function h() {} } } { l: m: { function i() {} } } \
             { l: function j() {} } switch (1) { case 1: l: function k() {} } \
             { function p() {} }",
        );
        let found = annex_b_functions(&program.body, &|name| name == "p");
        assert_eq!(names(&found), ["a", "e", "f", "g", "h", "i"]);
    }
}
