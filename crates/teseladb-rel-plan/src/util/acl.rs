//! What a role can read. The rules are of the functions of `utils/adt/acl.c`, which another crate has: they are called here
//! as a client would.

use teseladb_rel_core::ids::{CacheId, pg_authid};
use teseladb_rel_core::{Datum, Oid, Session, SqlResult, functions};

fn is_superuser(s: &mut Session, role: Oid) -> SqlResult<bool> {
    match s.lookup(CacheId::Authoid, &[role.into()])? {
        Some(row) => row.bool(pg_authid::ROLSUPER),
        None => Ok(false),
    }
}

fn granted(s: &mut Session, function: Oid, args: &[Option<Datum>]) -> SqlResult<bool> {
    match s.call(function, Oid::INVALID, args)? {
        Some(granted) => granted.as_bool(),
        None => Ok(false),
    }
}

/// Whether a role can read every column of a relation.
pub fn can_select(s: &mut Session, relation: Oid, role: Oid) -> SqlResult<bool> {
    if is_superuser(s, role)? {
        return Ok(true);
    }
    let args = [Some(role.into()), Some(relation.into()), Some(Datum::text("SELECT"))];
    granted(s, functions::F_HAS_TABLE_PRIVILEGE_OID_OID_TEXT, &args)
}

/// Whether a role can read a column of a relation; every column when it is 0.
pub fn can_select_column(s: &mut Session, relation: Oid, attno: i16, role: Oid) -> SqlResult<bool> {
    if attno != 0 {
        let args = [
            Some(role.into()),
            Some(relation.into()),
            Some(Datum::Int2(attno)),
            Some(Datum::text("SELECT")),
        ];
        return granted(s, functions::F_HAS_COLUMN_PRIVILEGE_OID_OID_INT2_TEXT, &args);
    }
    let columns = s.relation(relation)?.desc.clone();
    for (i, column) in columns.attributes.iter().enumerate() {
        if !column.dropped && !can_select_column(s, relation, i as i16 + 1, role)? {
            return Ok(false);
        }
    }
    // Of a table without columns nothing is given.
    Ok(columns.attributes.iter().any(|column| !column.dropped))
}
