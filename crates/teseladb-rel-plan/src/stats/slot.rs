//! Translated from `get_attstatsslot` of utils/cache/lsyscache.c of the reference (see NOTICE): the statistics of a column
//! are in slots, each of a kind.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_statistic, pg_type};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};

/// How many slots a row of `pg_statistic` has.
const STATISTIC_NUM_SLOTS: i16 = 5;
/// Where the type of the elements is in the bytes of an array.
const ELEMENT_TYPE: std::ops::Range<usize> = 8..12;

/// Reads the values of the slot.
pub const SLOT_VALUES: u32 = 0x01;
/// Reads the numbers of the slot.
pub const SLOT_NUMBERS: u32 = 0x02;

/// One of the slots of a row of `pg_statistic`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatsSlot {
    /// The operator the statistics were made with.
    pub op: Oid,
    /// The collation they were made with.
    pub collation: Oid,
    /// The type of the values, which can be other than that of the column.
    pub value_type: Oid,
    /// The values, if they were asked for.
    pub values: Vec<Datum>,
    /// The numbers, if they were asked for.
    pub numbers: Vec<f32>,
}

/// The slot of a kind, `pg_statistic::STATISTIC_KIND_*`, and of an operator if one is given.
pub fn stats_slot(
    s: &mut Session,
    row: &Row,
    kind: i32,
    op: Option<Oid>,
    flags: u32,
) -> SqlResult<Option<StatsSlot>> {
    for slot in 0..STATISTIC_NUM_SLOTS {
        let slot_op = row.oid(pg_statistic::STAOP1 + slot)?;
        if i32::from(row.need(pg_statistic::STAKIND1 + slot)?.as_i16()?) != kind
            || op.is_some_and(|op| op != slot_op)
        {
            continue;
        }
        let mut found = StatsSlot {
            op: slot_op,
            collation: row.oid(pg_statistic::STACOLL1 + slot)?,
            ..StatsSlot::default()
        };
        if flags & SLOT_VALUES != 0 {
            let array = read(s, row.need(pg_statistic::STAVALUES1 + slot)?)?;
            found.value_type = array.element;
            found.values = array
                .values
                .into_iter()
                .collect::<Option<_>>()
                .ok_or_else(|| SqlError::internal("stavalues has nulls"))?;
        }
        if flags & SLOT_NUMBERS != 0 {
            let array = read(s, row.need(pg_statistic::STANUMBERS1 + slot)?)?;
            let numbers: Option<Vec<f32>> =
                array.values.iter().map(|v| v.as_ref()?.as_f32().ok()).collect();
            found.numbers = match numbers {
                Some(numbers)
                    if array.lengths.len() == 1
                        && !numbers.is_empty()
                        && array.element == pg_type::FLOAT4OID =>
                {
                    numbers
                }
                _ => return Err(SqlError::internal("stanumbers is not a 1-D float4 array")),
            };
        }
        return Ok(Some(found));
    }
    Ok(None)
}

/// An array whose elements are of the type it says.
fn read(s: &mut Session, value: &Datum) -> SqlResult<Array> {
    let element = value
        .as_bytes()?
        .get(ELEMENT_TYPE)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| SqlError::internal("an array without its type"))?;
    let layout = s.type_info(Oid(element))?.layout;
    Array::from_datum(value, layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::ids::pg_type::{FLOAT4OID, INT4OID, TEXTOID};
    use teseladb_rel_testkit::{Kit, vector};

    const INT4_EQ: Oid = Oid(96);
    const INT4_LT: Oid = Oid(97);

    /// A row with the most common values in the first slot and a histogram in the second.
    fn row() -> Row {
        let mut row = Row(vec![None; pg_statistic::NATTS_PG_STATISTIC as usize]);
        let mut set = |attnum: i16, value: Datum| row.0[attnum as usize - 1] = Some(value);
        for slot in 0..STATISTIC_NUM_SLOTS {
            set(pg_statistic::STAKIND1 + slot, 0i16.into());
            set(pg_statistic::STAOP1 + slot, Oid::INVALID.into());
            set(pg_statistic::STACOLL1 + slot, Oid::INVALID.into());
        }
        set(pg_statistic::STAKIND1, 1i16.into());
        set(pg_statistic::STAOP1, INT4_EQ.into());
        set(pg_statistic::STAVALUES1, vector(INT4OID, &[7, 9]));
        set(pg_statistic::STANUMBERS1, vector(FLOAT4OID, &[0.5f32, 0.25]));
        set(pg_statistic::STAKIND2, 2i16.into());
        set(pg_statistic::STAOP2, INT4_LT.into());
        set(pg_statistic::STAVALUES2, vector(INT4OID, &[1, 3, 5]));
        row
    }

    #[test]
    fn a_slot_is_found_by_its_kind_and_its_operator() {
        let s = &mut Kit::new(&[]).session;
        let common = pg_statistic::STATISTIC_KIND_MCV;
        let both = SLOT_VALUES | SLOT_NUMBERS;
        let slot = stats_slot(s, &row(), common, None, both).unwrap().unwrap();
        assert_eq!((slot.op, slot.value_type), (INT4_EQ, INT4OID));
        assert_eq!((slot.values, slot.numbers), (vec![7.into(), 9.into()], vec![0.5, 0.25]));
        assert_eq!(stats_slot(s, &row(), common, Some(INT4_LT), both), Ok(None));
        let correlation = pg_statistic::STATISTIC_KIND_CORRELATION;
        assert_eq!(stats_slot(s, &row(), correlation, None, 0), Ok(None));
    }

    #[test]
    fn only_what_is_asked_for_is_read() {
        let s = &mut Kit::new(&[]).session;
        let histogram = pg_statistic::STATISTIC_KIND_HISTOGRAM;
        let slot = stats_slot(s, &row(), histogram, Some(INT4_LT), SLOT_VALUES).unwrap().unwrap();
        assert_eq!((slot.values.len(), slot.numbers.len()), (3, 0));
        // The histogram has no numbers.
        assert!(stats_slot(s, &row(), histogram, None, SLOT_NUMBERS).is_err());
    }

    #[test]
    fn the_numbers_have_to_be_numbers() {
        let s = &mut Kit::new(&[]).session;
        let mut wrong = row();
        let texts = Array::vector(TEXTOID, Vec::new());
        let layout = s.type_info(TEXTOID).unwrap().layout;
        wrong.0[pg_statistic::STANUMBERS1 as usize - 1] = Some(texts.to_datum(layout).unwrap());
        let common = pg_statistic::STATISTIC_KIND_MCV;
        let error = stats_slot(s, &wrong, common, None, SLOT_NUMBERS).unwrap_err();
        assert_eq!(error.message, "stanumbers is not a 1-D float4 array");
    }
}
