//! Translated from catalog/pg_attrdef.c of the reference (see NOTICE).

use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, drop_object, record, record_on_single_relation,
};
use teseladb_rel_catalog::forms::{Form, PgAttrdef};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_attrdef as d;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, to_text};

use crate::rows::{add, column, erase, forms, new_oid, save};

/// Keeps the default of a column, or the expression it is generated with, and gives its identifier.
pub fn store_default(s: &mut Session, table: Oid, number: i16, expr: &Node) -> SqlResult<Oid> {
    let oid = new_oid::<PgAttrdef>(s)?;
    add(s, &PgAttrdef { oid, adrelid: table, adnum: number, adbin: to_text(expr) })?;
    let mut form = column(s, table, number)?;
    form.atthasdef = true;
    save(s, &form)?;
    let own = ObjectAddress::new(PgAttrdef::CATALOG, oid);
    // The expression of a generated column goes only with it.
    let how = if form.attgenerated != 0 { DependencyType::Internal } else { DependencyType::Auto };
    record(s, own, ObjectAddress::column(table, number), how)?;
    let normal = DependencyType::Normal;
    record_on_single_relation(s, own, expr, table, normal, normal, false)?;
    Ok(oid)
}

/// The identifier of the default of a column, if it has one.
pub fn default_of(s: &mut Session, table: Oid, number: i16) -> SqlResult<Option<Oid>> {
    let found = forms::<PgAttrdef>(s, &[(d::ADRELID, table.into()), (d::ADNUM, number.into())])?;
    Ok(found.first().map(|f| f.oid))
}

/// Takes the default of a column out, with what depends on it when `how` says so. Without one it is an error of the server
/// if `needed`.
pub fn remove_default(
    s: &mut Session,
    table: Oid,
    number: i16,
    how: Deletion,
    needed: bool,
) -> SqlResult<()> {
    match default_of(s, table, number)? {
        Some(oid) => drop_object(s, ObjectAddress::new(PgAttrdef::CATALOG, oid), how),
        None if needed => Err(SqlError::internal(format!(
            "could not find attrdef tuple for relation {table} attnum {number}"
        ))),
        None => Ok(()),
    }
}

/// Takes a default out of its catalog, and tells its column.
pub fn drop_default(s: &mut Session, oid: Oid) -> SqlResult<()> {
    let found = forms::<PgAttrdef>(s, &[(d::OID, oid.into())])?;
    let Some(default) = found.first() else {
        return Err(SqlError::internal(format!("could not find tuple for attrdef {oid}")));
    };
    s.txn().lock_table(s, default.adrelid, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    erase(s, PgAttrdef::CATALOG, &[(d::OID, oid.into())])?;
    let mut form = column(s, default.adrelid, default.adnum)?;
    form.atthasdef = false;
    save(s, &form)
}
