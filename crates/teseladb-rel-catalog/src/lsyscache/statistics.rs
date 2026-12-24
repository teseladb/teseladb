//! What is known of the values of a column.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_statistic as st, pg_type as t};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};

/// How many kinds of statistics a row has.
pub const STATISTIC_NUM_SLOTS: i16 = 5;

/// A kind of statistics of a column.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AttStatsSlot {
    /// Its operator.
    pub staop: Oid,
    /// Its collation.
    pub stacoll: Oid,
    /// The type of the values.
    pub valuetype: Oid,
    /// The values, if they were asked for.
    pub values: Vec<Datum>,
    /// The numbers, if they were asked for.
    pub numbers: Vec<f32>,
}

/// The statistics of a kind in a row of `pg_statistic`, or `None`; `operator` is not valid for any. The type of the
/// elements is the first thing written in an array, after its dimensions and its flags.
pub fn get_attstatsslot(
    s: &mut Session,
    row: &Row,
    kind: i16,
    operator: Oid,
    (values, numbers): (bool, bool),
) -> SqlResult<Option<AttStatsSlot>> {
    for i in 0..STATISTIC_NUM_SLOTS {
        let staop = row.oid(st::STAOP1 + i)?;
        if row.need(st::STAKIND1 + i)?.as_i16()? != kind || operator.is_valid() && staop != operator
        {
            continue;
        }
        let mut slot =
            AttStatsSlot { staop, stacoll: row.oid(st::STACOLL1 + i)?, ..AttStatsSlot::default() };
        if values {
            let value = row.need(st::STAVALUES1 + i)?;
            slot.valuetype = element_type(value)?;
            let layout = s.type_info(slot.valuetype)?.layout;
            slot.values = Array::from_datum(value, layout)?.values.into_iter().flatten().collect();
        }
        if numbers {
            slot.numbers = floats(row.need(st::STANUMBERS1 + i)?)?;
        }
        return Ok(Some(slot));
    }
    Ok(None)
}

fn element_type(array: &Datum) -> SqlResult<Oid> {
    let bytes = array.as_bytes()?.get(8..12).and_then(|b| b.try_into().ok());
    let bytes = bytes.ok_or_else(|| SqlError::internal("an array is cut short"))?;
    Ok(Oid(u32::from_le_bytes(bytes)))
}

fn floats(value: &Datum) -> SqlResult<Vec<f32>> {
    let bad = || SqlError::internal("stanumbers is not a 1-D float4 array");
    let layout = ElementLayout::builtin(t::FLOAT4OID).ok_or_else(bad)?;
    if element_type(value)? != t::FLOAT4OID {
        return Err(bad());
    }
    let array = Array::from_datum(value, layout)?;
    if array.lengths.len() != 1 {
        return Err(bad());
    }
    array.values.iter().map(|v| v.as_ref().ok_or_else(bad)?.as_f32()).collect()
}
