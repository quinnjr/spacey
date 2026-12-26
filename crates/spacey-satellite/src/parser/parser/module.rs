//! Module code (ES2015 15.2): `import` and `export` declarations, the
//! entries ParseModule records (15.2.1.16.1), and the module's early
//! errors (15.2.1.1, 15.2.3.1).

use std::collections::HashSet;

use crate::Error;
use crate::ast::*;
use crate::compiler::codegen::declarations::{
    lexical_declarations, top_level_functions, var_names,
};
use crate::lexer::TokenKind;
use crate::stack_budget::StackScope;

use super::Parser;

/// A `SyntaxError` with `message`.
fn syntax_error(message: impl Into<String>) -> Error {
    Error::SyntaxError(message.into())
}

impl Parser<'_> {
    /// Parses the source as a module (ES2015 15.2): strict code, whose
    /// top level may hold `import` and `export` declarations.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::ast::ImportName;
    /// use spacey_satellite::parser::Parser;
    ///
    /// let module = Parser::new("import { a as b } from './m.js'; export let c = b;")
    ///     .parse_module()
    ///     .unwrap();
    /// assert_eq!(module.requests, ["./m.js"]);
    /// assert_eq!(module.imports[0].import_name, ImportName::Name("a".into()));
    /// assert_eq!(module.local_exports[0].export_name.as_deref(), Some("c"));
    /// ```
    ///
    /// # Errors
    ///
    /// A `SyntaxError` for invalid syntax or an early error, such as an
    /// export of a name the module does not declare:
    ///
    /// ```
    /// use spacey_satellite::parser::Parser;
    ///
    /// assert!(Parser::new("export { missing };").parse_module().is_err());
    /// ```
    pub fn parse_module(&mut self) -> Result<Module, Error> {
        let _scope = StackScope::enter();
        self.strict = true;
        let mut module = Module::default();
        // The exports of import bindings, sorted out once every import is
        // known (ParseModule step 10).
        let mut exported_bindings = Vec::new();
        while !self.is_at_end() {
            match self.current.kind {
                TokenKind::Import if !self.import_starts_expression() => {
                    self.parse_import_declaration(&mut module)?;
                }
                TokenKind::Export => {
                    self.parse_export_declaration(&mut module, &mut exported_bindings)?;
                }
                _ => {
                    let statement = self.parse_statement()?;
                    module.body.push(statement);
                }
            }
        }
        sort_exports(&mut module, exported_bindings);
        check_module_early_errors(&module)?;
        Ok(module)
    }

    /// Whether the `import` at hand starts an expression (`import(` or
    /// `import.`, ES2020), not a declaration.
    fn import_starts_expression(&self) -> bool {
        matches!(
            self.scanner.clone().peek_token().kind,
            TokenKind::LeftParen | TokenKind::Dot
        )
    }

    /// Whether the current token is the contextual word `word`.
    /// Spelt without escapes, as a contextual keyword must be (ES2015
    /// 11.6.2).
    fn at_word(&self, word: &str) -> bool {
        let named = matches!(&self.current.kind, TokenKind::Identifier(name) if name == word)
            || (self.current.kind.identifier_name() == Some(word)
                && !matches!(self.current.kind, TokenKind::String(_)));
        named && self.current.span.end - self.current.span.start == word.len()
    }

    /// Consumes the contextual word `word`.
    fn expect_word(&mut self, word: &str) -> Result<(), Error> {
        if !self.at_word(word) {
            return Err(syntax_error(format!(
                "Expected '{word}', found {:?}",
                self.current.kind
            )));
        }
        self.advance();
        Ok(())
    }

    /// A ModuleSpecifier: a string literal.
    fn parse_module_specifier(&mut self) -> Result<String, Error> {
        let TokenKind::String(specifier) = &self.current.kind else {
            return Err(syntax_error(format!(
                "Expected a module specifier, found {:?}",
                self.current.kind
            )));
        };
        let specifier = specifier.clone();
        self.advance();
        Ok(specifier)
    }

    /// An ImportedBinding: a BindingIdentifier of strict module code.
    fn parse_imported_binding(&mut self) -> Result<String, Error> {
        let id = self.expect_identifier()?;
        check_module_binding(&id.name)?;
        Ok(id.name)
    }

    /// `import ...;` (ES2015 15.2.2).
    fn parse_import_declaration(&mut self, module: &mut Module) -> Result<(), Error> {
        self.advance(); // `import`
        if matches!(self.current.kind, TokenKind::String(_)) {
            let specifier = self.parse_module_specifier()?;
            self.consume_semicolon()?;
            add_request(module, &specifier);
            return Ok(());
        }
        let mut bindings: Vec<(ImportName, String)> = Vec::new();
        let mut needs_more = true;
        if !self.check(&TokenKind::Star) && !self.check(&TokenKind::LeftBrace) {
            let local = self.parse_imported_binding()?;
            bindings.push((ImportName::Name("default".into()), local));
            needs_more = self.check(&TokenKind::Comma);
            if needs_more {
                self.advance();
            }
        }
        if needs_more {
            if self.check(&TokenKind::Star) {
                self.advance();
                self.expect_word("as")?;
                let local = self.parse_imported_binding()?;
                bindings.push((ImportName::Namespace, local));
            } else if self.check(&TokenKind::LeftBrace) {
                self.parse_named_imports(&mut bindings)?;
            } else {
                return Err(syntax_error(format!(
                    "Unexpected token {:?} in an import",
                    self.current.kind
                )));
            }
        }
        self.expect_word("from")?;
        let specifier = self.parse_module_specifier()?;
        self.consume_semicolon()?;
        add_request(module, &specifier);
        for (import_name, local_name) in bindings {
            module.imports.push(ImportEntry {
                module_request: specifier.clone(),
                import_name,
                local_name,
            });
        }
        Ok(())
    }

    /// `{ a, b as c, }` of an import.
    fn parse_named_imports(
        &mut self,
        bindings: &mut Vec<(ImportName, String)>,
    ) -> Result<(), Error> {
        self.advance(); // `{`
        while !self.check(&TokenKind::RightBrace) {
            // `{ if as x }`: an IdentifierName may be imported only under
            // another name.
            let is_identifier = matches!(self.current.kind, TokenKind::Identifier(_));
            let Some(name) = self.current.kind.identifier_name().map(str::to_owned) else {
                return Err(syntax_error(format!(
                    "Unexpected token {:?} in an import",
                    self.current.kind
                )));
            };
            self.advance();
            let local = if self.at_word("as") {
                self.advance();
                self.parse_imported_binding()?
            } else {
                if !is_identifier {
                    return Err(syntax_error(format!(
                        "Unexpected reserved word '{name}' in an import"
                    )));
                }
                check_module_binding(&name)?;
                name.clone()
            };
            bindings.push((ImportName::Name(name), local));
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }
        self.expect(&TokenKind::RightBrace)
    }

    /// `export ...;` (ES2015 15.2.3). `exported_bindings` collects the
    /// local exports of `export { ... };`, whose entries depend on the
    /// imports.
    fn parse_export_declaration(
        &mut self,
        module: &mut Module,
        exported_bindings: &mut Vec<(String, String)>,
    ) -> Result<(), Error> {
        self.advance(); // `export`
        match &self.current.kind {
            TokenKind::Star => {
                self.advance();
                // `export * as ns from` (ES2020, which Test262's module
                // tests use alongside ES2015's forms).
                let namespace = if self.at_word("as") {
                    self.advance();
                    Some(self.expect_identifier_name()?.name)
                } else {
                    None
                };
                self.expect_word("from")?;
                let specifier = self.parse_module_specifier()?;
                self.consume_semicolon()?;
                add_request(module, &specifier);
                let entry = ExportEntry {
                    export_name: namespace,
                    module_request: Some(specifier),
                    import_name: None,
                    local_name: None,
                };
                if entry.export_name.is_some() {
                    module.indirect_exports.push(entry);
                } else {
                    module.star_exports.push(entry);
                }
            }
            TokenKind::LeftBrace => {
                let specifiers = self.parse_export_clause()?;
                if self.at_word("from") {
                    self.advance();
                    let specifier = self.parse_module_specifier()?;
                    self.consume_semicolon()?;
                    add_request(module, &specifier);
                    for (local, exported, _) in specifiers {
                        module.indirect_exports.push(ExportEntry {
                            export_name: Some(exported),
                            module_request: Some(specifier.clone()),
                            import_name: Some(local),
                            local_name: None,
                        });
                    }
                } else {
                    self.consume_semicolon()?;
                    for (local, exported, is_identifier) in specifiers {
                        // Without `from`, each name is a reference to a
                        // binding (15.2.3.1).
                        if !is_identifier {
                            return Err(syntax_error(format!(
                                "Unexpected reserved word '{local}' in an export"
                            )));
                        }
                        check_module_reference(&local)?;
                        exported_bindings.push((local, exported));
                    }
                }
            }
            TokenKind::Default => {
                self.advance();
                self.parse_export_default(module)?;
            }
            TokenKind::Var | TokenKind::Let | TokenKind::Const => {
                let statement = self.parse_variable_declaration()?;
                if let Statement::VariableDeclaration(decl) = &statement {
                    for declarator in &decl.declarations {
                        for name in declarator.id.bound_names() {
                            add_local_export(module, &name.name, &name.name);
                        }
                    }
                }
                module.body.push(statement);
            }
            TokenKind::Function => {
                let statement = self.parse_statement()?;
                if let Statement::FunctionDeclaration(f) = &statement {
                    add_local_export(module, &f.id.name, &f.id.name);
                }
                module.body.push(statement);
            }
            TokenKind::Identifier(_) if self.at_async_function() => {
                let statement = self.parse_async_function_declaration()?;
                if let Statement::FunctionDeclaration(f) = &statement {
                    add_local_export(module, &f.id.name, &f.id.name);
                }
                module.body.push(statement);
            }
            TokenKind::Class => {
                let statement = self.parse_statement()?;
                if let Some(name) = declared_class_name(&statement) {
                    add_local_export(module, &name, &name);
                }
                module.body.push(statement);
            }
            _ => {
                return Err(syntax_error(format!(
                    "Unexpected token {:?} after export",
                    self.current.kind
                )));
            }
        }
        Ok(())
    }

    /// `{ a, b as c, }` of an export: each name, the name it is exported
    /// as, and whether the first is an identifier (not a reserved word).
    fn parse_export_clause(&mut self) -> Result<Vec<(String, String, bool)>, Error> {
        self.advance(); // `{`
        let mut specifiers = Vec::new();
        while !self.check(&TokenKind::RightBrace) {
            let is_identifier = matches!(self.current.kind, TokenKind::Identifier(_));
            let local = self.expect_identifier_name()?.name;
            let exported = if self.at_word("as") {
                self.advance();
                self.expect_identifier_name()?.name
            } else {
                local.clone()
            };
            specifiers.push((local, exported, is_identifier));
            if !self.check(&TokenKind::Comma) {
                break;
            }
            self.advance();
        }
        self.expect(&TokenKind::RightBrace)?;
        Ok(specifiers)
    }

    /// `export default function ...`, or with `is_async` `export default
    /// async function ...` (ES2017 15.2.3), at the `function` or `async`.
    /// An anonymous one binds `*default*`.
    fn parse_export_default_function(
        &mut self,
        module: &mut Module,
        is_async: bool,
    ) -> Result<(), Error> {
        let start = self.current.span.start;
        let anonymous = {
            let mut ahead = self.scanner.clone();
            let mut next = ahead.next_token().kind;
            if is_async {
                next = ahead.next_token().kind;
            }
            if next == TokenKind::Star {
                next = ahead.next_token().kind;
            }
            next == TokenKind::LeftParen
        };
        if !anonymous {
            let statement = self.parse_statement()?;
            if let Statement::FunctionDeclaration(f) = &statement {
                add_local_export(module, "default", &f.id.name);
            }
            module.body.push(statement);
            return Ok(());
        }
        if is_async {
            self.advance(); // `async`
            self.reject_async_generator()?;
        }
        self.advance(); // `function`
        let generator = self.eat_star();
        let id = Identifier {
            name: DEFAULT_BINDING.to_owned(),
        };
        self.async_next = is_async;
        let mut statement = self.in_function(generator, |this| {
            this.parse_function_declaration_rest(start, id, generator)
        })?;
        if let Statement::FunctionDeclaration(f) = &mut statement {
            f.is_async = is_async;
        }
        module.body.push(statement);
        add_local_export(module, "default", DEFAULT_BINDING);
        Ok(())
    }

    /// `export default ...` (ES2015 15.2.3), after `default`.
    fn parse_export_default(&mut self, module: &mut Module) -> Result<(), Error> {
        match self.current.kind {
            TokenKind::Function => self.parse_export_default_function(module, false)?,
            TokenKind::Identifier(_) if self.at_async_function() => {
                self.parse_export_default_function(module, true)?;
            }
            TokenKind::Class => {
                let class = self.with_in_allowed(true, |this| this.parse_class(false))?;
                let name = class
                    .id
                    .as_ref()
                    .map_or_else(|| DEFAULT_BINDING.to_owned(), |id| id.name.clone());
                module
                    .body
                    .push(Statement::VariableDeclaration(VariableDeclaration {
                        kind: VariableKind::Let,
                        declarations: vec![VariableDeclarator {
                            id: Pattern::Identifier(Identifier { name: name.clone() }),
                            init: Some(Expression::Class(Box::new(class))),
                        }],
                        line: 0,
                    }));
                add_local_export(module, "default", &name);
            }
            _ => {
                let value = self.with_in_allowed(true, Self::parse_assignment)?;
                self.consume_semicolon()?;
                module
                    .body
                    .push(Statement::VariableDeclaration(VariableDeclaration {
                        kind: VariableKind::Let,
                        declarations: vec![VariableDeclarator {
                            id: Pattern::Identifier(Identifier {
                                name: DEFAULT_BINDING.to_owned(),
                            }),
                            init: Some(value),
                        }],
                        line: 0,
                    }));
                add_local_export(module, "default", DEFAULT_BINDING);
            }
        }
        Ok(())
    }
}

/// Adds `specifier` to the module's requests, once.
fn add_request(module: &mut Module, specifier: &str) {
    if !module.requests.iter().any(|r| r == specifier) {
        module.requests.push(specifier.to_owned());
    }
}

/// Adds the local export of `local` as `exported`.
fn add_local_export(module: &mut Module, exported: &str, local: &str) {
    module.local_exports.push(ExportEntry {
        export_name: Some(exported.to_owned()),
        module_request: None,
        import_name: None,
        local_name: Some(local.to_owned()),
    });
}

/// The name a class declaration (lowered to a `let`) binds.
fn declared_class_name(statement: &Statement) -> Option<String> {
    let Statement::VariableDeclaration(decl) = statement else {
        return None;
    };
    match &decl.declarations.first()?.id {
        Pattern::Identifier(id) => Some(id.name.clone()),
        _ => None,
    }
}

/// ParseModule step 10 (ES2015 15.2.1.16.1): an exported binding that an
/// import binds becomes an indirect export of that import (of the whole
/// namespace for `import * as`, as ES2022 has it, so that two modules
/// exporting one namespace are not ambiguous); any other stays local.
fn sort_exports(module: &mut Module, exported: Vec<(String, String)>) {
    for (local, export_name) in exported {
        let import = module.imports.iter().find(|i| i.local_name == local);
        match import {
            Some(ImportEntry {
                module_request,
                import_name,
                ..
            }) => {
                let import_name = match import_name {
                    ImportName::Name(name) => Some(name.clone()),
                    ImportName::Namespace => None,
                };
                module.indirect_exports.push(ExportEntry {
                    export_name: Some(export_name),
                    module_request: Some(module_request.clone()),
                    import_name,
                    local_name: None,
                });
            }
            None => add_local_export(module, &export_name, &local),
        }
    }
}

/// A `SyntaxError` unless `name` may be bound in module code: not `eval`,
/// `arguments`, `await` or a strict-only reserved word.
fn check_module_binding(name: &str) -> Result<(), Error> {
    if matches!(name, "eval" | "arguments") {
        return Err(syntax_error(format!(
            "'{name}' cannot be declared in strict mode"
        )));
    }
    check_module_reference(name)
}

/// A `SyntaxError` if `name` is a reserved word of module code: `await`
/// (ES2015 11.6.2.2 with the Module goal) or a strict-only one.
fn check_module_reference(name: &str) -> Result<(), Error> {
    let reserved = matches!(
        name,
        "await"
            | "implements"
            | "interface"
            | "let"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "static"
            | "yield"
    );
    if reserved {
        return Err(syntax_error(format!(
            "Unexpected reserved word '{name}' in module code"
        )));
    }
    Ok(())
}

/// The early errors of a module's declarations (ES2015 15.2.1.1).
fn check_module_early_errors(module: &Module) -> Result<(), Error> {
    let mut lexical: HashSet<&str> = HashSet::new();
    let names = module
        .imports
        .iter()
        .map(|i| i.local_name.as_str())
        .chain(
            top_level_functions(&module.body)
                .into_iter()
                .map(|f| f.id.name.as_str()),
        )
        .chain(
            lexical_declarations(&module.body)
                .into_iter()
                .flat_map(|d| d.declarations.iter())
                .flat_map(|d| d.id.bound_names())
                .map(|id| id.name.as_str()),
        );
    for name in names {
        if !lexical.insert(name) {
            return Err(syntax_error(format!(
                "Identifier '{name}' has already been declared"
            )));
        }
    }
    let vars = var_names(&module.body);
    if let Some(name) = vars.iter().find(|v| lexical.contains(v.as_str())) {
        return Err(syntax_error(format!(
            "Identifier '{name}' has already been declared"
        )));
    }
    let mut exported = HashSet::new();
    let export_names = module
        .local_exports
        .iter()
        .chain(&module.indirect_exports)
        .filter_map(|e| e.export_name.as_deref());
    for name in export_names {
        if !exported.insert(name) {
            return Err(syntax_error(format!("Duplicate export of '{name}'")));
        }
    }
    for entry in &module.local_exports {
        let Some(local) = entry.local_name.as_deref() else {
            continue;
        };
        if !lexical.contains(local) && !vars.iter().any(|v| v == local) {
            return Err(syntax_error(format!(
                "Export '{local}' is not defined in module"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> Module {
        Parser::new(source)
            .parse_module()
            .unwrap_or_else(|e| panic!("{source}: {e:?}"))
    }

    /// Asserts that `source` has an early error, found by the parser or,
    /// for those the compiler checks, by compiling it.
    fn rejects(source: &str) {
        let Ok(module) = Parser::new(source).parse_module() else {
            return;
        };
        let compiled = crate::compiler::Compiler::new().compile_module(&module);
        assert!(compiled.is_err(), "{source} compiled");
    }

    fn import(request: &str, name: ImportName, local: &str) -> ImportEntry {
        ImportEntry {
            module_request: request.into(),
            import_name: name,
            local_name: local.into(),
        }
    }

    fn named(name: &str) -> ImportName {
        ImportName::Name(name.into())
    }

    fn export(
        name: Option<&str>,
        request: Option<&str>,
        import: Option<&str>,
        local: Option<&str>,
    ) -> ExportEntry {
        ExportEntry {
            export_name: name.map(Into::into),
            module_request: request.map(Into::into),
            import_name: import.map(Into::into),
            local_name: local.map(Into::into),
        }
    }

    #[test]
    fn test_import_forms() {
        let m = parse(
            "import 'a'; import d from 'b'; import * as ns from 'c'; \
             import d2, { x, y as z, default as w, if as i, } from 'b'; import e, * as ns2 from 'a';",
        );
        assert_eq!(m.requests, ["a", "b", "c"]);
        assert_eq!(
            m.imports,
            [
                import("b", named("default"), "d"),
                import("c", ImportName::Namespace, "ns"),
                import("b", named("default"), "d2"),
                import("b", named("x"), "x"),
                import("b", named("y"), "z"),
                import("b", named("default"), "w"),
                import("b", named("if"), "i"),
                import("a", named("default"), "e"),
                import("a", ImportName::Namespace, "ns2"),
            ]
        );
        assert!(m.body.is_empty());
    }

    #[test]
    fn test_export_forms() {
        let m = parse(
            "export var a = 1, [b] = [2]; export let c; export const d = 0; \
             export function f() {} export function* g() {} export class C {} \
             var h; export { h, h as i, f as default }; \
             export { x as y, z } from 'm'; export * from 'n'; export * as ns from 'o';",
        );
        let local = |e: &str, l: &str| export(Some(e), None, None, Some(l));
        assert_eq!(
            m.local_exports,
            [
                local("a", "a"),
                local("b", "b"),
                local("c", "c"),
                local("d", "d"),
                local("f", "f"),
                local("g", "g"),
                local("C", "C"),
                local("h", "h"),
                local("i", "h"),
                local("default", "f"),
            ]
        );
        assert_eq!(
            m.indirect_exports,
            [
                export(Some("y"), Some("m"), Some("x"), None),
                export(Some("z"), Some("m"), Some("z"), None),
                export(Some("ns"), Some("o"), None, None),
            ]
        );
        assert_eq!(m.star_exports, [export(None, Some("n"), None, None)]);
        assert_eq!(m.requests, ["m", "n", "o"]);
    }

    #[test]
    fn test_exported_imports_become_indirect() {
        let m =
            parse("import { a as b } from 'm'; import * as ns from 'n'; export { b as c, ns };");
        assert!(m.local_exports.is_empty());
        assert_eq!(
            m.indirect_exports,
            [
                export(Some("c"), Some("m"), Some("a"), None),
                export(Some("ns"), Some("n"), None, None),
            ]
        );
    }

    #[test]
    fn test_export_default_forms() {
        let binding = |m: &Module| m.local_exports[0].local_name.clone().unwrap();
        assert_eq!(
            binding(&parse("export default function () {}")),
            DEFAULT_BINDING
        );
        assert_eq!(
            binding(&parse("export default function* () {}")),
            DEFAULT_BINDING
        );
        assert_eq!(binding(&parse("export default function f() {}")), "f");
        assert_eq!(binding(&parse("export default class {}")), DEFAULT_BINDING);
        assert_eq!(binding(&parse("export default class K {}")), "K");
        let m = parse("export default 1 + 2;");
        assert_eq!(binding(&m), DEFAULT_BINDING);
        assert!(
            matches!(&m.body[0], Statement::VariableDeclaration(d) if d.kind == VariableKind::Let)
        );
        // A function expression in parentheses is an expression.
        assert_eq!(
            binding(&parse("export default (function g() {});")),
            DEFAULT_BINDING
        );
    }

    #[test]
    fn test_module_early_errors() {
        for source in [
            "let a; let a;",
            "import a from 'm'; let a;",
            "import { a, b as a } from 'm';",
            "function f() {} let f;",
            "function f() {} function f() {}",
            "let x; var x;",
            "export let a; export { a };",
            "export default 1; export default 2;",
            "export { missing };",
            "export { a as b } ; var c;",
            "export { if };",
            "import { if } from 'm';",
            "import { a as if } from 'm';",
            "import eval from 'm';",
            "import { a as arguments } from 'm';",
            "import await from 'm';",
            "import { yield } from 'm';",
            "export { await };",
            "var await;",
            "function f() { import 'x'; }",
            "{ export var a; }",
            "if (1) import 'm';",
            "import * from 'm';",
            "import { a } 'm';",
            "import a, from 'm';",
            "import a from m;",
            "export * from m;",
            "export { a } from;",
            "export 1;",
            "import { x \\u0061s y } from 'm';",
            "import x fr\\u006fm 'm';",
            "with ({}) {}",
            "<!-- html comment",
            "label: { label: 0; }",
        ] {
            rejects(source);
        }
    }

    #[test]
    fn test_module_allows_what_scripts_allow() {
        for source in [
            "var a; var a; function g() { var await2; } if (true) {} export { a as await };",
            "x: while (true) { y: { break x; } } x: { }",
            "function f() { a: { } } a: { }",
        ] {
            let module = parse(source);
            assert!(
                crate::compiler::Compiler::new()
                    .compile_module(&module)
                    .is_ok(),
                "{source}"
            );
        }
        // `import` with `(` or `.` is no declaration (ES2020's `import()`
        // and `import.meta`): left to the expression parser.
        assert!(Parser::new("import('m');").import_starts_expression());
        assert!(Parser::new("import.meta;").import_starts_expression());
        assert!(!Parser::new("import 'm';").import_starts_expression());
    }
}
