//! The bundled extensions (038): each one has its scripts and its functions here, and `EXTENSIONS` is what the server offers.
#![forbid(unsafe_code)]

pub mod btree_gin;
pub mod btree_gist;
pub mod citext;
mod condition;
pub mod cube;
pub mod earthdistance;
pub mod foreign_db;
pub mod foreign_file;
pub mod fuzzystrmatch;
pub mod hstore;
pub mod intarray;
pub mod ltree;
pub mod pg_trgm;
pub mod pgcrypto;
mod signature;
pub mod stat_statements;
mod support;
pub mod tablefunc;
pub mod unaccent;
pub mod uuid_ossp;
pub mod vector;

use teseladb_rel_core::extension::SettingChecks;
use teseladb_rel_core::{Extension, Session};

/// Every extension of the server.
pub static EXTENSIONS: &[&Extension] = &[
    &btree_gin::EXTENSION,
    &btree_gist::EXTENSION,
    &citext::EXTENSION,
    &cube::EXTENSION,
    &earthdistance::EXTENSION,
    &foreign_db::EXTENSION,
    &foreign_file::EXTENSION,
    &fuzzystrmatch::EXTENSION,
    &hstore::EXTENSION,
    &intarray::EXTENSION,
    &ltree::EXTENSION,
    &pg_trgm::EXTENSION,
    &pgcrypto::EXTENSION,
    &stat_statements::EXTENSION,
    &tablefunc::EXTENSION,
    &teseladb_rel_search::EXTENSION,
    &unaccent::EXTENSION,
    &uuid_ossp::EXTENSION,
    &vector::EXTENSION,
];

/// Leaves in a session the checks of the variables of the extensions.
pub fn prepare(s: &mut Session) {
    s.slot::<SettingChecks>().0.extend(vector::CHECKS);
    foreign_db::prepare(s);
    foreign_file::prepare(s);
}
