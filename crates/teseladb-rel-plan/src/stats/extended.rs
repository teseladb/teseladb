//! Translated from statistics/extended_stats.c of the reference (see NOTICE): the statistics of `CREATE STATISTICS`.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::extended_stats::{Dependencies, Distinct, McvList};
use teseladb_rel_core::ids::pg_statistic::STATISTIC_RELATION_ID;
use teseladb_rel_core::ids::{CacheId, pg_statistic_ext_data};
use teseladb_rel_core::record::{Record, layouts};
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};

/// How a row is inside an array.
const ROW: ElementLayout = ElementLayout { length: -1, align: 8, storage: Storage::Bytes };

/// A kind of the statistics of an object.
fn made(
    s: &mut Session,
    statistics: Oid,
    inherit: bool,
    (column, kind): (i16, char),
) -> SqlResult<Datum> {
    let row = s.need(CacheId::Statextdatastxoid, &[statistics.into(), inherit.into()])?;
    row.get(column).cloned().ok_or_else(|| {
        SqlError::internal(format!(
            "requested statistics kind \"{kind}\" is not yet built for statistics object {statistics}"
        ))
    })
}

/// `statext_ndistinct_load`.
pub fn distinct_values(s: &mut Session, statistics: Oid, inherit: bool) -> SqlResult<Distinct> {
    let kind = (pg_statistic_ext_data::STXDNDISTINCT, 'd');
    Distinct::from_datum(&made(s, statistics, inherit, kind)?)
}

/// `statext_dependencies_load`.
pub fn dependencies(s: &mut Session, statistics: Oid, inherit: bool) -> SqlResult<Dependencies> {
    let kind = (pg_statistic_ext_data::STXDDEPENDENCIES, 'f');
    Dependencies::from_datum(&made(s, statistics, inherit, kind)?)
}

/// `statext_mcv_load`.
pub fn mcv_list(s: &mut Session, statistics: Oid, inherit: bool) -> SqlResult<McvList> {
    let value = made(s, statistics, inherit, (pg_statistic_ext_data::STXDMCV, 'm'))?;
    McvList::from_datum(s, &value)
}

/// `statext_expressions_load`: the row of `pg_statistic` of an expression of some statistics; `None` if they were not made.
pub fn expression_stats(
    s: &mut Session,
    statistics: Oid,
    inherit: bool,
    place: usize,
) -> SqlResult<Option<Rc<Row>>> {
    let value = made(s, statistics, inherit, (pg_statistic_ext_data::STXDEXPR, 'e'))?;
    let array = Array::from_datum(&value, ROW)?;
    let Some(Some(one)) = array.values.get(place) else { return Ok(None) };
    // The row says no type of its own: its columns are those of `pg_statistic`.
    let desc = s.relation(STATISTIC_RELATION_ID)?.desc.clone();
    let layouts = layouts(s, &desc)?;
    Ok(Some(Rc::new(Record::from_datum(one, &layouts)?.row)))
}
