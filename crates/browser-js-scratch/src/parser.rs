//! Recursive-descent parser for the supported JavaScript subset.

use crate::ast::{
    ArrayElement, ArrayPatternElement, ArrowBody, AssignOp, AssignTarget, BinaryOp, CallArg,
    CatchClause, ClassMember, ClassMemberKind, Expr, ExprKind, ForInit, ImportBinding,
    ImportedBinding, LogicalOp, MemberProp, Module, ModuleExport, ModuleExportAll, ModuleImport,
    ObjectPatternProperty, ObjectPropKind, ObjectProperty, Param, Pattern, PatternKey,
    PatternTarget, PropKey, Stmt, StmtKind, SwitchCase, UnaryOp, UpdateOp, VarDeclarator, VarKind,
};
use crate::error::JsError;
use crate::lexer::{Keyword, Punct, Span, TemplateExprSource, Token, TokenKind, tokenize};
use crate::value::number_to_string;

type ClassHeader = (Option<String>, Option<Box<Expr>>, Vec<ClassMember>);
type ParsedTemplateParts = (Vec<String>, Vec<String>, Vec<Expr>);

struct Parser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    filename: &'a str,
    function_depth: usize,
    loop_depth: usize,
    break_depth: usize,
    async_depth: usize,
    generator_depth: usize,
    module_mode: bool,
    module_imports: Vec<ModuleImport>,
    module_exports: Vec<ModuleExport>,
    module_export_all: Vec<ModuleExportAll>,
    next_class_id: usize,
    private_scopes: Vec<usize>,
}

/// Parses a complete script into statements.
pub fn parse_program(source: &str, filename: &str) -> Result<Vec<Stmt>, JsError> {
    let tokens = tokenize(source, filename)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        filename,
        function_depth: 0,
        loop_depth: 0,
        break_depth: 0,
        async_depth: 0,
        generator_depth: 0,
        module_mode: false,
        module_imports: Vec::new(),
        module_exports: Vec::new(),
        module_export_all: Vec::new(),
        next_class_id: 0,
        private_scopes: Vec::new(),
    };
    let mut statements = Vec::new();
    while !parser.at_eof() {
        statements.push(parser.parse_statement(true)?);
    }
    Ok(statements)
}

/// Parses a complete ES module, desugaring import/export declarations into
/// regular statements plus static module metadata.
pub fn parse_module(source: &str, filename: &str) -> Result<Module, JsError> {
    let tokens = tokenize(source, filename)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        filename,
        function_depth: 0,
        loop_depth: 0,
        break_depth: 0,
        async_depth: 0,
        generator_depth: 0,
        module_mode: true,
        module_imports: Vec::new(),
        module_exports: Vec::new(),
        module_export_all: Vec::new(),
        next_class_id: 0,
        private_scopes: Vec::new(),
    };
    let mut body = Vec::new();
    while !parser.at_eof() {
        body.push(parser.parse_statement(true)?);
    }
    Ok(Module {
        body,
        imports: parser.module_imports,
        exports: parser.module_exports,
        export_all: parser.module_export_all,
    })
}

impl<'a> Parser<'a> {
    fn current(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len().saturating_sub(1))]
    }

    fn peek_next(&self) -> Option<&Token> {
        self.tokens.get(self.pos + 1)
    }

    fn advance(&mut self) -> Token {
        let token = self.current().clone();
        if !matches!(token.kind, TokenKind::Eof) {
            self.pos += 1;
        }
        token
    }

    fn at_eof(&self) -> bool {
        matches!(self.current().kind, TokenKind::Eof)
    }

    fn prev_end(&self) -> usize {
        if self.pos > 0 {
            self.tokens[self.pos - 1].span.end
        } else {
            self.current().span.start
        }
    }

    fn expr_at(&self, kind: ExprKind, start: Span) -> Expr {
        Expr {
            kind,
            span: Span::positioned(start.start, self.prev_end(), start.line, start.column),
        }
    }

    fn stmt_at(&self, kind: StmtKind, start: Span) -> Stmt {
        Stmt {
            kind,
            span: Span::positioned(start.start, self.prev_end(), start.line, start.column),
        }
    }

    fn check_punct(&self, punct: Punct) -> bool {
        matches!(self.current().kind, TokenKind::Punct(p) if p == punct)
    }

    fn check_keyword(&self, kw: Keyword) -> bool {
        matches!(self.current().kind, TokenKind::Keyword(k) if k == kw)
    }

    fn eat_punct(&mut self, punct: Punct) -> bool {
        if self.check_punct(punct) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn eat_keyword(&mut self, kw: Keyword) -> bool {
        if self.check_keyword(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, punct: Punct, message: &str) -> Result<(), JsError> {
        if self.eat_punct(punct) {
            Ok(())
        } else {
            Err(self.err_here(format!("{message}, found {}", self.current().describe())))
        }
    }

    fn expect_keyword(&mut self, kw: Keyword, message: &str) -> Result<(), JsError> {
        if self.eat_keyword(kw) {
            Ok(())
        } else {
            Err(self.err_here(format!("{message}, found {}", self.current().describe())))
        }
    }

    fn expect_ident(&mut self, message: &str) -> Result<String, JsError> {
        match &self.current().kind {
            TokenKind::Ident(name) => {
                let name = name.clone();
                self.advance();
                Ok(name)
            }
            _ => Err(self.err_here(format!("{message}, found {}", self.current().describe()))),
        }
    }

    fn err_here(&self, message: impl Into<String>) -> JsError {
        let token = self.current();
        JsError::syntax(message, self.filename, token.line, token.column)
    }

    fn err_at(&self, span: Span, message: impl Into<String>) -> JsError {
        JsError::syntax(message, self.filename, span.line, span.column)
    }

    fn unsupported(&self, what: &str) -> JsError {
        self.err_here(format!("unsupported syntax: {what}"))
    }

    fn consume_statement_end(&mut self) -> Result<(), JsError> {
        if self.eat_punct(Punct::Semicolon) {
            return Ok(());
        }
        if self.at_eof() || self.check_punct(Punct::RBrace) || self.check_keyword(Keyword::Else) {
            return Ok(());
        }
        let prev_line = if self.pos > 0 {
            self.tokens[self.pos - 1].line
        } else {
            0
        };
        if self.current().line > prev_line {
            return Ok(());
        }
        Err(self.err_here(format!("expected `;`, found {}", self.current().describe())))
    }

    // -----------------------------------------------------------------
    // Statements
    // -----------------------------------------------------------------

    fn parse_statement(&mut self, allow_lexical: bool) -> Result<Stmt, JsError> {
        let start = self.current().span;
        if self.eat_punct(Punct::Semicolon) {
            return Ok(self.stmt_at(StmtKind::Empty, start));
        }
        if self.check_punct(Punct::LBrace) {
            let statements = self.parse_block()?;
            return Ok(self.stmt_at(StmtKind::Block(statements), start));
        }
        let token = self.current().clone();
        match &token.kind {
            TokenKind::Keyword(Keyword::Var) => {
                let (kind, decls) = self.parse_var_decl()?;
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::VarDecl { kind, decls }, start))
            }
            TokenKind::Keyword(Keyword::Let) | TokenKind::Keyword(Keyword::Const) => {
                if !allow_lexical {
                    return Err(self.err_here(
                        "lexical declaration is not allowed in a single-statement context",
                    ));
                }
                let (kind, decls) = self.parse_var_decl()?;
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::VarDecl { kind, decls }, start))
            }
            TokenKind::Keyword(Keyword::Function) => {
                if !allow_lexical {
                    return Err(self.err_here(
                        "function declaration is not allowed in a single-statement context",
                    ));
                }
                self.parse_function_decl(start, false)
            }
            TokenKind::Keyword(Keyword::Class) => {
                if !allow_lexical {
                    return Err(self.err_here(
                        "class declaration is not allowed in a single-statement context",
                    ));
                }
                let (name, super_class, body) = self.parse_class(true)?;
                let Some(name) = name else {
                    return Err(self.err_here("class declaration requires a name"));
                };
                Ok(self.stmt_at(
                    StmtKind::ClassDecl {
                        name,
                        super_class,
                        body,
                    },
                    start,
                ))
            }
            TokenKind::Keyword(Keyword::Return) => {
                if self.function_depth == 0 {
                    return Err(self.err_here("`return` outside of a function"));
                }
                let return_line = self.advance().line;
                let has_value = !self.at_eof()
                    && !self.check_punct(Punct::Semicolon)
                    && !self.check_punct(Punct::RBrace)
                    && self.current().line == return_line;
                let value = if has_value {
                    Some(self.parse_expression()?)
                } else {
                    None
                };
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::Return(value), start))
            }
            TokenKind::Keyword(Keyword::If) => {
                self.advance();
                self.expect_punct(Punct::LParen, "expected `(` after `if`")?;
                let cond = self.parse_expression()?;
                self.expect_punct(Punct::RParen, "expected `)` after `if` condition")?;
                let then_branch = Box::new(self.parse_statement(false)?);
                let else_branch = if self.eat_keyword(Keyword::Else) {
                    Some(Box::new(self.parse_statement(false)?))
                } else {
                    None
                };
                Ok(self.stmt_at(
                    StmtKind::If {
                        cond,
                        then_branch,
                        else_branch,
                    },
                    start,
                ))
            }
            TokenKind::Keyword(Keyword::While) => {
                self.advance();
                self.expect_punct(Punct::LParen, "expected `(` after `while`")?;
                let cond = self.parse_expression()?;
                self.expect_punct(Punct::RParen, "expected `)` after `while` condition")?;
                self.loop_depth += 1;
                self.break_depth += 1;
                let body = self.parse_statement(false);
                self.loop_depth -= 1;
                self.break_depth -= 1;
                Ok(self.stmt_at(
                    StmtKind::While {
                        cond,
                        body: Box::new(body?),
                    },
                    start,
                ))
            }
            TokenKind::Keyword(Keyword::Do) => {
                self.advance();
                self.loop_depth += 1;
                self.break_depth += 1;
                let body = self.parse_statement(false);
                self.loop_depth -= 1;
                self.break_depth -= 1;
                let body = Box::new(body?);
                self.expect_keyword(Keyword::While, "expected `while` after do body")?;
                self.expect_punct(Punct::LParen, "expected `(` after `while`")?;
                let cond = self.parse_expression()?;
                self.expect_punct(Punct::RParen, "expected `)` after do-while condition")?;
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::DoWhile { body, cond }, start))
            }
            TokenKind::Keyword(Keyword::For) => self.parse_for(start),
            TokenKind::Keyword(Keyword::Break) => {
                let line = self.advance().line;
                let label = match &self.current().kind {
                    TokenKind::Ident(name) if self.current().line == line => {
                        let name = name.clone();
                        self.advance();
                        Some(name)
                    }
                    _ => None,
                };
                if label.is_none() && self.break_depth == 0 {
                    return Err(self.err_at(start, "`break` outside of a loop or switch"));
                }
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::Break(label), start))
            }
            TokenKind::Keyword(Keyword::Continue) => {
                if self.loop_depth == 0 {
                    return Err(self.err_here("`continue` outside of a loop"));
                }
                let line = self.advance().line;
                let label = match &self.current().kind {
                    TokenKind::Ident(name) if self.current().line == line => {
                        let name = name.clone();
                        self.advance();
                        Some(name)
                    }
                    _ => None,
                };
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::Continue(label), start))
            }
            TokenKind::Keyword(Keyword::Throw) => {
                let throw_line = self.advance().line;
                if self.at_eof()
                    || self.check_punct(Punct::Semicolon)
                    || self.current().line > throw_line
                {
                    return Err(
                        self.err_here("illegal newline or missing expression after `throw`")
                    );
                }
                let value = self.parse_expression()?;
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::Throw(value), start))
            }
            TokenKind::Keyword(Keyword::Try) => self.parse_try(start),
            TokenKind::Keyword(Keyword::Switch) => self.parse_switch(start),
            TokenKind::Keyword(Keyword::Import) => {
                let next_kind = self.peek_next().map(|token| &token.kind);
                if matches!(
                    next_kind,
                    Some(TokenKind::Punct(Punct::LParen)) | Some(TokenKind::Punct(Punct::Dot))
                ) {
                    let expr = self.parse_expression()?;
                    self.consume_statement_end()?;
                    Ok(self.stmt_at(StmtKind::Expr(expr), start))
                } else if self.module_mode {
                    self.parse_import_decl(start)
                } else {
                    Err(self.unsupported("modules"))
                }
            }
            TokenKind::Keyword(Keyword::Export) => {
                if self.module_mode {
                    self.parse_export_decl(start)
                } else {
                    Err(self.unsupported("modules"))
                }
            }
            TokenKind::Keyword(Keyword::Debugger) => Err(self.unsupported("debugger statements")),
            TokenKind::Keyword(Keyword::With) => Err(self.unsupported("with statements")),
            TokenKind::Keyword(Keyword::Enum) => Err(self.unsupported("enum declarations")),
            TokenKind::Ident(name) if name == "async" => {
                if matches!(
                    self.peek_next().map(|t| &t.kind),
                    Some(TokenKind::Keyword(Keyword::Function))
                ) {
                    if !allow_lexical {
                        return Err(self.err_here(
                            "function declaration is not allowed in a single-statement context",
                        ));
                    }
                    self.advance(); // async
                    return self.parse_function_decl(start, true);
                }
                if matches!(
                    self.peek_next().map(|t| &t.kind),
                    Some(TokenKind::Punct(Punct::Colon))
                ) {
                    let label = self.expect_ident("expected label")?;
                    self.advance();
                    let body = Box::new(self.parse_statement(false)?);
                    return Ok(self.stmt_at(StmtKind::Labeled { label, body }, start));
                }
                let expr = self.parse_expression()?;
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::Expr(expr), start))
            }
            TokenKind::Ident(_) => {
                if matches!(
                    self.peek_next().map(|t| &t.kind),
                    Some(TokenKind::Punct(Punct::Colon))
                ) {
                    let label = self.expect_ident("expected label")?;
                    self.advance(); // ':'
                    let body = Box::new(self.parse_statement(false)?);
                    return Ok(self.stmt_at(StmtKind::Labeled { label, body }, start));
                }
                let expr = self.parse_expression()?;
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::Expr(expr), start))
            }
            _ => {
                let expr = self.parse_expression()?;
                self.consume_statement_end()?;
                Ok(self.stmt_at(StmtKind::Expr(expr), start))
            }
        }
    }

    fn eat_contextual(&mut self, text: &str) -> bool {
        if matches!(&self.current().kind, TokenKind::Ident(name) if name == text) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_contextual(&mut self, text: &str) -> Result<(), JsError> {
        if self.eat_contextual(text) {
            Ok(())
        } else {
            Err(self.err_here(format!("expected `{text}`")))
        }
    }

    fn parse_module_source_string(&mut self) -> Result<String, JsError> {
        match self.current().kind.clone() {
            TokenKind::String(source) => {
                self.advance();
                Ok(source)
            }
            _ => Err(self.err_here("expected module specifier string")),
        }
    }

    fn parse_import_export_name(&mut self) -> Result<String, JsError> {
        match self.current().kind.clone() {
            TokenKind::Ident(name) => {
                self.advance();
                Ok(name)
            }
            TokenKind::Keyword(Keyword::Default) => {
                self.advance();
                Ok("default".to_string())
            }
            _ => Err(self.err_here("expected import/export name")),
        }
    }

    fn parse_import_clause_tail(
        &mut self,
        bindings: &mut Vec<ImportBinding>,
    ) -> Result<(), JsError> {
        if self.eat_punct(Punct::Star) {
            self.expect_contextual("as")?;
            let local = self.expect_ident("expected namespace binding name")?;
            bindings.push(ImportBinding {
                local,
                imported: ImportedBinding::Namespace,
            });
        } else if self.eat_punct(Punct::LBrace) {
            while !self.check_punct(Punct::RBrace) {
                if self.at_eof() {
                    return Err(self.err_here("expected `}` after import list"));
                }
                let imported = self.parse_import_export_name()?;
                let local = if self.eat_contextual("as") {
                    self.expect_ident("expected local import name")?
                } else {
                    imported.clone()
                };
                bindings.push(ImportBinding {
                    local,
                    imported: ImportedBinding::Named(imported),
                });
                if self.eat_punct(Punct::Comma) {
                    continue;
                }
                break;
            }
            self.expect_punct(Punct::RBrace, "expected `}` after import list")?;
        } else {
            return Err(self.err_here("expected `*` or `{` in import clause"));
        }
        Ok(())
    }

    fn parse_import_decl(&mut self, start: Span) -> Result<Stmt, JsError> {
        self.expect_keyword(Keyword::Import, "expected `import`")?;
        if let TokenKind::String(source) = self.current().kind.clone() {
            self.advance();
            let _ = self.eat_punct(Punct::Semicolon);
            self.module_imports.push(ModuleImport {
                source,
                bindings: Vec::new(),
            });
            return Ok(self.stmt_at(StmtKind::Empty, start));
        }
        let mut bindings = Vec::new();
        if let TokenKind::Ident(name) = self.current().kind.clone() {
            self.advance();
            bindings.push(ImportBinding {
                local: name,
                imported: ImportedBinding::Default,
            });
            if self.eat_punct(Punct::Comma) {
                self.parse_import_clause_tail(&mut bindings)?;
            }
        } else if self.check_punct(Punct::Star) || self.check_punct(Punct::LBrace) {
            self.parse_import_clause_tail(&mut bindings)?;
        } else {
            return Err(self.err_here("expected import clause"));
        }
        self.expect_contextual("from")?;
        let source = self.parse_module_source_string()?;
        let _ = self.eat_punct(Punct::Semicolon);
        self.module_imports.push(ModuleImport { source, bindings });
        Ok(self.stmt_at(StmtKind::Empty, start))
    }

    fn parse_export_decl(&mut self, start: Span) -> Result<Stmt, JsError> {
        self.expect_keyword(Keyword::Export, "expected `export`")?;
        if self.check_keyword(Keyword::Default) {
            self.advance();
            let local = "\0default".to_string();
            let value = self.parse_assignment()?;
            if matches!(
                value.kind,
                ExprKind::Function { .. } | ExprKind::Class { .. }
            ) {
                let _ = self.eat_punct(Punct::Semicolon);
            } else {
                self.consume_statement_end()?;
            }
            self.module_exports.push(ModuleExport {
                exported: "default".to_string(),
                local: local.clone(),
            });
            return Ok(self.stmt_at(
                StmtKind::VarDecl {
                    kind: VarKind::Const,
                    decls: vec![VarDeclarator {
                        pattern: Pattern::Target(PatternTarget::Name(local)),
                        init: Some(value),
                    }],
                },
                start,
            ));
        }
        if self.eat_punct(Punct::Star) {
            if self.eat_contextual("as") {
                let exported = self.expect_ident("expected export namespace name")?;
                self.expect_contextual("from")?;
                let source = self.parse_module_source_string()?;
                let _ = self.eat_punct(Punct::Semicolon);
                let local = format!("\0reexport{}", self.module_imports.len());
                self.module_imports.push(ModuleImport {
                    source,
                    bindings: vec![ImportBinding {
                        local: local.clone(),
                        imported: ImportedBinding::Namespace,
                    }],
                });
                self.module_exports.push(ModuleExport { exported, local });
            } else {
                self.expect_contextual("from")?;
                let source = self.parse_module_source_string()?;
                let _ = self.eat_punct(Punct::Semicolon);
                self.module_export_all.push(ModuleExportAll { source });
            }
            return Ok(self.stmt_at(StmtKind::Empty, start));
        }
        if self.eat_punct(Punct::LBrace) {
            let mut specifiers = Vec::new();
            while !self.check_punct(Punct::RBrace) {
                if self.at_eof() {
                    return Err(self.err_here("expected `}` after export list"));
                }
                let local = self.parse_import_export_name()?;
                let exported = if self.eat_contextual("as") {
                    self.parse_import_export_name()?
                } else {
                    local.clone()
                };
                specifiers.push((local, exported));
                if self.eat_punct(Punct::Comma) {
                    continue;
                }
                break;
            }
            self.expect_punct(Punct::RBrace, "expected `}` after export list")?;
            if self.eat_contextual("from") {
                let source = self.parse_module_source_string()?;
                let mut bindings = Vec::new();
                for (local, exported) in specifiers {
                    let synthetic =
                        format!("\0reexport{}", self.module_imports.len() + bindings.len());
                    bindings.push(ImportBinding {
                        local: synthetic.clone(),
                        imported: ImportedBinding::Named(local),
                    });
                    self.module_exports.push(ModuleExport {
                        exported,
                        local: synthetic,
                    });
                }
                self.module_imports.push(ModuleImport { source, bindings });
            } else {
                for (local, exported) in specifiers {
                    self.module_exports.push(ModuleExport { exported, local });
                }
            }
            let _ = self.eat_punct(Punct::Semicolon);
            return Ok(self.stmt_at(StmtKind::Empty, start));
        }
        let declaration = self.parse_statement(true)?;
        let mut names = Vec::new();
        match &declaration.kind {
            StmtKind::VarDecl { decls, .. } => {
                for declarator in decls {
                    collect_pattern_names(&declarator.pattern, &mut names);
                }
            }
            StmtKind::FunctionDecl { name, .. } | StmtKind::ClassDecl { name, .. } => {
                names.push(name.clone());
            }
            _ => {
                return Err(self.err_at(declaration.span, "expected declaration after `export`"));
            }
        }
        for name in names {
            self.module_exports.push(ModuleExport {
                exported: name.clone(),
                local: name,
            });
        }
        Ok(declaration)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, JsError> {
        self.expect_punct(Punct::LBrace, "expected `{`")?;
        let mut statements = Vec::new();
        while !self.check_punct(Punct::RBrace) {
            if self.at_eof() {
                return Err(self.err_here("expected `}`"));
            }
            statements.push(self.parse_statement(true)?);
        }
        self.advance();
        Ok(statements)
    }

    fn parse_function_block(
        &mut self,
        is_async: bool,
        is_generator: bool,
    ) -> Result<Vec<Stmt>, JsError> {
        let saved_loop_depth = self.loop_depth;
        let saved_break_depth = self.break_depth;
        let saved_async = self.async_depth;
        let saved_generator = self.generator_depth;
        self.loop_depth = 0;
        self.break_depth = 0;
        self.async_depth = usize::from(is_async);
        self.generator_depth = usize::from(is_generator);
        self.function_depth += 1;
        let result = self.parse_block();
        self.function_depth -= 1;
        self.loop_depth = saved_loop_depth;
        self.break_depth = saved_break_depth;
        self.async_depth = saved_async;
        self.generator_depth = saved_generator;
        result
    }

    fn parse_function_decl(&mut self, start: Span, is_async: bool) -> Result<Stmt, JsError> {
        self.expect_keyword(Keyword::Function, "expected `function`")?;
        let is_generator = self.eat_punct(Punct::Star);
        let name = self.expect_ident("expected function name")?;
        let params = self.parse_params()?;
        let body = self.parse_function_block(is_async, is_generator)?;
        Ok(self.stmt_at(
            StmtKind::FunctionDecl {
                name,
                params,
                body,
                is_async,
                is_generator,
            },
            start,
        ))
    }

    fn parse_function_expr(&mut self, start: Span, is_async: bool) -> Result<Expr, JsError> {
        self.expect_keyword(Keyword::Function, "expected `function`")?;
        let is_generator = self.eat_punct(Punct::Star);
        let name = match &self.current().kind {
            TokenKind::Ident(name) => {
                let name = name.clone();
                self.advance();
                Some(name)
            }
            _ => None,
        };
        let params = self.parse_params()?;
        let body = self.parse_function_block(is_async, is_generator)?;
        Ok(self.expr_at(
            ExprKind::Function {
                name,
                params,
                body,
                is_async,
                is_generator,
            },
            start,
        ))
    }

    fn parse_try(&mut self, start: Span) -> Result<Stmt, JsError> {
        self.advance();
        if !self.check_punct(Punct::LBrace) {
            return Err(self.err_here("expected `{` after `try`"));
        }
        let body_block = self.parse_block()?;
        let body = Box::new(self.stmt_at(StmtKind::Block(body_block), start));
        let catch = if self.eat_keyword(Keyword::Catch) {
            let param = if self.eat_punct(Punct::LParen) {
                let pattern = self.parse_binding_pattern()?;
                self.expect_punct(Punct::RParen, "expected `)` after catch parameter")?;
                Some(pattern)
            } else {
                None
            };
            if !self.check_punct(Punct::LBrace) {
                return Err(self.err_here("expected `{` after catch clause"));
            }
            let catch_start = self.current().span;
            let catch_block = self.parse_block()?;
            let catch_body = Box::new(self.stmt_at(StmtKind::Block(catch_block), catch_start));
            Some(CatchClause {
                param,
                body: catch_body,
            })
        } else {
            None
        };
        let finally = if self.eat_keyword(Keyword::Finally) {
            if !self.check_punct(Punct::LBrace) {
                return Err(self.err_here("expected `{` after `finally`"));
            }
            let finally_start = self.current().span;
            let finally_block = self.parse_block()?;
            Some(Box::new(
                self.stmt_at(StmtKind::Block(finally_block), finally_start),
            ))
        } else {
            None
        };
        if catch.is_none() && finally.is_none() {
            return Err(self.err_here("expected `catch` or `finally` after `try` block"));
        }
        Ok(self.stmt_at(
            StmtKind::Try {
                body,
                catch,
                finally,
            },
            start,
        ))
    }

    fn parse_switch(&mut self, start: Span) -> Result<Stmt, JsError> {
        self.advance();
        self.expect_punct(Punct::LParen, "expected `(` after `switch`")?;
        let discriminant = self.parse_expression()?;
        self.expect_punct(Punct::RParen, "expected `)` after switch discriminant")?;
        self.expect_punct(Punct::LBrace, "expected `{` after switch header")?;
        let saved_break_depth = self.break_depth;
        self.break_depth += 1;
        let mut cases = Vec::new();
        let mut seen_default = false;
        while !self.check_punct(Punct::RBrace) {
            if self.at_eof() {
                self.break_depth = saved_break_depth;
                return Err(self.err_here("expected `}` after switch body"));
            }
            let test = if self.eat_keyword(Keyword::Case) {
                let expr = self.parse_expression()?;
                self.expect_punct(Punct::Colon, "expected `:` after case expression")?;
                Some(expr)
            } else if self.eat_keyword(Keyword::Default) {
                if seen_default {
                    self.break_depth = saved_break_depth;
                    return Err(self.err_here("multiple default clauses in switch"));
                }
                seen_default = true;
                self.expect_punct(Punct::Colon, "expected `:` after `default`")?;
                None
            } else {
                self.break_depth = saved_break_depth;
                return Err(self.err_here(format!(
                    "expected `case` or `default`, found {}",
                    self.current().describe()
                )));
            };
            let mut body = Vec::new();
            while !self.check_punct(Punct::RBrace)
                && !self.check_keyword(Keyword::Case)
                && !self.check_keyword(Keyword::Default)
            {
                if self.at_eof() {
                    self.break_depth = saved_break_depth;
                    return Err(self.err_here("expected `}` after switch body"));
                }
                body.push(self.parse_statement(true)?);
            }
            cases.push(SwitchCase { test, body });
        }
        self.advance();
        self.break_depth = saved_break_depth;
        Ok(self.stmt_at(
            StmtKind::Switch {
                discriminant,
                cases,
            },
            start,
        ))
    }

    fn parse_var_decl(&mut self) -> Result<(VarKind, Vec<VarDeclarator>), JsError> {
        let kind = match self.advance().kind {
            TokenKind::Keyword(Keyword::Var) => VarKind::Var,
            TokenKind::Keyword(Keyword::Let) => VarKind::Let,
            TokenKind::Keyword(Keyword::Const) => VarKind::Const,
            _ => return Err(self.err_here("expected variable declaration")),
        };
        let decls = self.parse_var_declarators(kind)?;
        Ok((kind, decls))
    }

    fn parse_var_declarators(&mut self, kind: VarKind) -> Result<Vec<VarDeclarator>, JsError> {
        let mut decls = Vec::new();
        loop {
            let pattern = self.parse_binding_pattern()?;
            let init = if self.eat_punct(Punct::Assign) {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            if init.is_none() {
                if kind == VarKind::Const {
                    return Err(self.err_here("missing initializer in const declaration"));
                }
                if pattern.simple_name().is_none() {
                    return Err(self.err_here("missing initializer in destructuring declaration"));
                }
            }
            decls.push(VarDeclarator { pattern, init });
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        Ok(decls)
    }

    fn parse_for(&mut self, start: Span) -> Result<Stmt, JsError> {
        self.advance();
        let mut is_await = false;
        if self.eat_keyword(Keyword::Await) {
            if self.async_depth == 0 {
                return Err(self.err_here("`for await` is only valid in async functions"));
            }
            is_await = true;
        }
        self.expect_punct(Punct::LParen, "expected `(` after `for`")?;

        // for (var/let/const <pattern> of/in <expr>)
        if self.check_keyword(Keyword::Var)
            || self.check_keyword(Keyword::Let)
            || self.check_keyword(Keyword::Const)
        {
            let saved = self.pos;
            let kind = match self.advance().kind {
                TokenKind::Keyword(Keyword::Var) => VarKind::Var,
                TokenKind::Keyword(Keyword::Let) => VarKind::Let,
                TokenKind::Keyword(Keyword::Const) => VarKind::Const,
                _ => VarKind::Var,
            };
            if let Ok(pattern) = self.parse_binding_pattern() {
                if self.eat_keyword(Keyword::Of) {
                    let right = self.parse_assignment()?;
                    self.expect_punct(Punct::RParen, "expected `)` after for-of header")?;
                    self.loop_depth += 1;
                    self.break_depth += 1;
                    let body = self.parse_statement(false);
                    self.loop_depth -= 1;
                    self.break_depth -= 1;
                    return Ok(self.stmt_at(
                        StmtKind::ForOf {
                            kind: Some(kind),
                            left: pattern,
                            right,
                            body: Box::new(body?),
                            is_await,
                        },
                        start,
                    ));
                }
                if self.eat_keyword(Keyword::In) {
                    let right = self.parse_expression()?;
                    self.expect_punct(Punct::RParen, "expected `)` after for-in header")?;
                    self.loop_depth += 1;
                    self.break_depth += 1;
                    let body = self.parse_statement(false);
                    self.loop_depth -= 1;
                    self.break_depth -= 1;
                    return Ok(self.stmt_at(
                        StmtKind::ForIn {
                            kind: Some(kind),
                            left: pattern,
                            right,
                            body: Box::new(body?),
                        },
                        start,
                    ));
                }
            }
            self.pos = saved;
        } else if !self.check_punct(Punct::Semicolon) {
            // for (<target> of/in <expr>)
            let saved = self.pos;
            if let Ok(target_expr) = self.parse_postfix() {
                if self.eat_keyword(Keyword::Of) {
                    let left = self.expr_to_pattern(&target_expr)?;
                    let right = self.parse_assignment()?;
                    self.expect_punct(Punct::RParen, "expected `)` after for-of header")?;
                    self.loop_depth += 1;
                    self.break_depth += 1;
                    let body = self.parse_statement(false);
                    self.loop_depth -= 1;
                    self.break_depth -= 1;
                    return Ok(self.stmt_at(
                        StmtKind::ForOf {
                            kind: None,
                            left,
                            right,
                            body: Box::new(body?),
                            is_await,
                        },
                        start,
                    ));
                }
                if self.eat_keyword(Keyword::In) {
                    let left = self.expr_to_pattern(&target_expr)?;
                    let right = self.parse_expression()?;
                    self.expect_punct(Punct::RParen, "expected `)` after for-in header")?;
                    self.loop_depth += 1;
                    self.break_depth += 1;
                    let body = self.parse_statement(false);
                    self.loop_depth -= 1;
                    self.break_depth -= 1;
                    return Ok(self.stmt_at(
                        StmtKind::ForIn {
                            kind: None,
                            left,
                            right,
                            body: Box::new(body?),
                        },
                        start,
                    ));
                }
            }
            self.pos = saved;
        }

        let init = if self.eat_punct(Punct::Semicolon) {
            None
        } else if self.check_keyword(Keyword::Var)
            || self.check_keyword(Keyword::Let)
            || self.check_keyword(Keyword::Const)
        {
            let (kind, decls) = self.parse_var_decl()?;
            if self.check_keyword(Keyword::In) || self.check_keyword(Keyword::Of) {
                return Err(self.unsupported("for...in / for...of loops"));
            }
            self.expect_punct(Punct::Semicolon, "expected `;` in for loop")?;
            Some(ForInit::VarDecl { kind, decls })
        } else {
            let expr = self.parse_expression()?;
            if self.check_keyword(Keyword::In) || self.check_keyword(Keyword::Of) {
                return Err(self.unsupported("for...in / for...of loops"));
            }
            self.expect_punct(Punct::Semicolon, "expected `;` in for loop")?;
            Some(ForInit::Expr(expr))
        };
        let cond = if self.check_punct(Punct::Semicolon) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect_punct(Punct::Semicolon, "expected `;` in for loop")?;
        let update = if self.check_punct(Punct::RParen) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect_punct(Punct::RParen, "expected `)` after for header")?;
        self.loop_depth += 1;
        self.break_depth += 1;
        let body = self.parse_statement(false);
        self.loop_depth -= 1;
        self.break_depth -= 1;
        Ok(self.stmt_at(
            StmtKind::For {
                init,
                cond,
                update,
                body: Box::new(body?),
            },
            start,
        ))
    }

    // -----------------------------------------------------------------
    // Patterns and parameters
    // -----------------------------------------------------------------

    fn parse_binding_pattern(&mut self) -> Result<Pattern, JsError> {
        let token = self.current().clone();
        match token.kind {
            TokenKind::Ident(name) => {
                self.advance();
                Ok(Pattern::Target(PatternTarget::Name(name)))
            }
            TokenKind::Punct(Punct::LBrace) => self.parse_object_pattern(),
            TokenKind::Punct(Punct::LBracket) => self.parse_array_pattern(),
            _ => Err(self.err_here(format!(
                "expected binding pattern, found {}",
                token.describe()
            ))),
        }
    }

    fn parse_object_pattern(&mut self) -> Result<Pattern, JsError> {
        self.advance();
        let mut properties = Vec::new();
        let mut rest = None;
        while !self.check_punct(Punct::RBrace) {
            if self.at_eof() {
                return Err(self.err_here("expected `}`"));
            }
            if self.eat_punct(Punct::Ellipsis) {
                let pattern = self.parse_binding_pattern()?;
                if !self.check_punct(Punct::RBrace) {
                    return Err(self.err_here("rest element must be last in object pattern"));
                }
                rest = Some(Box::new(pattern));
                break;
            }
            let key = self.parse_pattern_key()?;
            let pattern = if self.eat_punct(Punct::Colon) {
                self.parse_binding_pattern()?
            } else if let PatternKey::Named(name) = &key {
                Pattern::Target(PatternTarget::Name(name.clone()))
            } else {
                return Err(self.err_here("expected `:` after computed property name"));
            };
            let default = if self.eat_punct(Punct::Assign) {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            properties.push(ObjectPatternProperty {
                key,
                pattern,
                default,
            });
            if self.eat_punct(Punct::Comma) {
                continue;
            }
            break;
        }
        self.expect_punct(Punct::RBrace, "expected `}` after object pattern")?;
        if rest.is_some()
            && properties
                .iter()
                .any(|property| matches!(property.key, PatternKey::Computed(_)))
        {
            return Err(self.unsupported("object rest with computed keys"));
        }
        Ok(Pattern::Object { properties, rest })
    }

    fn parse_pattern_key(&mut self) -> Result<PatternKey, JsError> {
        if self.eat_punct(Punct::LBracket) {
            let expr = self.parse_assignment()?;
            self.expect_punct(Punct::RBracket, "expected `]`")?;
            Ok(PatternKey::Computed(expr))
        } else {
            Ok(PatternKey::Named(self.parse_property_name()?))
        }
    }

    fn parse_array_pattern(&mut self) -> Result<Pattern, JsError> {
        self.advance();
        let mut elements = Vec::new();
        while !self.check_punct(Punct::RBracket) {
            if self.at_eof() {
                return Err(self.err_here("expected `]`"));
            }
            if self.eat_punct(Punct::Comma) {
                elements.push(ArrayPatternElement {
                    pattern: None,
                    default: None,
                    rest: false,
                });
                continue;
            }
            if self.eat_punct(Punct::Ellipsis) {
                let pattern = self.parse_binding_pattern()?;
                elements.push(ArrayPatternElement {
                    pattern: Some(pattern),
                    default: None,
                    rest: true,
                });
                let _ = self.eat_punct(Punct::Comma);
                break;
            }
            let pattern = self.parse_binding_pattern()?;
            let default = if self.eat_punct(Punct::Assign) {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            elements.push(ArrayPatternElement {
                pattern: Some(pattern),
                default,
                rest: false,
            });
            if self.eat_punct(Punct::Comma) {
                continue;
            }
            break;
        }
        self.expect_punct(Punct::RBracket, "expected `]` after array pattern")?;
        Ok(Pattern::Array(elements))
    }

    fn parse_params(&mut self) -> Result<Vec<Param>, JsError> {
        self.expect_punct(Punct::LParen, "expected `(`")?;
        self.parse_params_after_open()
    }

    fn parse_params_after_open(&mut self) -> Result<Vec<Param>, JsError> {
        let mut params = Vec::new();
        if self.eat_punct(Punct::RParen) {
            return Ok(params);
        }
        loop {
            if self.eat_punct(Punct::Ellipsis) {
                let pattern = self.parse_binding_pattern()?;
                params.push(Param {
                    pattern,
                    default: None,
                    rest: true,
                });
                self.expect_punct(Punct::RParen, "expected `)` after rest parameter")?;
                break;
            }
            let pattern = self.parse_binding_pattern()?;
            let default = if self.eat_punct(Punct::Assign) {
                Some(self.parse_assignment()?)
            } else {
                None
            };
            params.push(Param {
                pattern,
                default,
                rest: false,
            });
            if self.eat_punct(Punct::Comma) {
                if self.check_punct(Punct::RParen) {
                    self.advance();
                    break;
                }
                continue;
            }
            self.expect_punct(Punct::RParen, "expected `)` after parameters")?;
            break;
        }
        Ok(params)
    }

    // -----------------------------------------------------------------
    // Expressions
    // -----------------------------------------------------------------

    fn parse_expression(&mut self) -> Result<Expr, JsError> {
        let start = self.current().span;
        let first = self.parse_assignment()?;
        if !self.check_punct(Punct::Comma) {
            return Ok(first);
        }
        let mut items = vec![first];
        while self.eat_punct(Punct::Comma) {
            items.push(self.parse_assignment()?);
        }
        Ok(self.expr_at(ExprKind::Sequence(items), start))
    }

    fn parse_assignment(&mut self) -> Result<Expr, JsError> {
        let start = self.current().span;
        if self.check_keyword(Keyword::Yield) {
            if self.generator_depth == 0 {
                return Err(self.err_here("`yield` is only valid in generator functions"));
            }
            let yield_line = self.advance().line;
            if self.eat_punct(Punct::Star) {
                let argument = self.parse_assignment()?;
                return Ok(self.expr_at(ExprKind::YieldStar(Box::new(argument)), start));
            }
            let has_argument = !self.at_eof()
                && !matches!(
                    self.current().kind,
                    TokenKind::Punct(
                        Punct::Semicolon
                            | Punct::RParen
                            | Punct::RBracket
                            | Punct::RBrace
                            | Punct::Comma
                            | Punct::Colon
                    )
                )
                && self.current().line == yield_line;
            let argument = if has_argument {
                Some(Box::new(self.parse_assignment()?))
            } else {
                None
            };
            return Ok(self.expr_at(ExprKind::Yield(argument), start));
        }
        if let Some(arrow) = self.try_parse_arrow(start)? {
            return Ok(arrow);
        }
        let expr = self.parse_conditional()?;
        let op = match &self.current().kind {
            TokenKind::Punct(Punct::Assign) => Some(AssignOp::Assign),
            TokenKind::Punct(Punct::PlusAssign) => Some(AssignOp::AddAssign),
            TokenKind::Punct(Punct::MinusAssign) => Some(AssignOp::SubAssign),
            TokenKind::Punct(Punct::StarAssign) => Some(AssignOp::MulAssign),
            TokenKind::Punct(Punct::SlashAssign) => Some(AssignOp::DivAssign),
            TokenKind::Punct(Punct::PercentAssign) => Some(AssignOp::ModAssign),
            TokenKind::Punct(Punct::StarStarAssign) => Some(AssignOp::PowAssign),
            TokenKind::Punct(Punct::AmpAssign) => Some(AssignOp::BitAndAssign),
            TokenKind::Punct(Punct::PipeAssign) => Some(AssignOp::BitOrAssign),
            TokenKind::Punct(Punct::CaretAssign) => Some(AssignOp::BitXorAssign),
            TokenKind::Punct(Punct::ShlAssign) => Some(AssignOp::ShlAssign),
            TokenKind::Punct(Punct::ShrAssign) => Some(AssignOp::ShrAssign),
            TokenKind::Punct(Punct::UshrAssign) => Some(AssignOp::UshrAssign),
            _ => None,
        };
        let Some(op) = op else {
            return Ok(expr);
        };
        self.advance();
        let target = if op == AssignOp::Assign
            && matches!(expr.kind, ExprKind::Array(_) | ExprKind::Object(_))
        {
            AssignTarget::Pattern(Box::new(self.expr_to_pattern(&expr)?))
        } else {
            self.require_lvalue(&expr)?;
            AssignTarget::Expr(Box::new(expr))
        };
        let value = self.parse_assignment()?;
        Ok(self.expr_at(
            ExprKind::Assign {
                op,
                target,
                value: Box::new(value),
            },
            start,
        ))
    }

    fn try_parse_arrow(&mut self, start: Span) -> Result<Option<Expr>, JsError> {
        // async x => ... / async (x) => ...
        if matches!(&self.current().kind, TokenKind::Ident(name) if name == "async") {
            let next_kind = self.peek_next().map(|token| &token.kind);
            let async_single = matches!(next_kind, Some(TokenKind::Ident(_)))
                && matches!(
                    self.tokens.get(self.pos + 2).map(|token| &token.kind),
                    Some(TokenKind::Punct(Punct::Arrow))
                );
            let async_paren = matches!(next_kind, Some(TokenKind::Punct(Punct::LParen)))
                && self.is_arrow_params_ahead_at(self.pos + 1);
            if async_single {
                self.advance(); // async
                let name = self.expect_ident("expected parameter name")?;
                self.advance(); // =>
                let body = self.parse_arrow_body(true)?;
                return Ok(Some(self.expr_at(
                    ExprKind::Arrow {
                        params: vec![Param {
                            pattern: Pattern::Target(PatternTarget::Name(name)),
                            default: None,
                            rest: false,
                        }],
                        body,
                        is_async: true,
                    },
                    start,
                )));
            }
            if async_paren {
                self.advance(); // async
                self.advance(); // (
                let params = self.parse_params_after_open()?;
                self.expect_punct(Punct::Arrow, "expected `=>`")?;
                let body = self.parse_arrow_body(true)?;
                return Ok(Some(self.expr_at(
                    ExprKind::Arrow {
                        params,
                        body,
                        is_async: true,
                    },
                    start,
                )));
            }
        }
        if let TokenKind::Ident(name) = &self.current().kind {
            let is_arrow = matches!(
                self.peek_next().map(|t| &t.kind),
                Some(TokenKind::Punct(Punct::Arrow))
            );
            if is_arrow {
                let name = name.clone();
                self.advance();
                self.advance();
                let body = self.parse_arrow_body(false)?;
                return Ok(Some(self.expr_at(
                    ExprKind::Arrow {
                        params: vec![Param {
                            pattern: Pattern::Target(PatternTarget::Name(name)),
                            default: None,
                            rest: false,
                        }],
                        body,
                        is_async: false,
                    },
                    start,
                )));
            }
        }
        if self.check_punct(Punct::LParen) && self.is_arrow_params_ahead_at(self.pos) {
            self.advance();
            let params = self.parse_params_after_open()?;
            self.expect_punct(Punct::Arrow, "expected `=>`")?;
            let body = self.parse_arrow_body(false)?;
            return Ok(Some(self.expr_at(
                ExprKind::Arrow {
                    params,
                    body,
                    is_async: false,
                },
                start,
            )));
        }
        Ok(None)
    }

    fn is_arrow_params_ahead_at(&self, start: usize) -> bool {
        let mut depth = 0usize;
        let mut index = start;
        while let Some(token) = self.tokens.get(index) {
            match token.kind {
                TokenKind::Punct(Punct::LParen) => depth += 1,
                TokenKind::Punct(Punct::RParen) => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return matches!(
                            self.tokens.get(index + 1).map(|t| &t.kind),
                            Some(TokenKind::Punct(Punct::Arrow))
                        );
                    }
                }
                TokenKind::Eof => return false,
                _ => {}
            }
            index += 1;
        }
        false
    }

    fn parse_arrow_body(&mut self, is_async: bool) -> Result<ArrowBody, JsError> {
        if self.check_punct(Punct::LBrace) {
            Ok(ArrowBody::Block(
                self.parse_function_block(is_async, false)?,
            ))
        } else {
            let saved_async = self.async_depth;
            let saved_generator = self.generator_depth;
            self.async_depth = usize::from(is_async);
            self.generator_depth = 0;
            let result = self.parse_assignment();
            self.async_depth = saved_async;
            self.generator_depth = saved_generator;
            Ok(ArrowBody::Expr(Box::new(result?)))
        }
    }

    fn parse_conditional(&mut self) -> Result<Expr, JsError> {
        let start = self.current().span;
        let cond = self.parse_binary(1)?;
        if !self.eat_punct(Punct::Question) {
            return Ok(cond);
        }
        let then_expr = self.parse_assignment()?;
        self.expect_punct(Punct::Colon, "expected `:` in conditional expression")?;
        let else_expr = self.parse_assignment()?;
        Ok(self.expr_at(
            ExprKind::Conditional {
                cond: Box::new(cond),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
            },
            start,
        ))
    }

    fn binary_op(&self) -> Option<(BinaryOrLogical, u8, bool)> {
        match &self.current().kind {
            TokenKind::Punct(Punct::OrOr) => {
                Some((BinaryOrLogical::Logical(LogicalOp::Or), 1, false))
            }
            TokenKind::Punct(Punct::QuestionQuestion) => {
                Some((BinaryOrLogical::Logical(LogicalOp::Nullish), 1, false))
            }
            TokenKind::Punct(Punct::AndAnd) => {
                Some((BinaryOrLogical::Logical(LogicalOp::And), 2, false))
            }
            TokenKind::Punct(Punct::Pipe) => {
                Some((BinaryOrLogical::Binary(BinaryOp::BitOr), 3, false))
            }
            TokenKind::Punct(Punct::Caret) => {
                Some((BinaryOrLogical::Binary(BinaryOp::BitXor), 4, false))
            }
            TokenKind::Punct(Punct::Amp) => {
                Some((BinaryOrLogical::Binary(BinaryOp::BitAnd), 5, false))
            }
            TokenKind::Punct(Punct::EqEq) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Eq), 6, false))
            }
            TokenKind::Punct(Punct::NotEq) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Neq), 6, false))
            }
            TokenKind::Punct(Punct::EqEqEq) => {
                Some((BinaryOrLogical::Binary(BinaryOp::StrictEq), 6, false))
            }
            TokenKind::Punct(Punct::NotEqEq) => {
                Some((BinaryOrLogical::Binary(BinaryOp::StrictNeq), 6, false))
            }
            TokenKind::Punct(Punct::Lt) => Some((BinaryOrLogical::Binary(BinaryOp::Lt), 7, false)),
            TokenKind::Punct(Punct::Le) => Some((BinaryOrLogical::Binary(BinaryOp::Le), 7, false)),
            TokenKind::Punct(Punct::Gt) => Some((BinaryOrLogical::Binary(BinaryOp::Gt), 7, false)),
            TokenKind::Punct(Punct::Ge) => Some((BinaryOrLogical::Binary(BinaryOp::Ge), 7, false)),
            TokenKind::Keyword(Keyword::In) => {
                Some((BinaryOrLogical::Binary(BinaryOp::In), 7, false))
            }
            TokenKind::Keyword(Keyword::InstanceOf) => {
                Some((BinaryOrLogical::Binary(BinaryOp::InstanceOf), 7, false))
            }
            TokenKind::Punct(Punct::Shl) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Shl), 8, false))
            }
            TokenKind::Punct(Punct::Shr) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Shr), 8, false))
            }
            TokenKind::Punct(Punct::Ushr) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Ushr), 8, false))
            }
            TokenKind::Punct(Punct::Plus) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Add), 9, false))
            }
            TokenKind::Punct(Punct::Minus) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Sub), 9, false))
            }
            TokenKind::Punct(Punct::Star) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Mul), 10, false))
            }
            TokenKind::Punct(Punct::Slash) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Div), 10, false))
            }
            TokenKind::Punct(Punct::Percent) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Mod), 10, false))
            }
            TokenKind::Punct(Punct::StarStar) => {
                Some((BinaryOrLogical::Binary(BinaryOp::Pow), 11, true))
            }
            _ => None,
        }
    }

    fn parse_binary(&mut self, min_precedence: u8) -> Result<Expr, JsError> {
        let start = self.current().span;
        let mut left = self.parse_unary()?;
        while let Some((op, precedence, right_associative)) = self.binary_op() {
            if precedence < min_precedence {
                break;
            }
            self.advance();
            let next_min = if right_associative {
                precedence
            } else {
                precedence + 1
            };
            let right = self.parse_binary(next_min)?;
            left = match op {
                BinaryOrLogical::Logical(op) => self.expr_at(
                    ExprKind::Logical {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                    start,
                ),
                BinaryOrLogical::Binary(op) => self.expr_at(
                    ExprKind::Binary {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                    start,
                ),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, JsError> {
        let start = self.current().span;
        if self.check_keyword(Keyword::Await) {
            if self.async_depth == 0 {
                return Err(self.err_here("`await` is only valid in async functions"));
            }
            self.advance();
            let expr = self.parse_unary()?;
            return Ok(self.expr_at(ExprKind::Await(Box::new(expr)), start));
        }
        let unary = match &self.current().kind {
            TokenKind::Punct(Punct::Bang) => Some(UnaryOp::Not),
            TokenKind::Punct(Punct::Minus) => Some(UnaryOp::Neg),
            TokenKind::Punct(Punct::Plus) => Some(UnaryOp::Pos),
            TokenKind::Punct(Punct::Tilde) => Some(UnaryOp::BitNot),
            TokenKind::Keyword(Keyword::TypeOf) => Some(UnaryOp::TypeOf),
            TokenKind::Keyword(Keyword::Void) => Some(UnaryOp::Void),
            TokenKind::Keyword(Keyword::Delete) => Some(UnaryOp::Delete),
            _ => None,
        };
        if let Some(op) = unary {
            self.advance();
            let expr = self.parse_unary()?;
            if op == UnaryOp::Delete
                && !matches!(expr.kind, ExprKind::Ident(_) | ExprKind::Member { .. })
            {
                return Err(self.err_at(expr.span, "invalid delete operand"));
            }
            return Ok(self.expr_at(
                ExprKind::Unary {
                    op,
                    expr: Box::new(expr),
                },
                start,
            ));
        }
        if self.check_punct(Punct::PlusPlus) || self.check_punct(Punct::MinusMinus) {
            let op = if self.check_punct(Punct::PlusPlus) {
                UpdateOp::Inc
            } else {
                UpdateOp::Dec
            };
            self.advance();
            let target = self.parse_unary()?;
            self.require_lvalue(&target)?;
            return Ok(self.expr_at(
                ExprKind::Update {
                    op,
                    prefix: true,
                    target: Box::new(target),
                },
                start,
            ));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, JsError> {
        let start = self.current().span;
        let mut expr = self.parse_new_or_primary()?;
        let mut optional = false;
        loop {
            if self.eat_punct(Punct::Dot) {
                let name = match self.current().kind.clone() {
                    TokenKind::PrivateName(name) => {
                        self.advance();
                        self.mangle_private(&name)?
                    }
                    _ => self.parse_property_name()?,
                };
                expr = self.expr_at(
                    ExprKind::Member {
                        object: Box::new(expr),
                        property: MemberProp::Named(name),
                    },
                    start,
                );
            } else if self.eat_punct(Punct::LBracket) {
                let key = self.parse_expression()?;
                self.expect_punct(Punct::RBracket, "expected `]`")?;
                expr = self.expr_at(
                    ExprKind::Member {
                        object: Box::new(expr),
                        property: MemberProp::Computed(Box::new(key)),
                    },
                    start,
                );
            } else if self.eat_punct(Punct::LParen) {
                let args = self.parse_arguments_after_open()?;
                expr = self.expr_at(
                    ExprKind::Call {
                        callee: Box::new(expr),
                        args,
                    },
                    start,
                );
            } else if self.eat_punct(Punct::QuestionDot) {
                optional = true;
                if self.eat_punct(Punct::LParen) {
                    let args = self.parse_arguments_after_open()?;
                    expr = self.expr_at(
                        ExprKind::OptionalCall {
                            callee: Box::new(expr),
                            args,
                        },
                        start,
                    );
                } else if self.eat_punct(Punct::LBracket) {
                    let key = self.parse_expression()?;
                    self.expect_punct(Punct::RBracket, "expected `]`")?;
                    expr = self.expr_at(
                        ExprKind::OptionalMember {
                            object: Box::new(expr),
                            property: MemberProp::Computed(Box::new(key)),
                        },
                        start,
                    );
                } else {
                    let name = self.parse_property_name()?;
                    expr = self.expr_at(
                        ExprKind::OptionalMember {
                            object: Box::new(expr),
                            property: MemberProp::Named(name),
                        },
                        start,
                    );
                }
            } else if let TokenKind::Template {
                quasis,
                raws,
                exprs,
            } = self.current().kind.clone()
            {
                self.advance();
                let (quasis, raws, parsed) = self.parse_template_parts(quasis, raws, exprs)?;
                expr = self.expr_at(
                    ExprKind::TaggedTemplate {
                        tag: Box::new(expr),
                        quasis,
                        raws,
                        exprs: parsed,
                    },
                    start,
                );
            } else if self.check_punct(Punct::PlusPlus) || self.check_punct(Punct::MinusMinus) {
                let prev_line = if self.pos > 0 {
                    self.tokens[self.pos - 1].line
                } else {
                    0
                };
                if self.current().line > prev_line {
                    break;
                }
                if optional {
                    return Err(self.err_here("invalid left-hand side in assignment or update"));
                }
                let op = if self.check_punct(Punct::PlusPlus) {
                    UpdateOp::Inc
                } else {
                    UpdateOp::Dec
                };
                self.advance();
                self.require_lvalue(&expr)?;
                expr = self.expr_at(
                    ExprKind::Update {
                        op,
                        prefix: false,
                        target: Box::new(expr),
                    },
                    start,
                );
            } else {
                break;
            }
        }
        if optional {
            expr = self.expr_at(ExprKind::OptionalChain(Box::new(expr)), start);
        }
        Ok(expr)
    }

    fn parse_new_or_primary(&mut self) -> Result<Expr, JsError> {
        let start = self.current().span;
        if self.check_keyword(Keyword::New) {
            let is_new_target = matches!(
                self.peek_next().map(|token| &token.kind),
                Some(TokenKind::Punct(Punct::Dot))
            ) && matches!(
                self.tokens.get(self.pos + 2).map(|token| &token.kind),
                Some(TokenKind::Ident(name)) if name == "target"
            );
            if is_new_target {
                self.advance();
                self.advance();
                self.advance();
                return Ok(self.expr_at(ExprKind::NewTarget, start));
            }
            self.advance();
            let callee = self.parse_new_callee()?;
            let args = if self.eat_punct(Punct::LParen) {
                self.parse_arguments_after_open()?
            } else {
                Vec::new()
            };
            return Ok(self.expr_at(
                ExprKind::New {
                    callee: Box::new(callee),
                    args,
                },
                start,
            ));
        }
        self.parse_primary()
    }

    fn parse_new_callee(&mut self) -> Result<Expr, JsError> {
        let start = self.current().span;
        let mut expr = self.parse_new_or_primary()?;
        loop {
            if self.eat_punct(Punct::Dot) {
                let name = match self.current().kind.clone() {
                    TokenKind::PrivateName(name) => {
                        self.advance();
                        self.mangle_private(&name)?
                    }
                    _ => self.parse_property_name()?,
                };
                expr = self.expr_at(
                    ExprKind::Member {
                        object: Box::new(expr),
                        property: MemberProp::Named(name),
                    },
                    start,
                );
            } else if self.eat_punct(Punct::LBracket) {
                let key = self.parse_expression()?;
                self.expect_punct(Punct::RBracket, "expected `]`")?;
                expr = self.expr_at(
                    ExprKind::Member {
                        object: Box::new(expr),
                        property: MemberProp::Computed(Box::new(key)),
                    },
                    start,
                );
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_call_args_after_open(&mut self) -> Result<Vec<CallArg>, JsError> {
        let mut args = Vec::new();
        if self.eat_punct(Punct::RParen) {
            return Ok(args);
        }
        loop {
            if self.eat_punct(Punct::Ellipsis) {
                let expr = self.parse_assignment()?;
                args.push(CallArg::Spread(expr));
            } else {
                let expr = self.parse_assignment()?;
                args.push(CallArg::Expr(expr));
            }
            if self.eat_punct(Punct::Comma) {
                if self.check_punct(Punct::RParen) {
                    self.advance();
                    break;
                }
                continue;
            }
            self.expect_punct(Punct::RParen, "expected `)` after arguments")?;
            break;
        }
        Ok(args)
    }

    fn parse_arguments_after_open(&mut self) -> Result<Vec<CallArg>, JsError> {
        self.parse_call_args_after_open()
    }

    fn parse_property_name(&mut self) -> Result<String, JsError> {
        let token = self.current().clone();
        match token.kind {
            TokenKind::Ident(name) => {
                self.advance();
                Ok(name)
            }
            TokenKind::String(s) => {
                self.advance();
                Ok(s)
            }
            TokenKind::Number(n) => {
                self.advance();
                Ok(number_to_string(n))
            }
            TokenKind::Keyword(kw) => {
                self.advance();
                Ok(kw.as_str().to_string())
            }
            _ => Err(self.err_here(format!(
                "expected property name, found {}",
                token.describe()
            ))),
        }
    }

    fn is_async_method_prefix(&self) -> bool {
        matches!(&self.current().kind, TokenKind::Ident(name) if name == "async")
            && matches!(
                self.peek_next().map(|token| &token.kind),
                Some(
                    TokenKind::Ident(_)
                        | TokenKind::PrivateName(_)
                        | TokenKind::String(_)
                        | TokenKind::Number(_)
                        | TokenKind::Keyword(_)
                        | TokenKind::Punct(Punct::LBracket)
                )
            )
    }

    fn is_accessor_prefix(&self) -> bool {
        let is_get_set = matches!(&self.current().kind, TokenKind::Ident(name) if name == "get" || name == "set");
        if !is_get_set {
            return false;
        }
        matches!(
            self.peek_next().map(|t| &t.kind),
            Some(
                TokenKind::Ident(_)
                    | TokenKind::PrivateName(_)
                    | TokenKind::String(_)
                    | TokenKind::Number(_)
                    | TokenKind::Keyword(_)
                    | TokenKind::Punct(Punct::LBracket)
            )
        )
    }

    fn parse_prop_key(&mut self) -> Result<PropKey, JsError> {
        if self.eat_punct(Punct::LBracket) {
            let expr = self.parse_assignment()?;
            self.expect_punct(Punct::RBracket, "expected `]`")?;
            Ok(PropKey::Computed(expr))
        } else {
            Ok(PropKey::Named(self.parse_property_name()?))
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, JsError> {
        let start = self.current().span;
        let token = self.current().clone();
        match token.kind {
            TokenKind::Number(n) => {
                self.advance();
                Ok(self.expr_at(ExprKind::Number(n), start))
            }
            TokenKind::BigInt(n) => {
                self.advance();
                Ok(self.expr_at(ExprKind::BigInt(n), start))
            }
            TokenKind::String(s) => {
                self.advance();
                Ok(self.expr_at(ExprKind::String(s), start))
            }
            TokenKind::Template {
                quasis,
                raws,
                exprs,
            } => {
                self.advance();
                let (quasis, raws, parsed) = self.parse_template_parts(quasis, raws, exprs)?;
                Ok(self.expr_at(
                    ExprKind::Template {
                        quasis,
                        raws,
                        exprs: parsed,
                    },
                    start,
                ))
            }
            TokenKind::RegExp { pattern, flags } => {
                self.advance();
                Ok(self.expr_at(ExprKind::RegExp { pattern, flags }, start))
            }
            TokenKind::Ident(name) => {
                if name == "async"
                    && matches!(
                        self.peek_next().map(|token| &token.kind),
                        Some(TokenKind::Keyword(Keyword::Function))
                    )
                {
                    self.advance();
                    return self.parse_function_expr(start, true);
                }
                self.advance();
                Ok(self.expr_at(ExprKind::Ident(name), start))
            }
            TokenKind::Keyword(Keyword::True) => {
                self.advance();
                Ok(self.expr_at(ExprKind::Bool(true), start))
            }
            TokenKind::Keyword(Keyword::False) => {
                self.advance();
                Ok(self.expr_at(ExprKind::Bool(false), start))
            }
            TokenKind::Keyword(Keyword::Null) => {
                self.advance();
                Ok(self.expr_at(ExprKind::Null, start))
            }
            TokenKind::Keyword(Keyword::This) => {
                self.advance();
                Ok(self.expr_at(ExprKind::This, start))
            }
            TokenKind::Keyword(Keyword::Super) => {
                self.advance();
                Ok(self.expr_at(ExprKind::Super, start))
            }
            TokenKind::Keyword(Keyword::Import) => {
                let next_kind = self.peek_next().map(|token| &token.kind);
                if matches!(next_kind, Some(TokenKind::Punct(Punct::LParen))) {
                    self.advance();
                    self.advance();
                    let specifier = self.parse_assignment()?;
                    self.expect_punct(Punct::RParen, "expected `)` after import specifier")?;
                    Ok(self.expr_at(ExprKind::DynamicImport(Box::new(specifier)), start))
                } else if matches!(next_kind, Some(TokenKind::Punct(Punct::Dot))) {
                    if !self.module_mode {
                        return Err(self.err_here("`import.meta` is only valid in modules"));
                    }
                    self.advance();
                    self.advance();
                    let meta = self.expect_ident("expected `meta` after `import.`")?;
                    if meta != "meta" {
                        return Err(self.err_here("expected `meta` after `import.`"));
                    }
                    Ok(self.expr_at(ExprKind::ImportMeta, start))
                } else {
                    Err(self.err_here("unexpected `import` in expression"))
                }
            }
            TokenKind::Keyword(Keyword::Function) => self.parse_function_expr(start, false),
            TokenKind::Keyword(Keyword::Class) => {
                let (name, super_class, body) = self.parse_class(false)?;
                Ok(self.expr_at(
                    ExprKind::Class {
                        name,
                        super_class,
                        body,
                    },
                    start,
                ))
            }
            TokenKind::Punct(Punct::LParen) => {
                self.advance();
                let expr = self.parse_expression()?;
                self.expect_punct(Punct::RParen, "expected `)`")?;
                Ok(expr)
            }
            TokenKind::Punct(Punct::LBracket) => {
                self.advance();
                let mut elements = Vec::new();
                while !self.check_punct(Punct::RBracket) {
                    if self.at_eof() {
                        return Err(self.err_here("expected `]`"));
                    }
                    if self.eat_punct(Punct::Comma) {
                        elements.push(ArrayElement::Hole);
                        continue;
                    }
                    if self.eat_punct(Punct::Ellipsis) {
                        let expr = self.parse_assignment()?;
                        elements.push(ArrayElement::Spread(expr));
                    } else {
                        let expr = self.parse_assignment()?;
                        elements.push(ArrayElement::Expr(expr));
                    }
                    if self.eat_punct(Punct::Comma) {
                        continue;
                    }
                    break;
                }
                self.expect_punct(Punct::RBracket, "expected `]`")?;
                Ok(self.expr_at(ExprKind::Array(elements), start))
            }
            TokenKind::Punct(Punct::LBrace) => {
                self.advance();
                let mut properties = Vec::new();
                while !self.check_punct(Punct::RBrace) {
                    if self.at_eof() {
                        return Err(self.err_here("expected `}`"));
                    }
                    let prop_start = self.current().span;
                    if self.eat_punct(Punct::Ellipsis) {
                        let value = self.parse_assignment()?;
                        properties.push(ObjectProperty {
                            key: PropKey::Named(String::new()),
                            kind: ObjectPropKind::Spread,
                            value,
                            span: Span::positioned(
                                prop_start.start,
                                self.prev_end(),
                                prop_start.line,
                                prop_start.column,
                            ),
                        });
                        if self.eat_punct(Punct::Comma) {
                            continue;
                        }
                        break;
                    }
                    let mut is_async = false;
                    let mut is_generator = false;
                    if self.is_async_method_prefix() {
                        self.advance();
                        is_async = true;
                    }
                    if self.eat_punct(Punct::Star) {
                        is_generator = true;
                    }
                    let mut kind = ObjectPropKind::Init;
                    if !is_async && !is_generator && self.is_accessor_prefix() {
                        let is_get =
                            matches!(&self.current().kind, TokenKind::Ident(name) if name == "get");
                        self.advance();
                        kind = if is_get {
                            ObjectPropKind::Get
                        } else {
                            ObjectPropKind::Set
                        };
                    }
                    let key = self.parse_prop_key()?;
                    let value = if self.check_punct(Punct::LParen) {
                        if kind == ObjectPropKind::Init {
                            kind = ObjectPropKind::Method;
                        }
                        let params = self.parse_params()?;
                        let body = self.parse_function_block(is_async, is_generator)?;
                        let name = match &key {
                            PropKey::Named(name) => Some(name.clone()),
                            PropKey::Computed(_) => None,
                        };
                        self.expr_at(
                            ExprKind::Function {
                                name,
                                params,
                                body,
                                is_async,
                                is_generator,
                            },
                            prop_start,
                        )
                    } else if self.eat_punct(Punct::Colon) {
                        if kind != ObjectPropKind::Init || is_async || is_generator {
                            return Err(self.err_here("unexpected `:` after property name"));
                        }
                        self.parse_assignment()?
                    } else if let PropKey::Named(name) = &key {
                        if kind != ObjectPropKind::Init || is_async || is_generator {
                            return Err(self.err_here("expected `(` after property name"));
                        }
                        let name = name.clone();
                        if self.eat_punct(Punct::Assign) {
                            let default = self.parse_assignment()?;
                            let ident = self.expr_at(ExprKind::Ident(name.clone()), prop_start);
                            self.expr_at(
                                ExprKind::Assign {
                                    op: AssignOp::Assign,
                                    target: AssignTarget::Expr(Box::new(ident)),
                                    value: Box::new(default),
                                },
                                prop_start,
                            )
                        } else {
                            self.expr_at(ExprKind::Ident(name), prop_start)
                        }
                    } else {
                        return Err(self.err_here("expected `:` after property name"));
                    };
                    let value = if kind == ObjectPropKind::Get || kind == ObjectPropKind::Set {
                        if let ExprKind::Function { params, .. } = &value.kind {
                            if kind == ObjectPropKind::Get && !params.is_empty() {
                                return Err(
                                    self.err_at(prop_start, "getter must not have parameters")
                                );
                            }
                            if kind == ObjectPropKind::Set
                                && (params.len() != 1
                                    || params[0].rest
                                    || params[0].default.is_some())
                            {
                                return Err(self
                                    .err_at(prop_start, "setter must have exactly one parameter"));
                            }
                        }
                        value
                    } else {
                        value
                    };
                    properties.push(ObjectProperty {
                        key,
                        kind,
                        value,
                        span: Span::positioned(
                            prop_start.start,
                            self.prev_end(),
                            prop_start.line,
                            prop_start.column,
                        ),
                    });
                    if self.eat_punct(Punct::Comma) {
                        continue;
                    }
                    break;
                }
                self.expect_punct(Punct::RBrace, "expected `}`")?;
                Ok(self.expr_at(ExprKind::Object(properties), start))
            }
            _ => Err(self.err_here(format!("unexpected token {}", token.describe()))),
        }
    }

    fn mangle_private(&self, name: &str) -> Result<String, JsError> {
        let Some(class_id) = self.private_scopes.last() else {
            return Err(self.err_here(format!("private name `#{name}` is not defined")));
        };
        Ok(format!("\0priv{class_id}#{name}"))
    }

    fn parse_class(&mut self, require_name: bool) -> Result<ClassHeader, JsError> {
        self.expect_keyword(Keyword::Class, "expected `class`")?;
        let name = match &self.current().kind {
            TokenKind::Ident(name) => {
                let name = name.clone();
                self.advance();
                Some(name)
            }
            _ if require_name => {
                return Err(self.err_here("expected class name"));
            }
            _ => None,
        };
        let super_class = if self.eat_keyword(Keyword::Extends) {
            Some(Box::new(self.parse_postfix()?))
        } else {
            None
        };
        self.expect_punct(Punct::LBrace, "expected `{` after class header")?;
        self.next_class_id += 1;
        let class_id = self.next_class_id;
        self.private_scopes.push(class_id);
        let mut members = Vec::new();
        while !self.check_punct(Punct::RBrace) {
            if self.at_eof() {
                return Err(self.err_here("expected `}` after class body"));
            }
            if self.eat_punct(Punct::Semicolon) {
                continue;
            }
            let member_start = self.current().span;
            let mut is_static = false;
            if self.check_keyword(Keyword::Static)
                && !matches!(
                    self.peek_next().map(|t| &t.kind),
                    Some(TokenKind::Punct(Punct::LParen))
                        | Some(TokenKind::Punct(Punct::Assign))
                        | Some(TokenKind::Punct(Punct::Semicolon))
                )
            {
                is_static = true;
                self.advance();
            }
            if is_static && self.check_punct(Punct::LBrace) {
                let body = self.parse_block()?;
                let span = Span::positioned(
                    member_start.start,
                    self.prev_end(),
                    member_start.line,
                    member_start.column,
                );
                members.push(ClassMember {
                    kind: ClassMemberKind::StaticBlock,
                    is_static: true,
                    key: PropKey::Named(String::new()),
                    params: Vec::new(),
                    body,
                    init: None,
                    is_async: false,
                    is_generator: false,
                    span,
                });
                continue;
            }
            let mut is_async = false;
            let mut is_generator = false;
            if self.is_async_method_prefix() {
                self.advance();
                is_async = true;
            }
            if self.eat_punct(Punct::Star) {
                is_generator = true;
            }
            let mut kind = ClassMemberKind::Method;
            if !is_async && !is_generator && self.is_accessor_prefix() {
                let is_get =
                    matches!(&self.current().kind, TokenKind::Ident(name) if name == "get");
                self.advance();
                kind = if is_get {
                    ClassMemberKind::Get
                } else {
                    ClassMemberKind::Set
                };
            }
            let key = match self.current().kind.clone() {
                TokenKind::PrivateName(name) => {
                    self.advance();
                    PropKey::Named(self.mangle_private(&name)?)
                }
                _ => self.parse_prop_key()?,
            };
            let member_span = Span::positioned(
                member_start.start,
                self.prev_end(),
                member_start.line,
                member_start.column,
            );
            if self.check_punct(Punct::LParen) {
                if matches!(&key, PropKey::Named(name) if name == "constructor")
                    && (is_async || is_generator)
                {
                    return Err(self.err_at(
                        member_start,
                        "class constructor may not be async or a generator",
                    ));
                }
                let params = self.parse_params()?;
                if kind == ClassMemberKind::Get && !params.is_empty() {
                    return Err(self.err_at(member_start, "getter must not have parameters"));
                }
                if kind == ClassMemberKind::Set
                    && (params.len() != 1 || params[0].rest || params[0].default.is_some())
                {
                    return Err(self.err_at(member_start, "setter must have exactly one parameter"));
                }
                let body = self.parse_function_block(is_async, is_generator)?;
                members.push(ClassMember {
                    kind,
                    is_static,
                    key,
                    params,
                    body,
                    init: None,
                    is_async,
                    is_generator,
                    span: member_span,
                });
            } else {
                if kind != ClassMemberKind::Method || is_async || is_generator {
                    return Err(self.err_here("expected `(` after method name"));
                }
                if matches!(key, PropKey::Computed(_)) {
                    return Err(self.unsupported("computed class fields"));
                }
                let init = if self.eat_punct(Punct::Assign) {
                    Some(self.parse_assignment()?)
                } else {
                    None
                };
                let _ = self.eat_punct(Punct::Semicolon);
                members.push(ClassMember {
                    kind: ClassMemberKind::Field,
                    is_static,
                    key,
                    params: Vec::new(),
                    body: Vec::new(),
                    init,
                    is_async: false,
                    is_generator: false,
                    span: member_span,
                });
            }
        }
        self.expect_punct(Punct::RBrace, "expected `}` after class body")?;
        self.private_scopes.pop();
        Ok((name, super_class, members))
    }

    fn parse_template_parts(
        &self,
        quasis: Vec<String>,
        raws: Vec<String>,
        exprs: Vec<TemplateExprSource>,
    ) -> Result<ParsedTemplateParts, JsError> {
        let mut parsed = Vec::with_capacity(exprs.len());
        for source in exprs {
            parsed.push(self.parse_template_expr(&source)?);
        }
        Ok((quasis, raws, parsed))
    }

    fn parse_template_expr(&self, source: &TemplateExprSource) -> Result<Expr, JsError> {
        let tokens = match tokenize(&source.source, self.filename) {
            Ok(tokens) => tokens,
            Err(error) => return Err(adjust_syntax_error(error, source.line, source.column)),
        };
        let mut adjusted = tokens;
        for token in &mut adjusted {
            if token.line == 1 {
                token.column += source.column.saturating_sub(1);
            }
            token.line += source.line.saturating_sub(1);
            token.span.line = token.line;
            token.span.column = token.column;
        }
        let mut parser = Parser {
            tokens: adjusted,
            pos: 0,
            filename: self.filename,
            function_depth: self.function_depth,
            loop_depth: 0,
            break_depth: 0,
            async_depth: self.async_depth,
            generator_depth: self.generator_depth,
            module_mode: self.module_mode,
            module_imports: Vec::new(),
            module_exports: Vec::new(),
            module_export_all: Vec::new(),
            next_class_id: 0,
            private_scopes: Vec::new(),
        };
        let expr = parser.parse_expression()?;
        if !parser.at_eof() {
            return Err(parser.err_here("unexpected token in template expression"));
        }
        Ok(expr)
    }

    fn require_lvalue(&self, expr: &Expr) -> Result<(), JsError> {
        match expr.kind {
            ExprKind::Ident(_) | ExprKind::Member { .. } => Ok(()),
            _ => Err(self.err_at(expr.span, "invalid left-hand side in assignment or update")),
        }
    }

    fn expr_to_pattern(&self, expr: &Expr) -> Result<Pattern, JsError> {
        let (pattern, default) = self.expr_to_pattern_with_default(expr)?;
        if default.is_some() {
            return Err(self.err_at(expr.span, "invalid default value in destructuring target"));
        }
        Ok(pattern)
    }

    fn expr_to_pattern_with_default(
        &self,
        expr: &Expr,
    ) -> Result<(Pattern, Option<Expr>), JsError> {
        if let ExprKind::Assign {
            op: AssignOp::Assign,
            target: AssignTarget::Expr(target),
            value,
        } = &expr.kind
        {
            let pattern = self.expr_to_pattern(target)?;
            return Ok((pattern, Some((**value).clone())));
        }
        let pattern = match &expr.kind {
            ExprKind::Ident(name) => Pattern::Target(PatternTarget::Name(name.clone())),
            ExprKind::Member { object, property } => Pattern::Target(PatternTarget::Member {
                object: (**object).clone(),
                property: property.clone(),
            }),
            ExprKind::Array(elements) => {
                let mut out = Vec::new();
                let mut saw_rest = false;
                for (index, element) in elements.iter().enumerate() {
                    if saw_rest {
                        return Err(
                            self.err_at(expr.span, "rest element must be last in array pattern")
                        );
                    }
                    match element {
                        ArrayElement::Hole => out.push(ArrayPatternElement {
                            pattern: None,
                            default: None,
                            rest: false,
                        }),
                        ArrayElement::Spread(inner) => {
                            saw_rest = true;
                            let (pattern, _) = self.expr_to_pattern_with_default(inner)?;
                            out.push(ArrayPatternElement {
                                pattern: Some(pattern),
                                default: None,
                                rest: true,
                            });
                        }
                        ArrayElement::Expr(inner) => {
                            let (pattern, default) = self.expr_to_pattern_with_default(inner)?;
                            let _ = index;
                            out.push(ArrayPatternElement {
                                pattern: Some(pattern),
                                default,
                                rest: false,
                            });
                        }
                    }
                }
                Pattern::Array(out)
            }
            ExprKind::Object(properties) => {
                let mut out = Vec::new();
                let mut rest = None;
                for (index, property) in properties.iter().enumerate() {
                    if property.kind == ObjectPropKind::Spread {
                        if index + 1 != properties.len() {
                            return Err(self.err_at(
                                property.span,
                                "rest element must be last in object pattern",
                            ));
                        }
                        rest = Some(Box::new(self.expr_to_pattern(&property.value)?));
                        continue;
                    }
                    if property.kind != ObjectPropKind::Init {
                        return Err(
                            self.err_at(property.span, "invalid property in destructuring target")
                        );
                    }
                    let key = match &property.key {
                        PropKey::Named(name) => PatternKey::Named(name.clone()),
                        PropKey::Computed(expr) => PatternKey::Computed(expr.clone()),
                    };
                    let (pattern, default) = self.expr_to_pattern_with_default(&property.value)?;
                    out.push(ObjectPatternProperty {
                        key,
                        pattern,
                        default,
                    });
                }
                if rest.is_some()
                    && out
                        .iter()
                        .any(|property| matches!(property.key, PatternKey::Computed(_)))
                {
                    return Err(self.unsupported("object rest with computed keys"));
                }
                Pattern::Object {
                    properties: out,
                    rest,
                }
            }
            _ => {
                return Err(self.err_at(expr.span, "invalid destructuring assignment target"));
            }
        };
        Ok((pattern, None))
    }
}

enum BinaryOrLogical {
    Binary(BinaryOp),
    Logical(LogicalOp),
}

fn adjust_syntax_error(error: JsError, base_line: usize, base_column: usize) -> JsError {
    match error {
        JsError::Syntax {
            message,
            filename,
            line,
            column,
        } => {
            let adjusted_line = line.saturating_sub(1) + base_line;
            let adjusted_column = if line == 1 {
                column.saturating_sub(1) + base_column
            } else {
                column
            };
            JsError::Syntax {
                message,
                filename,
                line: adjusted_line,
                column: adjusted_column,
            }
        }
        other => other,
    }
}

fn collect_pattern_names(pattern: &Pattern, out: &mut Vec<String>) {
    match pattern {
        Pattern::Target(PatternTarget::Name(name)) => out.push(name.clone()),
        Pattern::Target(PatternTarget::Member { .. }) => {}
        Pattern::Array(elements) => {
            for element in elements {
                if let Some(pattern) = &element.pattern {
                    collect_pattern_names(pattern, out);
                }
            }
        }
        Pattern::Object { properties, rest } => {
            for property in properties {
                collect_pattern_names(&property.pattern, out);
            }
            if let Some(rest) = rest {
                collect_pattern_names(rest, out);
            }
        }
    }
}
