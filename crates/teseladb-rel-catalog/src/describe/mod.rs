//! What describes the objects of the catalogs to a person or to another program (031 FR-010).

pub(crate) mod functions;
mod identity;
mod kinds;
pub mod regtypes;
mod text;
mod visible;

use teseladb_rel_core::PgFn;

pub use identity::{Identity, identity, identity_text};
pub use kinds::{attrdef_column, large_object_exists, object_type, relation_description};
pub use text::description;

/// The functions of SQL of this module, by `prosrc`.
pub fn functions() -> Vec<(&'static str, PgFn)> {
    [functions::functions(), regtypes::functions(), &visible::functions()].concat()
}

#[cfg(test)]
mod tests;
