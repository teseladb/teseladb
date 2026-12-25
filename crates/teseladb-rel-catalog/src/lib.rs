//! The catalogs of the relational layer and what is read from them (031): the rows, the relations and the types, the
//! names, the privileges and the dependencies.
#![forbid(unsafe_code)]

pub mod access_method;
pub mod acl;
pub mod bootstrap;
pub mod coercion;
pub mod dependency;
pub mod describe;
pub mod events;
pub mod foreign;
pub mod forms;
pub mod inherit;
pub mod known;
pub mod lease;
pub mod lock;
pub mod lsyscache;
pub mod namespace;
pub mod object;
pub mod oid_alloc;
pub mod publication;
pub mod relcache;
pub mod syscache;
pub mod system_views;
#[cfg(test)]
mod testing;
pub mod typcache;

pub use syscache::{RelCatalog, increment, is_system_class};

/// The version of the rows of the catalogs, which goes up when they change in a way that another version of the server
/// would misread: a backup says it, and a server restores only those of its own (039 FR-006).
pub const CATALOG_VERSION: u32 = 1;

/// Adds the functions of SQL of this crate.
pub fn register(table: &mut teseladb_rel_core::FnTable) {
    table.add(&acl::functions());
    table.add(&describe::functions());
    table.add(publication::FUNCTIONS);
}
