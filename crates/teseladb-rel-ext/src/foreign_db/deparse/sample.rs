//! The statements of `ANALYZE`.

use teseladb_rel_core::quote::quote_literal;
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult};

use super::super::options::Sampling;
use super::table::{column_name, relation_name};

/// `BLCKSZ`, of this side.
const BLOCK: u32 = 8192;

/// `deparseAnalyzeSizeSql`: how many blocks a table has there. One that is begun counts, as in a server that has whole blocks
/// all of them are.
pub fn size_of(s: &mut Session, table: &Relation) -> SqlResult<String> {
    let name = quote_literal(&relation_name(s, table)?);
    let size = format!("pg_catalog.pg_relation_size({name}::pg_catalog.regclass)");
    Ok(format!("SELECT ({size} + {}) / {BLOCK}", BLOCK - 1))
}

/// `deparseAnalyzeInfoSql`: what the catalog there says of a table.
pub fn info_of(s: &mut Session, table: &Relation) -> SqlResult<String> {
    let name = quote_literal(&relation_name(s, table)?);
    let columns = "relpages, reltuples, relkind, relhassubclass";
    Ok(format!("SELECT {columns} FROM pg_catalog.pg_class WHERE oid = {name}::pg_catalog.regclass"))
}

/// `deparseAnalyzeSql`: some rows of a table, and the numbers of the columns that come.
pub fn rows_of(
    s: &mut Session,
    table: &Relation,
    sampling: Sampling,
    part: f64,
) -> SqlResult<(String, Vec<i32>)> {
    let (mut names, mut retrieved) = (Vec::new(), Vec::new());
    for (number, column) in (1i16..).zip(&table.desc.attributes) {
        if !column.dropped {
            names.push(column_name(s, table.oid, number)?);
            retrieved.push(i32::from(number));
        }
    }
    let names = if names.is_empty() { "NULL".to_owned() } else { names.join(", ") };
    let percent = 100.0 * part;
    let some = match sampling {
        Sampling::Off => String::new(),
        Sampling::Random => format!(" WHERE pg_catalog.random() < {part:.6}"),
        Sampling::System => format!(" TABLESAMPLE SYSTEM({percent:.6})"),
        Sampling::Bernoulli => format!(" TABLESAMPLE BERNOULLI({percent:.6})"),
        Sampling::Auto => return Err(SqlError::internal("unexpected sampling method")),
    };
    Ok((format!("SELECT {names} FROM {}{some}", relation_name(s, table)?), retrieved))
}
