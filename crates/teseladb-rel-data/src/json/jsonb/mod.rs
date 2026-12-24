//! `jsonb`: a document taken apart when it is read, with the keys of each object sorted and without repeated ones.

mod build;
mod compare;
mod container;
mod convert;
mod edit;
mod fns;
mod parts;
mod subscript;
mod text;

pub use build::{Builder, Tree};
pub use compare::{compare, contains, equal_items, hash_item};
pub use container::{Container, Item, Token, Walk, key_order};
pub use convert::{datum, typed};
pub use edit::{get_element, set_element};
pub use text::{from_text, pretty, to_text, type_name, unquote};

use teseladb_rel_core::FnTable;

/// Adds the functions of `jsonb`.
pub(super) fn register(table: &mut FnTable) {
    fns::register(table);
    parts::register(table);
    edit::register(table);
    subscript::register(table);
}
