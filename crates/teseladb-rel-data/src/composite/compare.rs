//! The operators of rows: column by column, with the operators of their types or by their bytes.

use std::cmp::Ordering;

use teseladb_rel_core::record::deform;
use teseladb_rel_core::row::Attribute;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use crate::support::typcache::{need_cmp, need_eq, need_hash};
use crate::support::{Func, format_type};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("record_eq", |s, c| Ok(Some(equal(s, c, same_values)?.into()))),
        ("record_ne", |s, c| Ok(Some((!equal(s, c, same_values)?).into()))),
        ("record_lt", |s, c| Ok(Some(order(s, c, by_operator)?.is_lt().into()))),
        ("record_gt", |s, c| Ok(Some(order(s, c, by_operator)?.is_gt().into()))),
        ("record_le", |s, c| Ok(Some(order(s, c, by_operator)?.is_le().into()))),
        ("record_ge", |s, c| Ok(Some(order(s, c, by_operator)?.is_ge().into()))),
        ("btrecordcmp", |s, c| Ok(Some((order(s, c, by_operator)? as i32).into()))),
        ("record_larger", |s, c| {
            let first = order(s, c, by_operator)?.is_gt();
            Ok(c.arg_opt(usize::from(!first)).cloned())
        }),
        ("record_smaller", |s, c| {
            let first = order(s, c, by_operator)?.is_lt();
            Ok(c.arg_opt(usize::from(!first)).cloned())
        }),
        ("record_image_eq", |s, c| Ok(Some(equal(s, c, same_image)?.into()))),
        ("record_image_ne", |s, c| Ok(Some((!equal(s, c, same_image)?).into()))),
        ("record_image_lt", |s, c| Ok(Some(order(s, c, by_image)?.is_lt().into()))),
        ("record_image_gt", |s, c| Ok(Some(order(s, c, by_image)?.is_gt().into()))),
        ("record_image_le", |s, c| Ok(Some(order(s, c, by_image)?.is_le().into()))),
        ("record_image_ge", |s, c| Ok(Some(order(s, c, by_image)?.is_ge().into()))),
        ("btrecordimagecmp", |s, c| Ok(Some((order(s, c, by_image)? as i32).into()))),
        ("hash_record", hash_record),
        ("hash_record_extended", hash_record_extended),
    ]);
}

/// `typlen` of the texts that end in a zero.
const CSTRING: i16 = -2;

/// Two columns in the same place of two rows.
struct Pair<'a> {
    column: &'a Attribute,
    collation: Oid,
    values: [&'a Option<Datum>; 2],
}

/// Goes over the columns of two rows until `each` ends it with something. The types of each pair have to be the same, and
/// if nothing ended it, the number of columns too.
fn over_pairs<T>(
    s: &mut Session,
    call: &FnCall<'_>,
    mut each: impl FnMut(&mut Session, Pair<'_>) -> SqlResult<Option<T>>,
) -> SqlResult<Option<T>> {
    s.check_stack()?;
    let (desc_a, row_a) = deform(s, call.arg(0)?)?;
    let (desc_b, row_b) = deform(s, call.arg(1)?)?;
    let live = |a: &(&Attribute, &Option<Datum>)| !a.0.dropped;
    let mut a = desc_a.attributes.iter().zip(&row_a.0).filter(live);
    let mut b = desc_b.attributes.iter().zip(&row_b.0).filter(live);
    let mut place = 0;
    loop {
        place += 1;
        let ((x, value_x), (y, value_y)) = match (a.next(), b.next()) {
            (Some(x), Some(y)) => (x, y),
            (None, None) => return Ok(None),
            _ => {
                return Err(SqlError::new(
                    states::DATATYPE_MISMATCH,
                    "cannot compare record types with different numbers of columns",
                ));
            }
        };
        if x.type_oid != y.type_oid {
            let names = [format_type(s, x.type_oid)?, format_type(s, y.type_oid)?];
            return Err(SqlError::new(
                states::DATATYPE_MISMATCH,
                format!(
                    "cannot compare dissimilar column types {} and {} at record column {place}",
                    names[0], names[1]
                ),
            ));
        }
        let collation = if x.collation == y.collation { x.collation } else { Oid::INVALID };
        let pair = Pair { column: x, collation, values: [value_x, value_y] };
        if let Some(end) = each(s, pair)? {
            return Ok(Some(end));
        }
    }
}

type Compare = fn(&mut Session, &Pair<'_>, Option<(&Datum, &Datum)>) -> SqlResult<Ordering>;
type Same = fn(&mut Session, &Pair<'_>, Option<(&Datum, &Datum)>) -> SqlResult<bool>;

/// The order of two rows. A null goes after any value.
fn order(s: &mut Session, call: &FnCall<'_>, compare: Compare) -> SqlResult<Ordering> {
    let found = over_pairs(s, call, |s, pair| {
        let order = match pair.values {
            [Some(a), Some(b)] => compare(s, &pair, Some((a, b)))?,
            [a, b] => {
                compare(s, &pair, None)?;
                a.is_none().cmp(&b.is_none())
            }
        };
        Ok(order.is_ne().then_some(order))
    })?;
    Ok(found.unwrap_or(Ordering::Equal))
}

/// Whether two rows are equal. A null is equal to another.
fn equal(s: &mut Session, call: &FnCall<'_>, same: Same) -> SqlResult<bool> {
    let differ = over_pairs(s, call, |s, pair| {
        let equal = match pair.values {
            [Some(a), Some(b)] => same(s, &pair, Some((a, b)))?,
            [a, b] => {
                same(s, &pair, None)?;
                a.is_none() == b.is_none()
            }
        };
        Ok((!equal).then_some(()))
    })?;
    Ok(differ.is_none())
}

// Each one is also asked with no values, for the error of a type without the operator.

fn by_operator(
    s: &mut Session,
    pair: &Pair<'_>,
    values: Option<(&Datum, &Datum)>,
) -> SqlResult<Ordering> {
    let function = need_cmp(s, pair.column.type_oid)?;
    let Some((a, b)) = values else { return Ok(Ordering::Equal) };
    Ok(Func::new(s, function)?.compare(s, pair.collation, a, b)?.cmp(&0))
}

fn same_values(
    s: &mut Session,
    pair: &Pair<'_>,
    values: Option<(&Datum, &Datum)>,
) -> SqlResult<bool> {
    let function = need_eq(s, pair.column.type_oid)?;
    let Some((a, b)) = values else { return Ok(true) };
    Func::new(s, function)?.test(s, pair.collation, a, b)
}

/// A value as the number that holds it, as a type passed by value is.
fn image(value: &Datum) -> Result<u64, &[u8]> {
    Ok(match value {
        Datum::Bool(v) => u64::from(*v),
        Datum::Char(v) => *v as i8 as u64,
        Datum::Int2(v) => *v as u64,
        Datum::Int4(v) => *v as u64,
        Datum::Int8(v) => *v as u64,
        Datum::Oid(v) => u64::from(v.0),
        Datum::Float4(v) => v.to_bits() as i32 as u64,
        Datum::Float8(v) => v.to_bits(),
        Datum::Bytes(v) => return Err(v),
    })
}

fn by_image(
    s: &mut Session,
    pair: &Pair<'_>,
    values: Option<(&Datum, &Datum)>,
) -> SqlResult<Ordering> {
    let Some((a, b)) = values else { return Ok(Ordering::Equal) };
    let length = s.type_info(pair.column.type_oid)?.layout.length;
    if length == CSTRING {
        return Err(SqlError::internal(format!("unexpected attlen: {length}")));
    }
    Ok(image(a).cmp(&image(b)))
}

fn same_image(_: &mut Session, _: &Pair<'_>, values: Option<(&Datum, &Datum)>) -> SqlResult<bool> {
    Ok(values.is_none_or(|(a, b)| image(a) == image(b)))
}

/// The hashes of the columns, 0 for a null.
fn hashes(s: &mut Session, call: &FnCall<'_>, seed: Option<&Datum>) -> SqlResult<Vec<Datum>> {
    s.check_stack()?;
    let (desc, row) = deform(s, call.arg(0)?)?;
    let mut out = Vec::with_capacity(desc.len());
    for (column, value) in desc.attributes.iter().zip(row.0) {
        if column.dropped {
            continue;
        }
        let function = need_hash(s, column.type_oid, seed.is_some())?;
        out.push(match value {
            None if seed.is_some() => Datum::Int8(0),
            None => Datum::Int4(0),
            Some(_) => {
                let args: Vec<_> =
                    [value, seed.cloned()].into_iter().filter(Option::is_some).collect();
                Func::new(s, function)?.value(s, column.collation, &args)?
            }
        });
    }
    Ok(out)
}

fn hash_record(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut result = 0i32;
    for hash in hashes(s, call, None)? {
        result = result.wrapping_mul(31).wrapping_add(hash.as_i32()?);
    }
    Ok(Some(result.into()))
}

fn hash_record_extended(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut result = 0i64;
    for hash in hashes(s, call, Some(call.arg(1)?))? {
        result = result.wrapping_mul(31).wrapping_add(hash.as_i64()?);
    }
    Ok(Some(result.into()))
}
