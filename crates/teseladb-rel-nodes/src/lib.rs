//! The trees of the relational layer (027 FR-009, D-249). `generated` comes from `scripts/gen-rel-nodes.py`; here are the
//! nodes that hold values, the set of integers, the visitors and the text form.
#![forbid(unsafe_code)]

mod bitmapset;
pub mod definitions;
pub mod exchange;
pub mod explain;
pub mod file_rows;
pub mod foreign_import;
mod generated;
pub mod hooks;
pub mod instrument;
pub mod kept;
mod location;
pub mod partition;
pub mod pipeline;
mod support;
pub mod typing;
mod value;

pub use bitmapset::Bitmapset;
pub use generated::enums::*;
pub use generated::structs::*;
pub use location::{expr_location, list_location};
pub use support::{
    Flow, ReadError, Reader, Text, TextEnum, Visit, Visitor, VisitorMut, Writer, from_text,
    to_text, to_text_with_locations,
};
pub use value::{A_Const, Const};

impl Node {
    /// A name or a text.
    pub fn string(text: impl Into<String>) -> Node {
        Node::String(text.into())
    }

    /// The text of a `String`, or `None` for any other node.
    pub fn as_string(&self) -> Option<&str> {
        match self {
            Node::String(s) => Some(s),
            _ => None,
        }
    }
}
