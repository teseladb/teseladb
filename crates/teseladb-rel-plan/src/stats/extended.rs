//! Translated from statistics/extended_stats.c of the reference (see NOTICE): the statistics of `CREATE STATISTICS`.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{CacheId, pg_statistic_ext_data};
use teseladb_rel_core::record::deform;
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult};

/// How a row is inside an array.
const ROW: ElementLayout = ElementLayout { length: -1, align: 8, storage: Storage::Bytes };

/// `statext_expressions_load`: the row of `pg_statistic` of an expression of some statistics; `None` if they were not made.
pub fn expression_stats(
    s: &mut Session,
    statistics: Oid,
    inherit: bool,
    place: usize,
) -> SqlResult<Option<Rc<Row>>> {
    let keys = [statistics.into(), inherit.into()];
    let row = s.need(CacheId::Statextdatastxoid, &keys)?;
    let Some(value) = row.get(pg_statistic_ext_data::STXDEXPR) else {
        return Err(SqlError::internal(format!(
            "requested statistics kind \"e\" is not yet built for statistics object {statistics}"
        )));
    };
    let array = Array::from_datum(value, ROW)?;
    let Some(Some(one)) = array.values.get(place) else { return Ok(None) };
    Ok(Some(Rc::new(deform(s, one)?.1)))
}
