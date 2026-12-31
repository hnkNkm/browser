//! Bytecode compiler: AST to stack-machine instructions.

use std::rc::Rc;

use crate::ast::{
    ArrayElement, ArrowBody, AssignOp, AssignTarget, BinaryOp, CallArg, CatchClause, ClassMember,
    ClassMemberKind, Expr, ExprKind, ForInit, LogicalOp, MemberProp, ObjectPropKind, Param,
    Pattern, PatternKey, PatternTarget, PropKey, Stmt, StmtKind, SwitchCase, UnaryOp, UpdateOp,
    VarDeclarator, VarKind,
};
use crate::bytecode::{Chunk, FunctionProto, Location, Op};
use crate::lexer::Span;
use crate::value::Value;

const ARGS_BINDING: &str = "\0args";

/// Compiles a parsed script into a top-level chunk.
pub(crate) fn compile_program(statements: &[Stmt], source_name: &str) -> Rc<Chunk> {
    let source_name: Rc<str> = Rc::from(source_name);
    let strict = has_use_strict(statements);
    compile_top_level(statements, source_name, strict)
}

/// Compiles a parsed ES module body (always strict) into a top-level chunk.
pub(crate) fn compile_module(statements: &[Stmt], source_name: &str) -> Rc<Chunk> {
    compile_top_level(statements, Rc::from(source_name), true)
}

fn compile_top_level(statements: &[Stmt], source_name: Rc<str>, strict: bool) -> Rc<Chunk> {
    let mut compiler = FunctionCompiler::new(true, Rc::clone(&source_name), strict);
    let lexical = collect_direct_lexical(statements);
    for (name, mutable) in lexical {
        compiler.emit(Op::DeclareLet(name, mutable));
    }
    compiler.emit_hoisted(statements);
    for stmt in statements {
        compiler.compile_stmt(stmt);
    }
    compiler.emit(Op::Undefined);
    compiler.emit(Op::Return);
    Rc::new(compiler.chunk)
}

fn has_use_strict(statements: &[Stmt]) -> bool {
    for stmt in statements {
        if let StmtKind::Expr(expr) = &stmt.kind
            && let ExprKind::String(text) = &expr.kind
        {
            if text == "use strict" {
                return true;
            }
            continue;
        }
        break;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn compile_function(
    name: Option<&str>,
    params: Vec<Param>,
    body: Vec<Stmt>,
    is_arrow: bool,
    is_class: bool,
    is_async: bool,
    is_generator: bool,
    parent_strict: bool,
    source_name: Rc<str>,
    span: Span,
) -> Rc<FunctionProto> {
    let strict = parent_strict || has_use_strict(&body);
    let mut compiler = FunctionCompiler::new(false, Rc::clone(&source_name), strict);
    compiler.is_async = is_async;
    compiler.is_generator = is_generator;
    compiler.set_location(span);

    // Parameter names are mutable bindings initialised by the prologue.
    let mut param_names = Vec::new();
    for param in &params {
        pattern_names(&param.pattern, &mut param_names);
    }
    for name in &param_names {
        compiler.emit(Op::DeclareLet(Rc::clone(name), true));
    }
    compiler.emit_hoisted(&body);
    compiler.emit_param_prologue(&params);

    let lexical = collect_direct_lexical(&body);
    for (binding, mutable) in lexical {
        compiler.emit(Op::DeclareLet(binding, mutable));
    }
    for stmt in &body {
        compiler.compile_stmt(stmt);
    }
    compiler.emit(Op::Undefined);
    compiler.emit(Op::Return);
    Rc::new(FunctionProto {
        name: Rc::from(name.unwrap_or("")),
        params,
        is_arrow,
        is_class,
        is_async,
        is_generator,
        strict,
        chunk: Rc::new(compiler.chunk),
    })
}

/// Returns `(name, mutable)` for lexical declarations directly in `statements`.
fn collect_direct_lexical(statements: &[Stmt]) -> Vec<(Rc<str>, bool)> {
    let mut out = Vec::new();
    for stmt in statements {
        match &stmt.kind {
            StmtKind::VarDecl { kind, decls } if matches!(kind, VarKind::Let | VarKind::Const) => {
                let mutable = *kind == VarKind::Let;
                for decl in decls {
                    let mut names = Vec::new();
                    pattern_names(&decl.pattern, &mut names);
                    for name in names {
                        push_unique_pair(&mut out, name, mutable);
                    }
                }
            }
            StmtKind::ClassDecl { name, .. } => {
                push_unique_pair(&mut out, Rc::from(name.as_str()), true);
            }
            _ => {}
        }
    }
    out
}

fn push_unique_pair(list: &mut Vec<(Rc<str>, bool)>, name: Rc<str>, mutable: bool) {
    if !list.iter().any(|(existing, _)| *existing == name) {
        list.push((name, mutable));
    }
}

fn pattern_names(pattern: &Pattern, out: &mut Vec<Rc<str>>) {
    match pattern {
        Pattern::Target(PatternTarget::Name(name)) => {
            if !out.iter().any(|existing| &**existing == name.as_str()) {
                out.push(Rc::from(name.as_str()));
            }
        }
        Pattern::Target(PatternTarget::Member { .. }) => {}
        Pattern::Array(elements) => {
            for element in elements {
                if let Some(pattern) = &element.pattern {
                    pattern_names(pattern, out);
                }
            }
        }
        Pattern::Object { properties, rest } => {
            for property in properties {
                pattern_names(&property.pattern, out);
            }
            if let Some(rest) = rest {
                pattern_names(rest, out);
            }
        }
    }
}

type HoistedFunction = (Rc<str>, Vec<Param>, Vec<Stmt>, bool, bool, Span);

struct Hoisted {
    vars: Vec<Rc<str>>,
    functions: Vec<HoistedFunction>,
}

fn collect_hoisted(statements: &[Stmt], hoisted: &mut Hoisted) {
    for stmt in statements {
        match &stmt.kind {
            StmtKind::VarDecl { kind, decls } if *kind == VarKind::Var => {
                for decl in decls {
                    let mut names = Vec::new();
                    pattern_names(&decl.pattern, &mut names);
                    for name in names {
                        push_unique(&mut hoisted.vars, &name);
                    }
                }
            }
            StmtKind::FunctionDecl {
                name,
                params,
                body,
                is_async,
                is_generator,
            } => {
                push_unique(&mut hoisted.vars, name);
                hoisted.functions.push((
                    Rc::from(name.as_str()),
                    params.clone(),
                    body.clone(),
                    *is_async,
                    *is_generator,
                    stmt.span,
                ));
            }
            StmtKind::Block(inner) => collect_hoisted(inner, hoisted),
            StmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                collect_hoisted(std::slice::from_ref(&**then_branch), hoisted);
                if let Some(else_branch) = else_branch {
                    collect_hoisted(std::slice::from_ref(&**else_branch), hoisted);
                }
            }
            StmtKind::While { body, .. } | StmtKind::DoWhile { body, .. } => {
                collect_hoisted(std::slice::from_ref(&**body), hoisted);
            }
            StmtKind::For { init, body, .. } => {
                if let Some(ForInit::VarDecl { kind, decls }) = init
                    && *kind == VarKind::Var
                {
                    for decl in decls {
                        let mut names = Vec::new();
                        pattern_names(&decl.pattern, &mut names);
                        for name in names {
                            push_unique(&mut hoisted.vars, &name);
                        }
                    }
                }
                collect_hoisted(std::slice::from_ref(&**body), hoisted);
            }
            StmtKind::ForOf {
                kind, left, body, ..
            }
            | StmtKind::ForIn {
                kind, left, body, ..
            } => {
                if *kind == Some(VarKind::Var) {
                    let mut names = Vec::new();
                    pattern_names(left, &mut names);
                    for name in names {
                        push_unique(&mut hoisted.vars, &name);
                    }
                }
                collect_hoisted(std::slice::from_ref(&**body), hoisted);
            }
            StmtKind::Try {
                body,
                catch,
                finally,
            } => {
                collect_hoisted(std::slice::from_ref(&**body), hoisted);
                if let Some(catch) = catch {
                    collect_hoisted(std::slice::from_ref(&*catch.body), hoisted);
                }
                if let Some(finally) = finally {
                    collect_hoisted(std::slice::from_ref(&**finally), hoisted);
                }
            }
            StmtKind::Switch { cases, .. } => {
                for case in cases {
                    collect_hoisted(&case.body, hoisted);
                }
            }
            StmtKind::Labeled { body, .. } => {
                collect_hoisted(std::slice::from_ref(&**body), hoisted);
            }
            _ => {}
        }
    }
}

fn push_unique(list: &mut Vec<Rc<str>>, name: &str) {
    if !list.iter().any(|existing| &**existing == name) {
        list.push(Rc::from(name));
    }
}

struct Breakable {
    labels: Vec<String>,
    env_depth: usize,
    handler_depth: usize,
    break_jumps: Vec<usize>,
    continue_jumps: Vec<usize>,
    continue_ip: Option<usize>,
    is_loop: bool,
}

struct FinallyContext {
    body: Vec<Stmt>,
    handler_depth: usize,
}

struct FunctionCompiler {
    chunk: Chunk,
    scope_depth: usize,
    handler_depth: usize,
    breakables: Vec<Breakable>,
    finallys: Vec<FinallyContext>,
    strict: bool,
    is_script: bool,
    is_async: bool,
    is_generator: bool,
    temp_counter: usize,
    location: Location,
}

impl FunctionCompiler {
    fn new(is_script: bool, source_name: Rc<str>, strict: bool) -> Self {
        Self {
            chunk: Chunk::new(source_name, strict),
            scope_depth: 0,
            handler_depth: 0,
            breakables: Vec::new(),
            finallys: Vec::new(),
            strict,
            is_script,
            is_async: false,
            is_generator: false,
            temp_counter: 0,
            location: Location { line: 1, column: 1 },
        }
    }

    fn set_location(&mut self, span: Span) {
        if span.line > 0 {
            self.location = Location {
                line: span.line,
                column: span.column,
            };
        }
    }

    fn emit(&mut self, op: Op) -> usize {
        let index = self.chunk.code.len();
        self.chunk.code.push(op);
        self.chunk.locations.push(self.location);
        index
    }

    fn emit_jump(&mut self, op: impl FnOnce(u32) -> Op) -> usize {
        self.emit(op(0))
    }

    fn patch_jump(&mut self, index: usize, target: usize) {
        let target = target as u32;
        let patched = match &self.chunk.code[index] {
            Op::Jump(_) => Op::Jump(target),
            Op::JumpIfFalse(_) => Op::JumpIfFalse(target),
            Op::JumpIfTrue(_) => Op::JumpIfTrue(target),
            Op::JumpIfNotNullish(_) => Op::JumpIfNotNullish(target),
            Op::JumpIfNullishKeep(_) => Op::JumpIfNullishKeep(target),
            Op::PushHandler(_) => Op::PushHandler(target),
            _ => return,
        };
        self.chunk.code[index] = patched;
    }

    fn current_ip(&self) -> usize {
        self.chunk.code.len()
    }

    fn add_constant(&mut self, value: Value) -> u32 {
        self.chunk.add_constant(value)
    }

    fn emit_const_string(&mut self, text: &str) {
        let index = self.add_constant(Value::string(text));
        self.emit(Op::Const(index));
    }

    fn new_temp(&mut self) -> Rc<str> {
        let name = format!("\0tmp{}", self.temp_counter);
        self.temp_counter += 1;
        Rc::from(name)
    }

    fn emit_hoisted(&mut self, statements: &[Stmt]) {
        let mut hoisted = Hoisted {
            vars: Vec::new(),
            functions: Vec::new(),
        };
        collect_hoisted(statements, &mut hoisted);
        for name in &hoisted.vars {
            self.emit(Op::DeclareVar(Rc::clone(name)));
        }
        for (name, params, body, is_async, is_generator, span) in hoisted.functions {
            let proto = compile_function(
                Some(&name),
                params,
                body,
                false,
                false,
                is_async,
                is_generator,
                self.strict,
                Rc::clone(&self.chunk.source_name),
                span,
            );
            let index = self.chunk.functions.len() as u32;
            self.chunk.functions.push(proto);
            self.emit(Op::Closure(index));
            self.emit(Op::SetName(Rc::clone(&name)));
            self.emit(Op::Pop);
        }
    }

    fn emit_param_prologue(&mut self, params: &[Param]) {
        for (index, param) in params.iter().enumerate() {
            self.emit(Op::GetName(Rc::from(ARGS_BINDING)));
            let idx = self.add_constant(Value::Number(index as f64));
            self.emit(Op::Const(idx));
            if param.rest {
                self.emit(Op::CallMethod(Rc::from("slice"), 1));
            } else {
                self.emit(Op::GetIndex);
                if let Some(default) = &param.default {
                    self.emit_default_check(default);
                }
            }
            self.bind_pattern(&param.pattern);
        }
    }

    fn emit_default_check(&mut self, default: &Expr) {
        self.emit(Op::Dup);
        self.emit(Op::Undefined);
        self.emit(Op::StrictEq);
        let skip = self.emit_jump(Op::JumpIfFalse);
        self.emit(Op::Pop);
        self.compile_expr(default);
        let end = self.current_ip();
        self.patch_jump(skip, end);
    }

    /// Binds the value on top of the stack to `pattern`, consuming the value.
    fn bind_pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Target(PatternTarget::Name(name)) => {
                self.emit(Op::SetName(Rc::from(name.as_str())));
                self.emit(Op::Pop);
            }
            Pattern::Target(PatternTarget::Member { object, property }) => match property {
                MemberProp::Named(name) => {
                    self.compile_expr(object);
                    self.emit(Op::Swap);
                    self.emit(Op::SetProp(Rc::from(name.as_str())));
                    self.emit(Op::Pop);
                }
                MemberProp::Computed(key) => {
                    self.compile_expr(object);
                    self.compile_expr(key);
                    self.emit(Op::Rotate3);
                    self.emit(Op::SetIndex);
                    self.emit(Op::Pop);
                }
            },
            Pattern::Array(elements) => {
                self.emit(Op::GetIterator);
                for element in elements {
                    if element.rest {
                        self.emit(Op::IteratorRest);
                        if let Some(pattern) = &element.pattern {
                            self.bind_pattern(pattern);
                        } else {
                            self.emit(Op::Pop);
                        }
                        return;
                    }
                    match &element.pattern {
                        None => {
                            self.emit(Op::IteratorNext);
                            self.emit(Op::Pop);
                            self.emit(Op::Pop);
                        }
                        Some(pattern) => {
                            self.emit(Op::IteratorNext);
                            self.emit(Op::Pop);
                            if let Some(default) = &element.default {
                                self.emit_default_check(default);
                            }
                            self.bind_pattern(pattern);
                        }
                    }
                }
                self.emit(Op::Pop);
            }
            Pattern::Object { properties, rest } => {
                for property in properties {
                    match &property.key {
                        PatternKey::Named(key) => {
                            self.emit(Op::Dup);
                            self.emit(Op::GetProp(Rc::from(key.as_str())));
                        }
                        PatternKey::Computed(key) => {
                            self.emit(Op::Dup);
                            self.compile_expr(key);
                            self.emit(Op::GetIndex);
                        }
                    }
                    if let Some(default) = &property.default {
                        self.emit_default_check(default);
                    }
                    self.bind_pattern(&property.pattern);
                }
                if let Some(rest) = rest {
                    self.emit(Op::NewArray(0));
                    for property in properties {
                        if let PatternKey::Named(key) = &property.key {
                            self.emit_const_string(key);
                            self.emit(Op::ArrayAppend);
                        }
                    }
                    self.emit(Op::ObjectRest);
                    self.bind_pattern(rest);
                } else {
                    self.emit(Op::Pop);
                }
            }
        }
    }

    fn emit_var_initializers(&mut self, kind: VarKind, decls: &[VarDeclarator]) {
        for decl in decls {
            if let Some(init) = &decl.init {
                self.compile_expr(init);
                self.bind_pattern(&decl.pattern);
            } else if kind != VarKind::Var {
                self.emit(Op::Undefined);
                self.bind_pattern(&decl.pattern);
            }
        }
    }

    fn compile_stmt(&mut self, stmt: &Stmt) {
        self.set_location(stmt.span);
        match &stmt.kind {
            StmtKind::Empty => {}
            StmtKind::VarDecl { kind, decls } => {
                self.emit_var_initializers(*kind, decls);
            }
            StmtKind::FunctionDecl { .. } => {
                // Function declarations are initialised by `emit_hoisted`.
            }
            StmtKind::ClassDecl {
                name,
                super_class,
                body,
            } => {
                self.compile_class(Some(name), super_class.as_deref(), body, stmt.span, false);
                self.emit(Op::SetName(Rc::from(name.as_str())));
                self.emit(Op::Pop);
            }
            StmtKind::Return(value) => {
                let saved_handler = self.handler_depth;
                if let Some(expr) = value {
                    self.compile_expr(expr);
                    let temp = self.new_temp();
                    self.emit(Op::DeclareVar(Rc::clone(&temp)));
                    self.emit(Op::SetName(Rc::clone(&temp)));
                    self.emit(Op::Pop);
                    self.emit_finallys_for_exit(None);
                    self.emit(Op::GetName(temp));
                } else {
                    self.emit_finallys_for_exit(None);
                    self.emit(Op::Undefined);
                }
                self.emit(Op::Return);
                self.handler_depth = saved_handler;
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.compile_expr(cond);
                let false_jump = self.emit_jump(Op::JumpIfFalse);
                self.compile_stmt(then_branch);
                if let Some(else_branch) = else_branch {
                    let end_jump = self.emit_jump(Op::Jump);
                    let else_ip = self.current_ip();
                    self.patch_jump(false_jump, else_ip);
                    self.compile_stmt(else_branch);
                    let end_ip = self.current_ip();
                    self.patch_jump(end_jump, end_ip);
                } else {
                    let end_ip = self.current_ip();
                    self.patch_jump(false_jump, end_ip);
                }
            }
            StmtKind::While { .. }
            | StmtKind::DoWhile { .. }
            | StmtKind::For { .. }
            | StmtKind::ForOf { .. }
            | StmtKind::ForIn { .. } => {
                self.compile_loop(stmt, Vec::new());
            }
            StmtKind::Labeled { .. } => {
                let mut labels = Vec::new();
                let mut inner = stmt;
                while let StmtKind::Labeled { label, body } = &inner.kind {
                    labels.push(label.clone());
                    inner = body.as_ref();
                }
                match &inner.kind {
                    StmtKind::While { .. }
                    | StmtKind::DoWhile { .. }
                    | StmtKind::For { .. }
                    | StmtKind::ForOf { .. }
                    | StmtKind::ForIn { .. } => self.compile_loop(inner, labels),
                    _ => {
                        self.breakables.push(Breakable {
                            labels,
                            env_depth: self.scope_depth,
                            handler_depth: self.handler_depth,
                            break_jumps: Vec::new(),
                            continue_jumps: Vec::new(),
                            continue_ip: None,
                            is_loop: false,
                        });
                        self.compile_stmt(inner);
                        let end_ip = self.current_ip();
                        if let Some(info) = self.breakables.pop() {
                            for jump in info.break_jumps {
                                self.patch_jump(jump, end_ip);
                            }
                        }
                    }
                }
            }
            StmtKind::Block(statements) => {
                let lexical = collect_direct_lexical(statements);
                let pushed = !lexical.is_empty();
                if pushed {
                    self.emit(Op::PushEnv);
                    self.scope_depth += 1;
                    for (name, mutable) in lexical {
                        self.emit(Op::DeclareLet(name, mutable));
                    }
                }
                for statement in statements {
                    self.compile_stmt(statement);
                }
                if pushed {
                    self.emit(Op::PopEnv);
                    self.scope_depth -= 1;
                }
            }
            StmtKind::Break(label) => {
                if let Some(index) = self.find_breakable(label.as_deref(), false) {
                    self.emit_jump_out(index, false);
                }
            }
            StmtKind::Continue(label) => {
                if let Some(index) = self.find_breakable(label.as_deref(), true) {
                    self.emit_jump_out(index, true);
                }
            }
            StmtKind::Throw(expr) => {
                self.compile_expr(expr);
                self.emit(Op::Throw);
            }
            StmtKind::Try {
                body,
                catch,
                finally,
            } => self.compile_try(body, catch.as_ref(), finally.as_deref()),
            StmtKind::Switch {
                discriminant,
                cases,
            } => self.compile_switch(discriminant, cases),
            StmtKind::Expr(expr) => {
                self.compile_expr(expr);
                if self.is_script {
                    self.emit(Op::SetCompletion);
                } else {
                    self.emit(Op::Pop);
                }
            }
        }
    }

    fn find_breakable(&self, label: Option<&str>, is_continue: bool) -> Option<usize> {
        if let Some(label) = label {
            self.breakables.iter().rposition(|info| {
                info.labels.iter().any(|name| name == label) && (!is_continue || info.is_loop)
            })
        } else if is_continue {
            self.breakables.iter().rposition(|info| info.is_loop)
        } else {
            self.breakables.len().checked_sub(1)
        }
    }

    fn emit_jump_out(&mut self, target_index: usize, is_continue: bool) {
        let target_env = self.breakables[target_index].env_depth;
        let target_handler = self.breakables[target_index].handler_depth;
        let saved_handler = self.handler_depth;
        self.emit_finallys_for_exit(Some(target_handler));
        let handler_pops = self.handler_depth.saturating_sub(target_handler);
        for _ in 0..handler_pops {
            self.emit(Op::PopHandler);
        }
        let env_pops = self.scope_depth.saturating_sub(target_env);
        for _ in 0..env_pops {
            self.emit(Op::PopEnv);
        }
        let jump = self.emit_jump(Op::Jump);
        if is_continue {
            self.breakables[target_index].continue_jumps.push(jump);
        } else {
            self.breakables[target_index].break_jumps.push(jump);
        }
        self.handler_depth = saved_handler;
    }

    /// Emits inline copies of active `finally` bodies for an exit path.
    ///
    /// When `target_handler_depth` is `Some`, only finally blocks whose handler
    /// was pushed inside the target are run.
    fn emit_finallys_for_exit(&mut self, target_handler_depth: Option<usize>) {
        let mut popped = Vec::new();
        while let Some(ctx_handler) = self.finallys.last().map(|ctx| ctx.handler_depth) {
            let crossed = match target_handler_depth {
                None => true,
                Some(target) => ctx_handler > target,
            };
            if !crossed {
                break;
            }
            let Some(ctx) = self.finallys.pop() else {
                break;
            };
            while self.handler_depth > ctx.handler_depth {
                self.emit(Op::PopHandler);
                self.handler_depth -= 1;
            }
            self.emit(Op::PopHandler);
            self.handler_depth = self.handler_depth.saturating_sub(1);
            for stmt in &ctx.body {
                self.compile_stmt(stmt);
            }
            popped.push(ctx);
        }
        while let Some(ctx) = popped.pop() {
            self.finallys.push(ctx);
        }
    }

    fn compile_loop(&mut self, stmt: &Stmt, labels: Vec<String>) {
        self.set_location(stmt.span);
        match &stmt.kind {
            StmtKind::While { cond, body } => {
                let loop_start = self.current_ip();
                self.compile_expr(cond);
                let exit_jump = self.emit_jump(Op::JumpIfFalse);
                self.breakables.push(Breakable {
                    labels,
                    env_depth: self.scope_depth,
                    handler_depth: self.handler_depth,
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                    continue_ip: Some(loop_start),
                    is_loop: true,
                });
                self.compile_stmt(body);
                self.emit(Op::Jump(loop_start as u32));
                let end_ip = self.current_ip();
                self.patch_jump(exit_jump, end_ip);
                if let Some(info) = self.breakables.pop() {
                    for jump in info.break_jumps {
                        self.patch_jump(jump, end_ip);
                    }
                    for jump in info.continue_jumps {
                        self.patch_jump(jump, loop_start);
                    }
                }
            }
            StmtKind::DoWhile { body, cond } => {
                let loop_start = self.current_ip();
                self.breakables.push(Breakable {
                    labels,
                    env_depth: self.scope_depth,
                    handler_depth: self.handler_depth,
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                    continue_ip: None,
                    is_loop: true,
                });
                self.compile_stmt(body);
                let cond_ip = self.current_ip();
                if let Some(info) = self.breakables.last_mut() {
                    info.continue_ip = Some(cond_ip);
                }
                self.compile_expr(cond);
                self.emit(Op::JumpIfTrue(loop_start as u32));
                let end_ip = self.current_ip();
                if let Some(info) = self.breakables.pop() {
                    for jump in info.break_jumps {
                        self.patch_jump(jump, end_ip);
                    }
                    for jump in info.continue_jumps {
                        self.patch_jump(jump, cond_ip);
                    }
                }
            }
            StmtKind::For {
                init,
                cond,
                update,
                body,
            } => {
                let mut pushed_env = false;
                if let Some(ForInit::VarDecl { kind, decls }) = init
                    && matches!(kind, VarKind::Let | VarKind::Const)
                {
                    self.emit(Op::PushEnv);
                    self.scope_depth += 1;
                    pushed_env = true;
                    let mut names = Vec::new();
                    for decl in decls {
                        pattern_names(&decl.pattern, &mut names);
                    }
                    for name in names {
                        self.emit(Op::DeclareLet(name, *kind == VarKind::Let));
                    }
                }
                match init {
                    Some(ForInit::VarDecl { kind, decls }) => {
                        self.emit_var_initializers(*kind, decls);
                    }
                    Some(ForInit::Expr(expr)) => {
                        self.compile_expr(expr);
                        self.emit(Op::Pop);
                    }
                    None => {}
                }
                let cond_ip = self.current_ip();
                let exit_jump = if let Some(cond) = cond {
                    self.compile_expr(cond);
                    Some(self.emit_jump(Op::JumpIfFalse))
                } else {
                    None
                };
                self.breakables.push(Breakable {
                    labels,
                    env_depth: self.scope_depth,
                    handler_depth: self.handler_depth,
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                    continue_ip: None,
                    is_loop: true,
                });
                self.compile_stmt(body);
                let continue_ip = self.current_ip();
                if pushed_env {
                    self.emit(Op::CloneEnv);
                }
                if let Some(update) = update {
                    self.compile_expr(update);
                    self.emit(Op::Pop);
                }
                self.emit(Op::Jump(cond_ip as u32));
                let end_ip = self.current_ip();
                if let Some(jump) = exit_jump {
                    self.patch_jump(jump, end_ip);
                }
                if let Some(info) = self.breakables.pop() {
                    for jump in info.break_jumps {
                        self.patch_jump(jump, end_ip);
                    }
                    for jump in info.continue_jumps {
                        self.patch_jump(jump, continue_ip);
                    }
                }
                if pushed_env {
                    self.emit(Op::PopEnv);
                    self.scope_depth -= 1;
                }
            }
            StmtKind::ForOf {
                kind,
                left,
                right,
                body,
                is_await,
            } => {
                self.compile_expr(right);
                if *is_await {
                    self.emit(Op::GetAsyncIterator);
                    self.compile_await_iteration_loop(*kind, left, body, labels);
                } else {
                    self.emit(Op::GetIterator);
                    self.compile_iteration_loop(*kind, left, body, labels);
                }
            }
            StmtKind::ForIn {
                kind,
                left,
                right,
                body,
            } => {
                self.compile_expr(right);
                self.emit(Op::ForInKeys);
                self.emit(Op::GetIterator);
                self.compile_iteration_loop(*kind, left, body, labels);
            }
            _ => {}
        }
    }

    fn compile_await_iteration_loop(
        &mut self,
        kind: Option<VarKind>,
        left: &Pattern,
        body: &Stmt,
        labels: Vec<String>,
    ) {
        let loop_start = self.current_ip();
        self.emit(Op::Dup);
        self.emit(Op::CallMethod(Rc::from("next"), 0));
        self.emit(Op::Await);
        self.emit(Op::Dup);
        self.emit(Op::GetProp(Rc::from("done")));
        let body_jump = self.emit_jump(Op::JumpIfFalse);
        self.emit(Op::Pop);
        let exit_jump = self.emit_jump(Op::Jump);
        let body_ip = self.current_ip();
        self.patch_jump(body_jump, body_ip);
        self.breakables.push(Breakable {
            labels,
            env_depth: self.scope_depth,
            handler_depth: self.handler_depth,
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
            continue_ip: Some(loop_start),
            is_loop: true,
        });
        let mut pushed_env = false;
        if let Some(var_kind) = kind
            && matches!(var_kind, VarKind::Let | VarKind::Const)
        {
            self.emit(Op::PushEnv);
            self.scope_depth += 1;
            pushed_env = true;
            let mut names = Vec::new();
            pattern_names(left, &mut names);
            for name in names {
                self.emit(Op::DeclareLet(name, var_kind == VarKind::Let));
            }
        }
        self.emit(Op::Dup);
        self.emit(Op::GetProp(Rc::from("value")));
        self.bind_pattern(left);
        self.emit(Op::Pop);
        self.compile_stmt(body);
        if pushed_env {
            self.emit(Op::PopEnv);
            self.scope_depth -= 1;
        }
        self.emit(Op::Jump(loop_start as u32));
        let cleanup_ip = self.current_ip();
        self.patch_jump(exit_jump, cleanup_ip);
        self.emit(Op::Pop);
        if let Some(info) = self.breakables.pop() {
            for jump in info.break_jumps {
                self.patch_jump(jump, cleanup_ip);
            }
            for jump in info.continue_jumps {
                self.patch_jump(jump, loop_start);
            }
        }
    }

    fn compile_iteration_loop(
        &mut self,
        kind: Option<VarKind>,
        left: &Pattern,
        body: &Stmt,
        labels: Vec<String>,
    ) {
        let loop_start = self.current_ip();
        self.emit(Op::IteratorNext);
        let body_jump = self.emit_jump(Op::JumpIfFalse);
        self.emit(Op::Pop);
        let end_jump = self.emit_jump(Op::Jump);
        let body_ip = self.current_ip();
        self.patch_jump(body_jump, body_ip);
        self.breakables.push(Breakable {
            labels,
            env_depth: self.scope_depth,
            handler_depth: self.handler_depth,
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
            continue_ip: Some(loop_start),
            is_loop: true,
        });
        let mut pushed_env = false;
        if let Some(var_kind) = kind
            && matches!(var_kind, VarKind::Let | VarKind::Const)
        {
            self.emit(Op::PushEnv);
            self.scope_depth += 1;
            pushed_env = true;
            let mut names = Vec::new();
            pattern_names(left, &mut names);
            for name in names {
                self.emit(Op::DeclareLet(name, var_kind == VarKind::Let));
            }
        }
        self.bind_pattern(left);
        self.compile_stmt(body);
        if pushed_env {
            self.emit(Op::PopEnv);
            self.scope_depth -= 1;
        }
        self.emit(Op::Jump(loop_start as u32));
        let cleanup_ip = self.current_ip();
        self.patch_jump(end_jump, cleanup_ip);
        self.emit(Op::Pop);
        if let Some(info) = self.breakables.pop() {
            for jump in info.break_jumps {
                self.patch_jump(jump, cleanup_ip);
            }
            for jump in info.continue_jumps {
                self.patch_jump(jump, loop_start);
            }
        }
    }

    fn compile_try(&mut self, body: &Stmt, catch: Option<&CatchClause>, finally: Option<&Stmt>) {
        if let Some(finally) = finally {
            let temp = self.new_temp();
            let handler_jump = self.emit_jump(Op::PushHandler);
            self.handler_depth += 1;
            self.finallys.push(FinallyContext {
                body: match &finally.kind {
                    StmtKind::Block(statements) => statements.clone(),
                    _ => vec![finally.clone()],
                },
                handler_depth: self.handler_depth,
            });
            if let Some(catch) = catch {
                self.compile_try_catch(body, catch);
            } else {
                self.compile_stmt(body);
            }
            if let Some(ctx) = self.finallys.pop() {
                self.handler_depth = self.handler_depth.min(ctx.handler_depth.saturating_sub(1));
            }
            self.emit(Op::PopHandler);
            self.compile_stmt(finally);
            let end_jump = self.emit_jump(Op::Jump);
            let catch_ip = self.current_ip();
            self.patch_jump(handler_jump, catch_ip);
            self.emit(Op::DeclareVar(Rc::clone(&temp)));
            self.emit(Op::SetName(Rc::clone(&temp)));
            self.emit(Op::Pop);
            self.compile_stmt(finally);
            self.emit(Op::GetName(temp));
            self.emit(Op::Throw);
            let end_ip = self.current_ip();
            self.patch_jump(end_jump, end_ip);
        } else if let Some(catch) = catch {
            self.compile_try_catch(body, catch);
        } else {
            self.compile_stmt(body);
        }
    }

    fn compile_try_catch(&mut self, body: &Stmt, catch: &CatchClause) {
        let handler_jump = self.emit_jump(Op::PushHandler);
        self.handler_depth += 1;
        self.compile_stmt(body);
        self.emit(Op::PopHandler);
        self.handler_depth -= 1;
        let end_jump = self.emit_jump(Op::Jump);
        let catch_ip = self.current_ip();
        self.patch_jump(handler_jump, catch_ip);
        // Caught value is on top of the stack.
        let mut pushed_env = false;
        if let Some(param) = &catch.param {
            self.emit(Op::PushEnv);
            self.scope_depth += 1;
            pushed_env = true;
            let mut names = Vec::new();
            pattern_names(param, &mut names);
            for name in names {
                self.emit(Op::DeclareLet(name, true));
            }
            self.bind_pattern(param);
        } else {
            self.emit(Op::Pop);
        }
        self.compile_stmt(&catch.body);
        if pushed_env {
            self.emit(Op::PopEnv);
            self.scope_depth -= 1;
        }
        let end_ip = self.current_ip();
        self.patch_jump(end_jump, end_ip);
    }

    fn compile_switch(&mut self, discriminant: &Expr, cases: &[SwitchCase]) {
        self.compile_expr(discriminant);
        let mut lexical = Vec::new();
        for case in cases {
            for (name, mutable) in collect_direct_lexical(&case.body) {
                push_unique_pair(&mut lexical, name, mutable);
            }
        }
        let pushed_env = !lexical.is_empty();
        if pushed_env {
            self.emit(Op::PushEnv);
            self.scope_depth += 1;
            for (name, mutable) in lexical {
                self.emit(Op::DeclareLet(name, mutable));
            }
        }
        self.breakables.push(Breakable {
            labels: Vec::new(),
            env_depth: self.scope_depth,
            handler_depth: self.handler_depth,
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
            continue_ip: None,
            is_loop: false,
        });
        let mut case_jumps = Vec::new();
        let mut default_index = None;
        for (index, case) in cases.iter().enumerate() {
            if let Some(test) = &case.test {
                self.emit(Op::Dup);
                self.compile_expr(test);
                self.emit(Op::StrictEq);
                let jump = self.emit_jump(Op::JumpIfTrue);
                case_jumps.push((jump, index));
            } else {
                default_index = Some(index);
            }
        }
        let mut no_match_jumps = Vec::new();
        if let Some(index) = default_index {
            let jump = self.emit_jump(Op::Jump);
            case_jumps.push((jump, index));
        } else {
            self.emit(Op::Pop);
            no_match_jumps.push(self.emit_jump(Op::Jump));
        }
        let mut entry_labels = Vec::new();
        let mut body_labels = Vec::new();
        let mut fallthrough_jumps = Vec::new();
        for (index, case) in cases.iter().enumerate() {
            entry_labels.push(self.current_ip());
            self.emit(Op::Pop);
            body_labels.push(self.current_ip());
            for stmt in &case.body {
                self.compile_stmt(stmt);
            }
            if index + 1 < cases.len() {
                let jump = self.emit_jump(Op::Jump);
                fallthrough_jumps.push((jump, index));
            }
        }
        let cleanup_ip = self.current_ip();
        for (jump, case_index) in case_jumps {
            if let Some(label) = entry_labels.get(case_index) {
                self.patch_jump(jump, *label);
            }
        }
        for (jump, case_index) in fallthrough_jumps {
            if let Some(label) = body_labels.get(case_index + 1) {
                self.patch_jump(jump, *label);
            }
        }
        for jump in no_match_jumps {
            self.patch_jump(jump, cleanup_ip);
        }
        if pushed_env {
            self.emit(Op::PopEnv);
            self.scope_depth -= 1;
        }
        let end_ip = self.current_ip();
        if let Some(info) = self.breakables.pop() {
            for jump in info.break_jumps {
                self.patch_jump(jump, end_ip);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_function_expr(
        &mut self,
        name: Option<&str>,
        params: Vec<Param>,
        body: Vec<Stmt>,
        is_arrow: bool,
        is_class: bool,
        is_async: bool,
        is_generator: bool,
        span: Span,
    ) {
        let proto = compile_function(
            name,
            params,
            body,
            is_arrow,
            is_class,
            is_async,
            is_generator,
            self.strict,
            Rc::clone(&self.chunk.source_name),
            span,
        );
        let index = self.chunk.functions.len() as u32;
        self.chunk.functions.push(proto);
        self.emit(Op::Closure(index));
    }

    fn compile_class(
        &mut self,
        name: Option<&str>,
        super_class: Option<&Expr>,
        members: &[ClassMember],
        span: Span,
        as_expression: bool,
    ) {
        let saved_strict = self.strict;
        self.strict = true;
        let named_expression = as_expression && name.is_some();
        if named_expression && let Some(class_name) = name {
            self.emit(Op::PushEnv);
            self.scope_depth += 1;
            self.emit(Op::DeclareLet(Rc::from(class_name), false));
        }
        let has_super = super_class.is_some();
        let constructor_member = members.iter().find(|member| {
            !member.is_static
                && member.kind == ClassMemberKind::Method
                && matches!(&member.key, PropKey::Named(key) if key == "constructor")
        });
        let field_stmt = |name: &str, init: &Option<Expr>, field_span: Span| -> Stmt {
            let value = init.clone().unwrap_or_else(|| Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Void,
                    expr: Box::new(Expr {
                        kind: ExprKind::Number(0.0),
                        span: field_span,
                    }),
                },
                span: field_span,
            });
            let target = Expr {
                kind: ExprKind::Member {
                    object: Box::new(Expr {
                        kind: ExprKind::This,
                        span: field_span,
                    }),
                    property: MemberProp::Named(name.to_string()),
                },
                span: field_span,
            };
            Stmt {
                kind: StmtKind::Expr(Expr {
                    kind: ExprKind::Assign {
                        op: AssignOp::Assign,
                        target: AssignTarget::Expr(Box::new(target)),
                        value: Box::new(value),
                    },
                    span: field_span,
                }),
                span: field_span,
            }
        };
        let instance_field_stmts: Vec<Stmt> = members
            .iter()
            .filter(|member| !member.is_static && member.kind == ClassMemberKind::Field)
            .filter_map(|member| match &member.key {
                PropKey::Named(key) => Some(field_stmt(key, &member.init, member.span)),
                PropKey::Computed(_) => None,
            })
            .collect();
        let (params, mut body) = if let Some(ctor) = constructor_member {
            (ctor.params.clone(), ctor.body.clone())
        } else if has_super {
            // Default derived constructor: super(...arguments)
            let super_expr = Expr {
                kind: ExprKind::Super,
                span,
            };
            let arguments = Expr {
                kind: ExprKind::Ident("arguments".to_string()),
                span,
            };
            let call = Expr {
                kind: ExprKind::Call {
                    callee: Box::new(super_expr),
                    args: vec![CallArg::Spread(arguments)],
                },
                span,
            };
            (
                Vec::new(),
                vec![Stmt {
                    kind: StmtKind::Expr(call),
                    span,
                }],
            )
        } else {
            (Vec::new(), Vec::new())
        };
        if !instance_field_stmts.is_empty() {
            if has_super {
                let super_pos = body.iter().position(|stmt| {
                    matches!(
                        &stmt.kind,
                        StmtKind::Expr(expr)
                            if matches!(
                                &expr.kind,
                                ExprKind::Call { callee, .. }
                                    if matches!(callee.kind, ExprKind::Super)
                            )
                    )
                });
                match super_pos {
                    Some(pos) => {
                        let tail = body.split_off(pos + 1);
                        body.extend(instance_field_stmts);
                        body.extend(tail);
                    }
                    None => body.extend(instance_field_stmts),
                }
            } else {
                let tail = std::mem::take(&mut body);
                body = instance_field_stmts;
                body.extend(tail);
            }
        }
        let ctor_name = name.unwrap_or("");
        self.compile_function_expr(
            if ctor_name.is_empty() {
                None
            } else {
                Some(ctor_name)
            },
            params,
            body,
            false,
            true,
            false,
            false,
            span,
        );
        if let Some(super_class) = super_class {
            self.compile_expr(super_class);
        }
        self.emit(Op::InitClass { has_super });
        if let Some(class_name) = name {
            self.emit(Op::Dup);
            self.emit(Op::SetName(Rc::from(class_name)));
            self.emit(Op::Pop);
        }
        for member in members {
            if matches!(
                member.kind,
                ClassMemberKind::Field | ClassMemberKind::StaticBlock
            ) {
                continue;
            }
            if let Some(ctor) = constructor_member
                && std::ptr::eq(member, ctor)
            {
                continue;
            }
            let method_name = match &member.key {
                PropKey::Named(key) => Some(key.as_str()),
                PropKey::Computed(_) => None,
            };
            if member.is_static {
                self.emit(Op::Dup);
            } else {
                self.emit(Op::Dup);
                self.emit(Op::GetProp(Rc::from("prototype")));
            }
            if let PropKey::Computed(key) = &member.key {
                self.compile_expr(key);
            }
            self.compile_function_expr(
                method_name,
                member.params.clone(),
                member.body.clone(),
                false,
                false,
                member.is_async,
                member.is_generator,
                member.span,
            );
            match (&member.key, member.kind) {
                (PropKey::Named(key), ClassMemberKind::Method) => {
                    self.emit(Op::DefineMethod(Rc::from(key.as_str()), false));
                }
                (PropKey::Computed(_), ClassMemberKind::Method) => {
                    self.emit(Op::DefineMethodKey(false));
                }
                (PropKey::Named(key), ClassMemberKind::Get) => {
                    self.emit(Op::DefineAccessor {
                        key: Rc::from(key.as_str()),
                        get: true,
                        enumerable: false,
                    });
                }
                (PropKey::Named(key), ClassMemberKind::Set) => {
                    self.emit(Op::DefineAccessor {
                        key: Rc::from(key.as_str()),
                        get: false,
                        enumerable: false,
                    });
                }
                (PropKey::Computed(_), ClassMemberKind::Get) => {
                    self.emit(Op::DefineAccessorKey {
                        get: true,
                        enumerable: false,
                    });
                }
                (PropKey::Computed(_), ClassMemberKind::Set) => {
                    self.emit(Op::DefineAccessorKey {
                        get: false,
                        enumerable: false,
                    });
                }
                (_, ClassMemberKind::Field | ClassMemberKind::StaticBlock) => {}
            }
            self.emit(Op::Pop);
        }
        for member in members {
            if !member.is_static {
                continue;
            }
            match member.kind {
                ClassMemberKind::Field => {
                    let PropKey::Named(key) = &member.key else {
                        continue;
                    };
                    let body = match &member.init {
                        Some(init) => vec![Stmt {
                            kind: StmtKind::Return(Some(init.clone())),
                            span: member.span,
                        }],
                        None => Vec::new(),
                    };
                    self.emit(Op::Dup);
                    self.emit(Op::Dup);
                    self.compile_function_expr(
                        None,
                        Vec::new(),
                        body,
                        false,
                        false,
                        false,
                        false,
                        member.span,
                    );
                    self.emit(Op::Rotate3);
                    self.emit(Op::CallWithThis(0));
                    self.emit(Op::SetProp(Rc::from(key.as_str())));
                    self.emit(Op::Pop);
                }
                ClassMemberKind::StaticBlock => {
                    self.emit(Op::Dup);
                    self.compile_function_expr(
                        None,
                        Vec::new(),
                        member.body.clone(),
                        false,
                        false,
                        false,
                        false,
                        member.span,
                    );
                    self.emit(Op::Rotate3);
                    self.emit(Op::CallWithThis(0));
                    self.emit(Op::Pop);
                }
                _ => {}
            }
        }
        if named_expression {
            self.emit(Op::PopEnv);
            self.scope_depth -= 1;
        }
        self.strict = saved_strict;
    }

    fn compile_args_array(&mut self, args: &[CallArg]) {
        self.emit(Op::NewArray(0));
        for arg in args {
            match arg {
                CallArg::Expr(expr) => {
                    self.compile_expr(expr);
                    self.emit(Op::ArrayAppend);
                }
                CallArg::Spread(expr) => {
                    self.compile_expr(expr);
                    self.emit(Op::ArraySpread);
                }
            }
        }
    }

    fn has_spread(args: &[CallArg]) -> bool {
        args.iter().any(|arg| matches!(arg, CallArg::Spread(_)))
    }

    fn compile_expr(&mut self, expr: &Expr) {
        self.set_location(expr.span);
        match &expr.kind {
            ExprKind::Number(n) => {
                let idx = self.add_constant(Value::Number(*n));
                self.emit(Op::Const(idx));
            }
            ExprKind::BigInt(n) => {
                let idx = self.add_constant(Value::BigInt(*n));
                self.emit(Op::Const(idx));
            }
            ExprKind::String(s) => {
                self.emit_const_string(s);
            }
            ExprKind::Bool(true) => {
                self.emit(Op::True);
            }
            ExprKind::Bool(false) => {
                self.emit(Op::False);
            }
            ExprKind::Null => {
                self.emit(Op::Null);
            }
            ExprKind::This => {
                self.emit(Op::GetThis);
            }
            ExprKind::Super => {
                self.emit(Op::GetThis);
            }
            ExprKind::Ident(name) => {
                self.emit(Op::GetName(Rc::from(name.as_str())));
            }
            ExprKind::Array(elements) => {
                let has_spread = elements
                    .iter()
                    .any(|element| matches!(element, ArrayElement::Spread(_)));
                if has_spread {
                    self.emit(Op::NewArray(0));
                    for element in elements {
                        match element {
                            ArrayElement::Expr(expr) => {
                                self.compile_expr(expr);
                                self.emit(Op::ArrayAppend);
                            }
                            ArrayElement::Spread(expr) => {
                                self.compile_expr(expr);
                                self.emit(Op::ArraySpread);
                            }
                            ArrayElement::Hole => {
                                self.emit(Op::Undefined);
                                self.emit(Op::ArrayAppend);
                            }
                        }
                    }
                } else {
                    for element in elements {
                        match element {
                            ArrayElement::Expr(expr) => self.compile_expr(expr),
                            ArrayElement::Spread(_) | ArrayElement::Hole => {
                                self.emit(Op::Undefined);
                            }
                        }
                    }
                    self.emit(Op::NewArray(elements.len() as u32));
                }
            }
            ExprKind::Object(properties) => {
                self.emit(Op::NewObject);
                for property in properties {
                    if property.kind == ObjectPropKind::Spread {
                        self.compile_expr(&property.value);
                        self.emit(Op::ObjectSpread);
                        continue;
                    }
                    if let PropKey::Computed(key) = &property.key {
                        self.compile_expr(key);
                    }
                    self.compile_expr(&property.value);
                    match (&property.key, property.kind) {
                        (PropKey::Named(key), ObjectPropKind::Init) => {
                            self.emit(Op::DefineProp(Rc::from(key.as_str())));
                        }
                        (PropKey::Computed(_), ObjectPropKind::Init) => {
                            self.emit(Op::DefinePropKey);
                        }
                        (PropKey::Named(key), ObjectPropKind::Method) => {
                            self.emit(Op::DefineMethod(Rc::from(key.as_str()), true));
                        }
                        (PropKey::Computed(_), ObjectPropKind::Method) => {
                            self.emit(Op::DefineMethodKey(true));
                        }
                        (PropKey::Named(key), ObjectPropKind::Get) => {
                            self.emit(Op::DefineAccessor {
                                key: Rc::from(key.as_str()),
                                get: true,
                                enumerable: true,
                            });
                        }
                        (PropKey::Named(key), ObjectPropKind::Set) => {
                            self.emit(Op::DefineAccessor {
                                key: Rc::from(key.as_str()),
                                get: false,
                                enumerable: true,
                            });
                        }
                        (PropKey::Computed(_), ObjectPropKind::Get) => {
                            self.emit(Op::DefineAccessorKey {
                                get: true,
                                enumerable: true,
                            });
                        }
                        (PropKey::Computed(_), ObjectPropKind::Set) => {
                            self.emit(Op::DefineAccessorKey {
                                get: false,
                                enumerable: true,
                            });
                        }
                        (_, ObjectPropKind::Spread) => {}
                    }
                }
            }
            ExprKind::Function {
                name,
                params,
                body,
                is_async,
                is_generator,
            } => {
                self.compile_function_expr(
                    name.as_deref(),
                    params.clone(),
                    body.clone(),
                    false,
                    false,
                    *is_async,
                    *is_generator,
                    expr.span,
                );
            }
            ExprKind::Arrow {
                params,
                body,
                is_async,
            } => {
                let body_statements = match body {
                    ArrowBody::Expr(expr) => vec![Stmt {
                        kind: StmtKind::Return(Some((**expr).clone())),
                        span: expr.span,
                    }],
                    ArrowBody::Block(statements) => statements.clone(),
                };
                self.compile_function_expr(
                    None,
                    params.clone(),
                    body_statements,
                    true,
                    false,
                    *is_async,
                    false,
                    expr.span,
                );
            }
            ExprKind::Class {
                name,
                super_class,
                body,
            } => {
                self.compile_class(
                    name.as_deref(),
                    super_class.as_deref(),
                    body,
                    expr.span,
                    true,
                );
            }
            ExprKind::Unary { op, expr: inner } => match op {
                UnaryOp::TypeOf => {
                    if let ExprKind::Ident(name) = &inner.kind {
                        self.emit(Op::TypeOfName(Rc::from(name.as_str())));
                    } else {
                        self.compile_expr(inner);
                        self.emit(Op::TypeOf);
                    }
                }
                UnaryOp::Void => {
                    self.compile_expr(inner);
                    self.emit(Op::Pop);
                    self.emit(Op::Undefined);
                }
                UnaryOp::Delete => match &inner.kind {
                    ExprKind::Ident(name) => {
                        self.emit(Op::DeleteName(Rc::from(name.as_str())));
                    }
                    ExprKind::Member { object, property } => {
                        if matches!(object.kind, ExprKind::Super) {
                            self.emit(Op::False);
                        } else {
                            self.compile_expr(object);
                            match property {
                                MemberProp::Named(name) => {
                                    self.emit(Op::DeleteProp(Rc::from(name.as_str())));
                                }
                                MemberProp::Computed(key) => {
                                    self.compile_expr(key);
                                    self.emit(Op::DeleteIndex);
                                }
                            }
                        }
                    }
                    _ => {
                        self.emit(Op::False);
                    }
                },
                UnaryOp::Neg => {
                    self.compile_expr(inner);
                    self.emit(Op::Neg);
                }
                UnaryOp::Pos => {
                    self.compile_expr(inner);
                    self.emit(Op::Pos);
                }
                UnaryOp::Not => {
                    self.compile_expr(inner);
                    self.emit(Op::Not);
                }
                UnaryOp::BitNot => {
                    self.compile_expr(inner);
                    self.emit(Op::BitNot);
                }
            },
            ExprKind::Binary { op, left, right } => {
                self.compile_expr(left);
                self.compile_expr(right);
                let op = match op {
                    BinaryOp::Add => Op::Add,
                    BinaryOp::Sub => Op::Sub,
                    BinaryOp::Mul => Op::Mul,
                    BinaryOp::Div => Op::Div,
                    BinaryOp::Mod => Op::Mod,
                    BinaryOp::Pow => Op::Pow,
                    BinaryOp::BitAnd => Op::BitAnd,
                    BinaryOp::BitOr => Op::BitOr,
                    BinaryOp::BitXor => Op::BitXor,
                    BinaryOp::Shl => Op::Shl,
                    BinaryOp::Shr => Op::Shr,
                    BinaryOp::Ushr => Op::Ushr,
                    BinaryOp::Eq => Op::Eq,
                    BinaryOp::Neq => Op::Neq,
                    BinaryOp::StrictEq => Op::StrictEq,
                    BinaryOp::StrictNeq => Op::StrictNeq,
                    BinaryOp::Lt => Op::Lt,
                    BinaryOp::Le => Op::Le,
                    BinaryOp::Gt => Op::Gt,
                    BinaryOp::Ge => Op::Ge,
                    BinaryOp::In => Op::In,
                    BinaryOp::InstanceOf => Op::InstanceOf,
                };
                self.emit(op);
            }
            ExprKind::Logical { op, left, right } => {
                self.compile_expr(left);
                self.emit(Op::Dup);
                let short_jump = match op {
                    LogicalOp::And => self.emit_jump(Op::JumpIfFalse),
                    LogicalOp::Or => self.emit_jump(Op::JumpIfTrue),
                    LogicalOp::Nullish => self.emit_jump(Op::JumpIfNotNullish),
                };
                self.emit(Op::Pop);
                self.compile_expr(right);
                let end_ip = self.current_ip();
                self.patch_jump(short_jump, end_ip);
            }
            ExprKind::Assign { op, target, value } => {
                self.compile_assignment(*op, target, value);
            }
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                self.compile_expr(cond);
                let false_jump = self.emit_jump(Op::JumpIfFalse);
                self.compile_expr(then_expr);
                let end_jump = self.emit_jump(Op::Jump);
                let else_ip = self.current_ip();
                self.patch_jump(false_jump, else_ip);
                self.compile_expr(else_expr);
                let end_ip = self.current_ip();
                self.patch_jump(end_jump, end_ip);
            }
            ExprKind::Call { callee, args } => {
                let spread = Self::has_spread(args);
                if matches!(callee.kind, ExprKind::Super) {
                    if spread {
                        self.compile_args_array(args);
                        self.emit(Op::CallSuperArray);
                    } else {
                        for arg in args {
                            if let CallArg::Expr(expr) = arg {
                                self.compile_expr(expr);
                            }
                        }
                        self.emit(Op::CallSuper(args.len() as u32));
                    }
                    return;
                }
                if let ExprKind::Member { object, property } = &callee.kind {
                    if matches!(object.kind, ExprKind::Super) {
                        match property {
                            MemberProp::Named(name) => {
                                if spread {
                                    self.compile_args_array(args);
                                    self.emit(Op::CallSuperMethodArray(Rc::from(name.as_str())));
                                } else {
                                    for arg in args {
                                        if let CallArg::Expr(expr) = arg {
                                            self.compile_expr(expr);
                                        }
                                    }
                                    self.emit(Op::CallSuperMethod(
                                        Rc::from(name.as_str()),
                                        args.len() as u32,
                                    ));
                                }
                            }
                            MemberProp::Computed(key) => {
                                self.compile_expr(key);
                                if spread {
                                    self.compile_args_array(args);
                                    self.emit(Op::CallSuperIndexArray);
                                } else {
                                    for arg in args {
                                        if let CallArg::Expr(expr) = arg {
                                            self.compile_expr(expr);
                                        }
                                    }
                                    self.emit(Op::CallSuperIndex(args.len() as u32));
                                }
                            }
                        }
                        return;
                    }
                    match property {
                        MemberProp::Named(name) => {
                            self.compile_expr(object);
                            if spread {
                                self.compile_args_array(args);
                                self.emit(Op::CallMethodArray(Rc::from(name.as_str())));
                            } else {
                                for arg in args {
                                    if let CallArg::Expr(expr) = arg {
                                        self.compile_expr(expr);
                                    }
                                }
                                self.emit(Op::CallMethod(
                                    Rc::from(name.as_str()),
                                    args.len() as u32,
                                ));
                            }
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(object);
                            self.compile_expr(key);
                            if spread {
                                self.compile_args_array(args);
                                self.emit(Op::CallIndexArray);
                            } else {
                                for arg in args {
                                    if let CallArg::Expr(expr) = arg {
                                        self.compile_expr(expr);
                                    }
                                }
                                self.emit(Op::CallIndex(args.len() as u32));
                            }
                        }
                    }
                } else {
                    self.compile_expr(callee);
                    if spread {
                        self.compile_args_array(args);
                        self.emit(Op::CallArray);
                    } else {
                        for arg in args {
                            if let CallArg::Expr(expr) = arg {
                                self.compile_expr(expr);
                            }
                        }
                        self.emit(Op::Call(args.len() as u32));
                    }
                }
            }
            ExprKind::New { callee, args } => {
                self.compile_expr(callee);
                if Self::has_spread(args) {
                    self.compile_args_array(args);
                    self.emit(Op::ConstructArray);
                } else {
                    for arg in args {
                        if let CallArg::Expr(expr) = arg {
                            self.compile_expr(expr);
                        }
                    }
                    self.emit(Op::Construct(args.len() as u32));
                }
            }
            ExprKind::Member { object, property } => {
                if matches!(object.kind, ExprKind::Super) {
                    match property {
                        MemberProp::Named(name) => {
                            self.emit(Op::GetSuperProp(Rc::from(name.as_str())));
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(key);
                            self.emit(Op::GetSuperIndex);
                        }
                    }
                    return;
                }
                self.compile_expr(object);
                match property {
                    MemberProp::Named(name) => {
                        self.emit(Op::GetProp(Rc::from(name.as_str())));
                    }
                    MemberProp::Computed(key) => {
                        self.compile_expr(key);
                        self.emit(Op::GetIndex);
                    }
                }
            }
            ExprKind::Update { op, prefix, target } => {
                let delta = match op {
                    UpdateOp::Inc => 1.0,
                    UpdateOp::Dec => -1.0,
                };
                match target.as_ref() {
                    Expr {
                        kind: ExprKind::Ident(name),
                        ..
                    } => {
                        self.emit(Op::UpdateName {
                            name: Rc::from(name.as_str()),
                            delta,
                            prefix: *prefix,
                        });
                    }
                    Expr {
                        kind: ExprKind::Member { object, property },
                        ..
                    } => {
                        if matches!(object.kind, ExprKind::Super) {
                            self.compile_super_update(property, delta, *prefix);
                            return;
                        }
                        self.compile_expr(object);
                        match property {
                            MemberProp::Named(name) => {
                                self.emit(Op::UpdateProp {
                                    name: Rc::from(name.as_str()),
                                    delta,
                                    prefix: *prefix,
                                });
                            }
                            MemberProp::Computed(key) => {
                                self.compile_expr(key);
                                self.emit(Op::UpdateIndex {
                                    delta,
                                    prefix: *prefix,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            ExprKind::Sequence(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.compile_expr(item);
                    if index + 1 < items.len() {
                        self.emit(Op::Pop);
                    }
                }
            }
            ExprKind::Template { quasis, exprs, .. } => {
                self.emit_const_string(&quasis[0]);
                for (index, expr) in exprs.iter().enumerate() {
                    self.compile_expr(expr);
                    self.emit(Op::ToString);
                    self.emit(Op::Add);
                    if let Some(quasi) = quasis.get(index + 1) {
                        self.emit_const_string(quasi);
                        self.emit(Op::Add);
                    }
                }
            }
            ExprKind::TaggedTemplate {
                tag,
                quasis,
                raws,
                exprs,
            } => {
                let build_template = |this: &mut Self| {
                    this.emit(Op::NewArray(0));
                    for quasi in quasis {
                        this.emit_const_string(quasi);
                        this.emit(Op::ArrayAppend);
                    }
                    this.emit(Op::Dup);
                    this.emit(Op::NewArray(0));
                    for raw in raws {
                        this.emit_const_string(raw);
                        this.emit(Op::ArrayAppend);
                    }
                    this.emit(Op::SetProp(Rc::from("raw")));
                    this.emit(Op::Pop);
                };
                if let ExprKind::Member { object, property } = &tag.kind {
                    self.compile_expr(object);
                    self.emit(Op::Dup);
                    match property {
                        MemberProp::Named(name) => {
                            self.emit(Op::GetProp(Rc::from(name.as_str())));
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(key);
                            self.emit(Op::GetIndex);
                        }
                    }
                    self.emit(Op::Swap);
                    build_template(self);
                    for expr in exprs {
                        self.compile_expr(expr);
                    }
                    self.emit(Op::CallWithThis((1 + exprs.len()) as u32));
                } else {
                    self.compile_expr(tag);
                    build_template(self);
                    for expr in exprs {
                        self.compile_expr(expr);
                    }
                    self.emit(Op::Call((1 + exprs.len()) as u32));
                }
            }
            ExprKind::OptionalChain(inner) => {
                self.compile_optional_chain(inner);
            }
            ExprKind::OptionalMember { .. } | ExprKind::OptionalCall { .. } => {
                self.compile_optional_chain(expr);
            }
            ExprKind::Await(inner) => {
                self.compile_expr(inner);
                self.emit(Op::Await);
            }
            ExprKind::Yield(value) => {
                if let Some(value) = value {
                    self.compile_expr(value);
                } else {
                    self.emit(Op::Undefined);
                }
                self.emit(Op::Yield);
            }
            ExprKind::YieldStar(inner) => {
                if self.is_async {
                    self.compile_expr(inner);
                    self.emit(Op::GetAsyncIterator);
                    let loop_start = self.current_ip();
                    self.emit(Op::Dup);
                    self.emit(Op::CallMethod(Rc::from("next"), 0));
                    self.emit(Op::Await);
                    self.emit(Op::Dup);
                    self.emit(Op::GetProp(Rc::from("done")));
                    let body_jump = self.emit_jump(Op::JumpIfFalse);
                    self.emit(Op::GetProp(Rc::from("value")));
                    self.emit(Op::Swap);
                    self.emit(Op::Pop);
                    let end_jump = self.emit_jump(Op::Jump);
                    let body_ip = self.current_ip();
                    self.patch_jump(body_jump, body_ip);
                    self.emit(Op::Dup);
                    self.emit(Op::GetProp(Rc::from("value")));
                    self.emit(Op::Yield);
                    self.emit(Op::Pop);
                    self.emit(Op::Pop);
                    self.emit(Op::Jump(loop_start as u32));
                    let end_ip = self.current_ip();
                    self.patch_jump(end_jump, end_ip);
                } else {
                    self.compile_expr(inner);
                    self.emit(Op::GetIterator);
                    let loop_start = self.current_ip();
                    self.emit(Op::IteratorNext);
                    let done_jump = self.emit_jump(Op::JumpIfTrue);
                    self.emit(Op::Yield);
                    self.emit(Op::Pop);
                    self.emit(Op::Jump(loop_start as u32));
                    let done_ip = self.current_ip();
                    self.patch_jump(done_jump, done_ip);
                    self.emit(Op::Swap);
                    self.emit(Op::Pop);
                }
            }
            ExprKind::NewTarget => {
                self.emit(Op::GetName(Rc::from("\0newtarget")));
            }
            ExprKind::ImportMeta => {
                self.emit(Op::GetName(Rc::from("\0import_meta")));
            }
            ExprKind::DynamicImport(specifier) => {
                self.compile_expr(specifier);
                let importer = Rc::clone(&self.chunk.source_name);
                self.emit(Op::ImportDynamic(importer));
            }
            ExprKind::RegExp { pattern, flags } => {
                self.emit(Op::MakeRegExp(
                    Rc::from(pattern.as_str()),
                    Rc::from(flags.as_str()),
                ));
            }
        }
    }

    fn compile_this_call(&mut self, args: &[CallArg]) {
        if Self::has_spread(args) {
            self.compile_args_array(args);
            self.emit(Op::CallWithThisArray);
        } else {
            for arg in args {
                if let CallArg::Expr(expr) = arg {
                    self.compile_expr(expr);
                }
            }
            self.emit(Op::CallWithThis(args.len() as u32));
        }
    }

    fn compile_optional_chain(&mut self, expr: &Expr) {
        let mut cleanups = Vec::new();
        let mut end_jumps = Vec::new();
        self.compile_chain(expr, &mut cleanups);
        let normal_jump = self.emit_jump(Op::Jump);
        for (jump, pops) in cleanups {
            let cleanup_ip = self.current_ip();
            self.patch_jump(jump, cleanup_ip);
            for _ in 0..pops {
                self.emit(Op::Pop);
            }
            self.emit(Op::Undefined);
            end_jumps.push(self.emit_jump(Op::Jump));
        }
        let end_ip = self.current_ip();
        self.patch_jump(normal_jump, end_ip);
        for jump in end_jumps {
            self.patch_jump(jump, end_ip);
        }
    }

    fn compile_chain(&mut self, expr: &Expr, cleanups: &mut Vec<(usize, usize)>) {
        self.set_location(expr.span);
        match &expr.kind {
            ExprKind::OptionalMember { object, property } => {
                self.compile_chain(object, cleanups);
                let jump = self.emit_jump(Op::JumpIfNullishKeep);
                cleanups.push((jump, 1));
                match property {
                    MemberProp::Named(name) => {
                        self.emit(Op::GetProp(Rc::from(name.as_str())));
                    }
                    MemberProp::Computed(key) => {
                        self.compile_expr(key);
                        self.emit(Op::GetIndex);
                    }
                }
            }
            ExprKind::OptionalCall { callee, args } => match &callee.kind {
                ExprKind::Member { object, property } => {
                    self.compile_chain(object, cleanups);
                    self.emit(Op::Dup);
                    match property {
                        MemberProp::Named(name) => {
                            self.emit(Op::GetProp(Rc::from(name.as_str())));
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(key);
                            self.emit(Op::GetIndex);
                        }
                    }
                    let jump = self.emit_jump(Op::JumpIfNullishKeep);
                    cleanups.push((jump, 2));
                    self.emit(Op::Swap);
                    self.compile_this_call(args);
                }
                ExprKind::OptionalMember { object, property } => {
                    self.compile_chain(object, cleanups);
                    let first = self.emit_jump(Op::JumpIfNullishKeep);
                    cleanups.push((first, 1));
                    self.emit(Op::Dup);
                    match property {
                        MemberProp::Named(name) => {
                            self.emit(Op::GetProp(Rc::from(name.as_str())));
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(key);
                            self.emit(Op::GetIndex);
                        }
                    }
                    let second = self.emit_jump(Op::JumpIfNullishKeep);
                    cleanups.push((second, 2));
                    self.emit(Op::Swap);
                    self.compile_this_call(args);
                }
                _ => {
                    self.compile_chain(callee, cleanups);
                    let jump = self.emit_jump(Op::JumpIfNullishKeep);
                    cleanups.push((jump, 1));
                    if Self::has_spread(args) {
                        self.compile_args_array(args);
                        self.emit(Op::CallArray);
                    } else {
                        for arg in args {
                            if let CallArg::Expr(expr) = arg {
                                self.compile_expr(expr);
                            }
                        }
                        self.emit(Op::Call(args.len() as u32));
                    }
                }
            },
            ExprKind::Member { object, property } => {
                if matches!(object.kind, ExprKind::Super) {
                    self.compile_expr(expr);
                    return;
                }
                self.compile_chain(object, cleanups);
                match property {
                    MemberProp::Named(name) => {
                        self.emit(Op::GetProp(Rc::from(name.as_str())));
                    }
                    MemberProp::Computed(key) => {
                        self.compile_expr(key);
                        self.emit(Op::GetIndex);
                    }
                }
            }
            ExprKind::Call { callee, args } => {
                if let ExprKind::Member { object, property } = &callee.kind {
                    if matches!(object.kind, ExprKind::Super) {
                        self.compile_expr(expr);
                        return;
                    }
                    self.compile_chain(object, cleanups);
                    self.emit(Op::Dup);
                    match property {
                        MemberProp::Named(name) => {
                            self.emit(Op::GetProp(Rc::from(name.as_str())));
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(key);
                            self.emit(Op::GetIndex);
                        }
                    }
                    self.emit(Op::Swap);
                    self.compile_this_call(args);
                } else if let ExprKind::OptionalMember { object, property } = &callee.kind {
                    self.compile_chain(object, cleanups);
                    let jump = self.emit_jump(Op::JumpIfNullishKeep);
                    cleanups.push((jump, 1));
                    self.emit(Op::Dup);
                    match property {
                        MemberProp::Named(name) => {
                            self.emit(Op::GetProp(Rc::from(name.as_str())));
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(key);
                            self.emit(Op::GetIndex);
                        }
                    }
                    self.emit(Op::Swap);
                    self.compile_this_call(args);
                } else {
                    self.compile_chain(callee, cleanups);
                    if Self::has_spread(args) {
                        self.compile_args_array(args);
                        self.emit(Op::CallArray);
                    } else {
                        for arg in args {
                            if let CallArg::Expr(expr) = arg {
                                self.compile_expr(expr);
                            }
                        }
                        self.emit(Op::Call(args.len() as u32));
                    }
                }
            }
            _ => self.compile_expr(expr),
        }
    }

    fn compile_super_update(&mut self, property: &MemberProp, delta: f64, prefix: bool) {
        match property {
            MemberProp::Named(name) => {
                let name: Rc<str> = Rc::from(name.as_str());
                self.emit(Op::GetSuperProp(Rc::clone(&name)));
                self.emit(Op::Pos);
                if prefix {
                    let idx = self.add_constant(Value::Number(delta));
                    self.emit(Op::Const(idx));
                    self.emit(Op::Add);
                    self.emit(Op::Dup);
                    self.emit(Op::SetSuperProp(name));
                    self.emit(Op::Pop);
                } else {
                    self.emit(Op::Dup);
                    let idx = self.add_constant(Value::Number(delta));
                    self.emit(Op::Const(idx));
                    self.emit(Op::Add);
                    self.emit(Op::SetSuperProp(name));
                    self.emit(Op::Pop);
                }
            }
            MemberProp::Computed(key) => {
                self.compile_expr(key);
                self.emit(Op::Dup);
                self.emit(Op::GetSuperIndex);
                self.emit(Op::Pos);
                if prefix {
                    let idx = self.add_constant(Value::Number(delta));
                    self.emit(Op::Const(idx));
                    self.emit(Op::Add);
                    self.emit(Op::Dup);
                    self.emit(Op::Rotate3);
                    self.emit(Op::Swap);
                    self.emit(Op::SetSuperIndex);
                    self.emit(Op::Pop);
                } else {
                    self.emit(Op::Dup);
                    let idx = self.add_constant(Value::Number(delta));
                    self.emit(Op::Const(idx));
                    self.emit(Op::Add);
                    self.emit(Op::Rotate3);
                    self.emit(Op::Swap);
                    self.emit(Op::SetSuperIndex);
                    self.emit(Op::Pop);
                }
            }
        }
    }

    fn compile_assignment(&mut self, op: AssignOp, target: &AssignTarget, value: &Expr) {
        let binary = match op {
            AssignOp::Assign => None,
            AssignOp::AddAssign => Some(Op::Add),
            AssignOp::SubAssign => Some(Op::Sub),
            AssignOp::MulAssign => Some(Op::Mul),
            AssignOp::DivAssign => Some(Op::Div),
            AssignOp::ModAssign => Some(Op::Mod),
            AssignOp::PowAssign => Some(Op::Pow),
            AssignOp::BitAndAssign => Some(Op::BitAnd),
            AssignOp::BitOrAssign => Some(Op::BitOr),
            AssignOp::BitXorAssign => Some(Op::BitXor),
            AssignOp::ShlAssign => Some(Op::Shl),
            AssignOp::ShrAssign => Some(Op::Shr),
            AssignOp::UshrAssign => Some(Op::Ushr),
        };
        match target {
            AssignTarget::Pattern(pattern) => {
                self.compile_expr(value);
                self.emit(Op::Dup);
                self.bind_pattern(pattern);
            }
            AssignTarget::Expr(target_expr) => match &target_expr.kind {
                ExprKind::Ident(name) => {
                    let name: Rc<str> = Rc::from(name.as_str());
                    if let Some(binary) = binary {
                        self.emit(Op::GetName(Rc::clone(&name)));
                        self.compile_expr(value);
                        self.emit(binary);
                    } else {
                        self.compile_expr(value);
                    }
                    self.emit(Op::SetName(name));
                }
                ExprKind::Member { object, property } => {
                    if matches!(object.kind, ExprKind::Super) {
                        match property {
                            MemberProp::Named(name) => {
                                let name: Rc<str> = Rc::from(name.as_str());
                                if let Some(binary) = binary {
                                    self.emit(Op::GetSuperProp(Rc::clone(&name)));
                                    self.compile_expr(value);
                                    self.emit(binary);
                                } else {
                                    self.compile_expr(value);
                                }
                                self.emit(Op::SetSuperProp(name));
                            }
                            MemberProp::Computed(key) => {
                                self.compile_expr(key);
                                if let Some(binary) = binary {
                                    self.emit(Op::Dup);
                                    self.emit(Op::GetSuperIndex);
                                    self.compile_expr(value);
                                    self.emit(binary);
                                } else {
                                    self.compile_expr(value);
                                }
                                self.emit(Op::SetSuperIndex);
                            }
                        }
                        return;
                    }
                    match property {
                        MemberProp::Named(prop) => {
                            let prop: Rc<str> = Rc::from(prop.as_str());
                            self.compile_expr(object);
                            if let Some(binary) = binary {
                                self.emit(Op::Dup);
                                self.emit(Op::GetProp(Rc::clone(&prop)));
                                self.compile_expr(value);
                                self.emit(binary);
                            } else {
                                self.compile_expr(value);
                            }
                            self.emit(Op::SetProp(prop));
                        }
                        MemberProp::Computed(key) => {
                            self.compile_expr(object);
                            self.compile_expr(key);
                            if let Some(binary) = binary {
                                self.emit(Op::Dup2);
                                self.emit(Op::GetIndex);
                                self.compile_expr(value);
                                self.emit(binary);
                            } else {
                                self.compile_expr(value);
                            }
                            self.emit(Op::SetIndex);
                        }
                    }
                }
                _ => {}
            },
        }
    }
}
