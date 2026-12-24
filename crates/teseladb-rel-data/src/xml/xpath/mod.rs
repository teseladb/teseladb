//! The paths over the nodes of a document, by XPath 1.0.

mod eval;
mod functions;
mod nodes;
mod number;
mod parse;
mod simple;

pub(super) use eval::{Paths, Value};
pub(super) use nodes::Item;
pub(super) use number::to_text as number_text;
pub(super) use parse::compile;

/// The relations between a node and others that a step can follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Axis {
    Ancestor,
    AncestorOrSelf,
    Attribute,
    Child,
    Descendant,
    DescendantOrSelf,
    Following,
    FollowingSibling,
    Namespace,
    Parent,
    Preceding,
    PrecedingSibling,
    Own,
}

/// Which nodes of an axis are taken.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Test {
    /// `*`, with the prefix of a namespace or without it.
    All(Option<String>),
    Name(Option<String>, String),
    /// `node()`
    Node,
    Text,
    Comment,
    /// `processing-instruction()`, with a name or without it.
    Instruction(Option<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Step {
    pub axis: Axis,
    pub test: Test,
    pub filters: Vec<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Or,
    And,
    Equal,
    Unequal,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Union,
}

/// Where a path starts.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Start {
    Root,
    /// The node the expression is evaluated for.
    Here,
    Of(Box<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Expr {
    Number(f64),
    Text(String),
    /// Its prefix. No variable is ever defined.
    Variable(Option<String>),
    Call {
        prefix: Option<String>,
        name: String,
        args: Vec<Expr>,
    },
    /// The signs before a value; `true` if they change its sign.
    Sign(bool, Box<Expr>),
    /// Operators of the same precedence, from left to right.
    Chain(Box<Expr>, Vec<(Op, Expr)>),
    /// `(…)[…]`
    Filter(Box<Expr>, Vec<Expr>),
    Path(Start, Vec<Step>),
}

/// The errors an expression can have, with the texts of the reference.
pub(super) mod errors {
    pub const UNFINISHED: &str = "Unfinished literal";
    pub const LITERAL: &str = "Start of literal\nInvalid expression";
    pub const UNFINISHED_IN_STEP: &str = "Unfinished literal\nInvalid expression";
    pub const DOLLAR: &str = "Expected $ for variable reference";
    pub const VARIABLE: &str = "Undefined variable";
    pub const PREDICATE: &str = "Invalid predicate";
    pub const EXPRESSION: &str = "Invalid expression";
    pub const UNCLOSED: &str = "Missing closing curly brace";
    pub const FUNCTION: &str = "Unregistered function";
    pub const TYPE: &str = "Invalid type";
    pub const ARITY: &str = "Invalid number of arguments";
    pub const SIZE: &str = "Invalid context size";
    pub const POSITION: &str = "Invalid context position";
    pub const PREFIX: &str = "Undefined namespace prefix";
    pub const DEEP: &str = "Recursion limit exceeded";
    /// The reference says nothing of a function or a variable with a prefix nobody declared.
    pub const NOTHING: &str = "";
}

/// Why an expression is wrong or cannot be evaluated.
pub(super) type Done<T> = Result<T, &'static str>;
