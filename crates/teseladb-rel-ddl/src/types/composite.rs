//! Translated from `DefineCompositeType` of commands/typecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::forms::{Form, PgType};
use teseladb_rel_catalog::lsyscache::get_rel_type_id;
use teseladb_rel_catalog::namespace::check_creation_namespace;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::RELKIND_COMPOSITE_TYPE;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{CompositeTypeStmt, CreateStmt};

use super::free_name;
use crate::table::define_relation;

/// `CREATE TYPE … AS (…)`: a relation that keeps no rows, and its type.
pub fn create_composite(s: &mut Session, stmt: &CompositeTypeStmt) -> SqlResult<ObjectAddress> {
    let mut name = stmt.typevar.clone().ok_or_else(|| SqlError::internal("a type has no name"))?;
    let (schema, _) = check_creation_namespace(s, &mut name, 0)?;
    // The error of a name that is taken speaks of a type, not of a relation.
    free_name(s, name.relname.as_deref().unwrap_or_default(), schema)?;
    let create = CreateStmt {
        relation: Some(name),
        table_elts: stmt.coldeflist.clone(),
        ..CreateStmt::default()
    };
    let relation = define_relation(s, &create, RELKIND_COMPOSITE_TYPE, Oid::INVALID, "")?;
    Ok(ObjectAddress::new(PgType::CATALOG, get_rel_type_id(s, relation)?))
}
