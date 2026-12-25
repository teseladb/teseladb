//! What every crate of the relational layer shares (027 FR-007): the values, the errors, the rows, the table of functions
//! and the session with its services. No I/O, no clock and no state outside the session.
#![forbid(unsafe_code)]

pub mod array;
pub mod bytes;
pub mod catalog_data;
pub mod collate;
pub mod columns;
pub mod commands;
pub mod datum;
pub mod enums;
pub mod error;
pub mod extended_stats;
pub mod extension;
pub mod fmgr;
pub mod foreign_sample;
pub mod guc;
pub mod index_method;
pub mod index_support;
pub mod large_object;
pub mod levenshtein;
pub mod plans;
pub mod pushed;
pub mod quote;
pub mod record;
pub mod relation;
pub mod remote;
pub mod result_type;
pub mod row;
pub mod security;
pub mod server_file;
pub mod services;
pub mod session;
pub mod sites;
pub mod subscript;
pub mod table_use;
pub mod trigger;
pub mod usage;
pub mod window;
pub mod without_overlaps;

pub use catalog_data::{functions, ids, ids::CacheId, states};
pub use datum::{Datum, Oid};
pub use error::{Severity, SqlError, SqlResult, SqlState};
pub use extension::{Extension, Libraries, Setting, SettingKind};
pub use fmgr::{FnCall, FnInfo, FnState, FnTable, PgFn};
pub use guc::GucStore;
pub use relation::{Relation, TypeInfo};
pub use row::{Attribute, Row, TupleDesc};
pub use services::{Catalog, Env, Spi, Store, Txn};
pub use session::{Services, Session};
pub use teseladb_columns::hash_table::{HashMap, HashSet};
