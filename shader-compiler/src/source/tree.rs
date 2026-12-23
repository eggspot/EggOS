//! A source as its parser leaves it: names are only names yet.

use super::Place;
use super::types::Scalar;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;

pub(crate) type Name = Rc<str>;

#[derive(Debug, Clone)]
pub(crate) struct Expression {
    pub place: Place,
    pub kind: ExpressionKind,
}

#[derive(Debug, Clone)]
pub(crate) enum ExpressionKind {
    Integer {
        bits: u64,
        of: Scalar,
    },
    Float {
        value: f64,
        of: Scalar,
    },
    Truth(bool),
    Text(Name),
    Name(Name),
    Unary(&'static str, Box<Expression>),
    /// `++` or `--` after its operand.
    After(&'static str, Box<Expression>),
    Binary(&'static str, Box<Expression>, Box<Expression>),
    /// An assignment, with the operation done first when there is one.
    Assign(Option<&'static str>, Box<Expression>, Box<Expression>),
    Choose(Box<[Expression; 3]>),
    Sequence(Vec<Expression>),
    Call(Name, Vec<Expression>),
    Construct(Box<TypeSyntax>, Vec<Expression>),
    Method(Box<Expression>, Name, Vec<Expression>),
    Member(Box<Expression>, Name),
    Index(Box<Expression>, Box<Expression>),
    Cast(Box<TypeSyntax>, Box<Expression>),
    List(Vec<Expression>),
}

#[derive(Debug, Clone)]
pub(crate) enum TypeArgument {
    Type(TypeSyntax),
    Number(Expression),
}

#[derive(Debug, Clone)]
pub(crate) enum TypeName {
    Named(Name),
    Struct(Rc<StructSyntax>),
}

/// The lengths of an array's dimensions, the outer one first; `None` for one left open.
pub(crate) type Dimensions = Vec<Option<Expression>>;

#[derive(Debug, Clone)]
pub(crate) struct TypeSyntax {
    pub place: Place,
    pub name: TypeName,
    pub arguments: Vec<TypeArgument>,
    pub dimensions: Dimensions,
}

/// The words before a declaration's type, and what `layout` says.
#[derive(Debug, Clone, Default)]
pub(crate) struct Qualifiers {
    pub words: Vec<Name>,
    pub layout: Vec<(Name, Option<Expression>)>,
    /// The types a `subroutine(...)` function belongs to.
    pub subroutines: Vec<Name>,
}

impl Qualifiers {
    pub fn has(&self, word: &str) -> bool {
        self.words.iter().any(|found| &**found == word)
    }
}

/// `: NAME3`, with the number apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Semantic {
    pub name: Name,
    pub index: u32,
}

/// `: register(t3, space1)` or `: packoffset(c2.y)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Register {
    pub letter: u8,
    pub number: u32,
    pub component: u32,
    pub space: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct Declarator {
    pub place: Place,
    pub name: Name,
    pub dimensions: Dimensions,
    pub semantic: Option<Semantic>,
    pub register: Option<Register>,
    pub offset: Option<Register>,
    pub value: Option<Expression>,
}

#[derive(Debug, Clone)]
pub(crate) struct Declaration {
    pub place: Place,
    pub qualifiers: Rc<Qualifiers>,
    pub of: TypeSyntax,
    pub names: Vec<Declarator>,
}

#[derive(Debug)]
pub(crate) struct StructSyntax {
    pub place: Place,
    pub name: Name,
    pub parents: Vec<Name>,
    pub members: Vec<Declaration>,
    pub methods: Vec<Rc<FunctionSyntax>>,
}

/// A buffer's or an interface's block.
#[derive(Debug)]
pub(crate) struct BlockSyntax {
    pub place: Place,
    pub qualifiers: Rc<Qualifiers>,
    pub name: Name,
    pub members: Vec<Declaration>,
    /// The name its members are reached through, if not their own.
    pub instance: Option<Declarator>,
    pub register: Option<Register>,
}

#[derive(Debug, Clone)]
pub(crate) struct Attribute {
    pub name: Name,
    pub arguments: Vec<Expression>,
}

#[derive(Debug, Clone)]
pub(crate) struct Parameter {
    pub qualifiers: Rc<Qualifiers>,
    pub of: TypeSyntax,
    pub declarator: Declarator,
}

#[derive(Debug)]
pub(crate) struct FunctionSyntax {
    pub place: Place,
    pub qualifiers: Rc<Qualifiers>,
    pub attributes: Vec<Attribute>,
    pub result: TypeSyntax,
    pub semantic: Option<Semantic>,
    pub name: Name,
    pub parameters: Vec<Parameter>,
    pub body: Option<Vec<Statement>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Statement {
    pub place: Place,
    pub kind: StatementKind,
}

#[derive(Debug, Clone)]
pub(crate) enum StatementKind {
    Block(Vec<Statement>),
    Declare(Declaration),
    Alias(TypeSyntax, Declarator),
    Express(Expression),
    If(Expression, Box<Statement>, Option<Box<Statement>>),
    /// A loop: what comes first, the condition with the declaration in it, what is done after
    /// each round, and the body.
    For(Box<Loop>),
    DoWhile(Box<Statement>, Expression),
    Switch(Expression, Vec<Statement>),
    /// `case` with its value, or `default`.
    Case(Option<Expression>),
    Return(Option<Expression>),
    Break,
    Continue,
    Discard,
}

#[derive(Debug, Clone)]
pub(crate) struct Loop {
    pub first: Option<Statement>,
    pub condition: Option<Statement>,
    pub after: Option<Expression>,
    pub body: Statement,
}

#[derive(Debug, Clone)]
pub(crate) enum Item {
    Function(Rc<FunctionSyntax>),
    Declare(Declaration),
    Alias(TypeSyntax, Declarator),
    Block(Rc<BlockSyntax>),
    /// Qualifiers for the whole shader, or for the variables named after them.
    Qualify(Place, Rc<Qualifiers>, Vec<Name>),
    /// From here on matrices lie by rows, or by columns.
    MatrixOrder {
        by_rows: bool,
    },
}
