//! Abstract syntax tree for the supported JavaScript subset.

use crate::lexer::Span;

/// Declaration kind for variable declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
}

/// A statement together with its source span.
#[derive(Debug, Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

/// A parsed ES module: executable body plus static import/export metadata.
#[derive(Debug, Clone, Default)]
pub struct Module {
    /// Module body statements (import/export declarations are desugared).
    pub body: Vec<Stmt>,
    /// Static imports grouped by source specifier.
    pub imports: Vec<ModuleImport>,
    /// Named/default exports mapping exported name to local binding.
    pub exports: Vec<ModuleExport>,
    /// `export * from "..."` declarations.
    pub export_all: Vec<ModuleExportAll>,
}

/// Static import declaration.
#[derive(Debug, Clone)]
pub struct ModuleImport {
    pub source: String,
    pub bindings: Vec<ImportBinding>,
}

/// One imported binding.
#[derive(Debug, Clone)]
pub struct ImportBinding {
    pub local: String,
    pub imported: ImportedBinding,
}

/// What an import binding refers to in the dependency module.
#[derive(Debug, Clone)]
pub enum ImportedBinding {
    Named(String),
    Default,
    Namespace,
}

/// Named export mapping.
#[derive(Debug, Clone)]
pub struct ModuleExport {
    pub exported: String,
    pub local: String,
}

/// `export * from "..."` declaration.
#[derive(Debug, Clone)]
pub struct ModuleExportAll {
    pub source: String,
}

/// A statement kind.
#[derive(Debug, Clone)]
pub enum StmtKind {
    VarDecl {
        kind: VarKind,
        decls: Vec<VarDeclarator>,
    },
    FunctionDecl {
        name: String,
        params: Vec<Param>,
        body: Vec<Stmt>,
        is_async: bool,
        is_generator: bool,
    },
    ClassDecl {
        name: String,
        super_class: Option<Box<Expr>>,
        body: Vec<ClassMember>,
    },
    Return(Option<Expr>),
    If {
        cond: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    While {
        cond: Expr,
        body: Box<Stmt>,
    },
    DoWhile {
        body: Box<Stmt>,
        cond: Expr,
    },
    For {
        init: Option<ForInit>,
        cond: Option<Expr>,
        update: Option<Expr>,
        body: Box<Stmt>,
    },
    ForOf {
        kind: Option<VarKind>,
        left: Pattern,
        right: Expr,
        body: Box<Stmt>,
        is_await: bool,
    },
    ForIn {
        kind: Option<VarKind>,
        left: Pattern,
        right: Expr,
        body: Box<Stmt>,
    },
    Block(Vec<Stmt>),
    Break(Option<String>),
    Continue(Option<String>),
    Throw(Expr),
    Try {
        body: Box<Stmt>,
        catch: Option<CatchClause>,
        finally: Option<Box<Stmt>>,
    },
    Switch {
        discriminant: Expr,
        cases: Vec<SwitchCase>,
    },
    Labeled {
        label: String,
        body: Box<Stmt>,
    },
    Expr(Expr),
    Empty,
}

/// A `catch` clause.
#[derive(Debug, Clone)]
pub struct CatchClause {
    pub param: Option<Pattern>,
    pub body: Box<Stmt>,
}

/// A single `switch` case (or `default` when `test` is `None`).
#[derive(Debug, Clone)]
pub struct SwitchCase {
    pub test: Option<Expr>,
    pub body: Vec<Stmt>,
}

/// A variable declarator with a binding pattern and optional initialiser.
#[derive(Debug, Clone)]
pub struct VarDeclarator {
    pub pattern: Pattern,
    pub init: Option<Expr>,
}

/// Initialiser clause of a C-style `for` loop.
#[derive(Debug, Clone)]
pub enum ForInit {
    VarDecl {
        kind: VarKind,
        decls: Vec<VarDeclarator>,
    },
    Expr(Expr),
}

/// Arrow function body.
#[derive(Debug, Clone)]
pub enum ArrowBody {
    Expr(Box<Expr>),
    Block(Vec<Stmt>),
}

/// Assignment target leaf for binding patterns.
#[derive(Debug, Clone)]
pub enum PatternTarget {
    Name(String),
    Member { object: Expr, property: MemberProp },
}

/// Binding/destructuring pattern.
#[derive(Debug, Clone)]
pub enum Pattern {
    Target(PatternTarget),
    Array(Vec<ArrayPatternElement>),
    Object {
        properties: Vec<ObjectPatternProperty>,
        rest: Option<Box<Pattern>>,
    },
}

impl Pattern {
    pub fn simple_name(&self) -> Option<&str> {
        match self {
            Self::Target(PatternTarget::Name(name)) => Some(name),
            _ => None,
        }
    }
}

/// One element of an array destructuring pattern.
#[derive(Debug, Clone)]
pub struct ArrayPatternElement {
    /// `None` for an elision/hole.
    pub pattern: Option<Pattern>,
    pub default: Option<Expr>,
    pub rest: bool,
}

/// One property of an object destructuring pattern.
#[derive(Debug, Clone)]
pub struct ObjectPatternProperty {
    pub key: PatternKey,
    pub pattern: Pattern,
    pub default: Option<Expr>,
}

/// Key in a destructuring pattern.
#[derive(Debug, Clone)]
pub enum PatternKey {
    Named(String),
    Computed(Expr),
}

/// A function/arrow parameter.
#[derive(Debug, Clone)]
pub struct Param {
    pub pattern: Pattern,
    pub default: Option<Expr>,
    pub rest: bool,
}

/// Key of an object literal or class member.
#[derive(Debug, Clone)]
pub enum PropKey {
    Named(String),
    Computed(Expr),
}

/// Kinds of object literal properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectPropKind {
    Init,
    Method,
    Get,
    Set,
    Spread,
}

/// One object literal property.
#[derive(Debug, Clone)]
pub struct ObjectProperty {
    pub key: PropKey,
    pub kind: ObjectPropKind,
    pub value: Expr,
    pub span: Span,
}

/// Kinds of class members.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassMemberKind {
    Method,
    Get,
    Set,
    Field,
    StaticBlock,
}

/// A class method/getter/setter or public field.
#[derive(Debug, Clone)]
pub struct ClassMember {
    pub kind: ClassMemberKind,
    pub is_static: bool,
    pub key: PropKey,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
    pub init: Option<Expr>,
    pub is_async: bool,
    pub is_generator: bool,
    pub span: Span,
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Pos,
    Not,
    TypeOf,
    BitNot,
    Void,
    Delete,
}

/// Binary (non-short-circuiting) operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
    Eq,
    Neq,
    StrictEq,
    StrictNeq,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    InstanceOf,
}

/// Short-circuiting logical operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
    Nullish,
}

/// Assignment operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    PowAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    ShlAssign,
    ShrAssign,
    UshrAssign,
}

/// Increment/decrement operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    Inc,
    Dec,
}

/// Member access flavour.
#[derive(Debug, Clone)]
pub enum MemberProp {
    Named(String),
    Computed(Box<Expr>),
}

/// An expression together with its source span.
#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

/// An expression kind.
#[derive(Debug, Clone)]
pub enum ExprKind {
    Number(f64),
    BigInt(i128),
    String(String),
    Bool(bool),
    Null,
    This,
    Super,
    Ident(String),
    Array(Vec<ArrayElement>),
    Object(Vec<ObjectProperty>),
    Function {
        name: Option<String>,
        params: Vec<Param>,
        body: Vec<Stmt>,
        is_async: bool,
        is_generator: bool,
    },
    Arrow {
        params: Vec<Param>,
        body: ArrowBody,
        is_async: bool,
    },
    Await(Box<Expr>),
    Yield(Option<Box<Expr>>),
    YieldStar(Box<Expr>),
    NewTarget,
    Class {
        name: Option<String>,
        super_class: Option<Box<Expr>>,
        body: Vec<ClassMember>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Logical {
        op: LogicalOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Assign {
        op: AssignOp,
        target: AssignTarget,
        value: Box<Expr>,
    },
    Conditional {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
    },
    New {
        callee: Box<Expr>,
        args: Vec<CallArg>,
    },
    Member {
        object: Box<Expr>,
        property: MemberProp,
    },
    OptionalMember {
        object: Box<Expr>,
        property: MemberProp,
    },
    OptionalCall {
        callee: Box<Expr>,
        args: Vec<CallArg>,
    },
    Update {
        op: UpdateOp,
        prefix: bool,
        target: Box<Expr>,
    },
    Sequence(Vec<Expr>),
    ImportMeta,
    DynamicImport(Box<Expr>),
    Template {
        quasis: Vec<String>,
        raws: Vec<String>,
        exprs: Vec<Expr>,
    },
    TaggedTemplate {
        tag: Box<Expr>,
        quasis: Vec<String>,
        raws: Vec<String>,
        exprs: Vec<Expr>,
    },
    OptionalChain(Box<Expr>),
    RegExp {
        pattern: String,
        flags: String,
    },
}

/// Array literal element (plain or spread).
#[derive(Debug, Clone)]
pub enum ArrayElement {
    Expr(Expr),
    Spread(Expr),
    Hole,
}

/// Call/new argument (plain or spread).
#[derive(Debug, Clone)]
pub enum CallArg {
    Expr(Expr),
    Spread(Expr),
}

/// Assignment target: a simple expression or a destructuring pattern.
#[derive(Debug, Clone)]
pub enum AssignTarget {
    Expr(Box<Expr>),
    Pattern(Box<Pattern>),
}
