//! The functions of the scalar types the tests of this crate call and other crates have.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{FnTable, Oid, Session, SqlResult};

fn type_name(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let Some(info) = s.catalog().type_info(s, oid)? else { return Ok("???".into()) };
    if info.element.is_valid() && info.row.char(t::TYPCATEGORY)? == b'A' {
        return Ok(format!("{}[]", type_name(s, info.element)?));
    }
    Ok(match oid {
        t::INT2OID => "smallint".into(),
        t::INT4OID => "integer".into(),
        t::INT8OID => "bigint".into(),
        t::FLOAT8OID => "double precision".into(),
        t::BOOLOID => "boolean".into(),
        t::VARCHAROID => "character varying".into(),
        t::BPCHAROID => "character".into(),
        t::TIMESTAMPOID => "timestamp without time zone".into(),
        t::TIMESTAMPTZOID => "timestamp with time zone".into(),
        _ => info.row.str(t::TYPNAME)?.to_owned(),
    })
}

pub fn register(table: &mut FnTable) {
    table.add(&[("format_type", |s, c| Ok(Some(type_name(s, c.arg_oid(0)?)?.into())))]);
}
