//! The objects of the catalogs, whatever their kind.

pub mod address;
mod names;
mod ownership;
pub mod properties;
pub(crate) mod written;

use teseladb_rel_core::Oid;

pub use address::{Found, Search, object_address};
pub use names::oid_by_name;
pub use ownership::{check_ownership, object_namespace, relation_exists};
pub use properties::{ObjectProperty, property};

/// An object, or a part of one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectAddress {
    /// The catalog.
    pub catalog: Oid,
    /// The identifier of its row.
    pub object: Oid,
    /// The column of a relation, or 0 for the whole object.
    pub sub: i32,
}

impl ObjectAddress {
    /// A whole object.
    pub fn new(catalog: Oid, object: Oid) -> ObjectAddress {
        ObjectAddress { catalog, object, sub: 0 }
    }

    /// A column of a relation.
    pub fn column(relation: Oid, number: i16) -> ObjectAddress {
        let catalog = teseladb_rel_core::ids::pg_class::RELATION_RELATION_ID;
        ObjectAddress { catalog, object: relation, sub: number.into() }
    }
}

#[cfg(test)]
mod tests;
