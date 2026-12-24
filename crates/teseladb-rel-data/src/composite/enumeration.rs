//! The enumerated types. A value is the identifier of its row in the catalog, and the order is that of the catalog.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::enums::is_uncommitted;
use teseladb_rel_core::ids::{pg_enum, pg_type};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnTable, HashMap, Oid, Row, Session, SqlError, SqlResult, SqlState,
    states,
};

use crate::array::put_together;
use crate::support::{Fail, Read, finish, format_type, soft};

/// The longest name of a value, with its end.
const NAME_LENGTH: usize = 64;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("enum_in", |s, c| {
            let value = find(s, c.arg_bytes(0)?, c.arg_oid(1)?);
            finish(c, value.map(|v| Some(v.into())))
        }),
        ("enum_recv", |s, c| Ok(Some(find(s, c.arg_bytes(0)?, c.arg_oid(1)?)?.into()))),
        ("enum_out", label),
        ("enum_send", label),
        ("anyenum_out", label),
        ("enum_eq", |_, c| Ok(Some((c.arg_oid(0)? == c.arg_oid(1)?).into()))),
        ("enum_ne", |_, c| Ok(Some((c.arg_oid(0)? != c.arg_oid(1)?).into()))),
        ("enum_lt", |s, c| Ok(Some(order(s, c)?.is_lt().into()))),
        ("enum_le", |s, c| Ok(Some(order(s, c)?.is_le().into()))),
        ("enum_ge", |s, c| Ok(Some(order(s, c)?.is_ge().into()))),
        ("enum_gt", |s, c| Ok(Some(order(s, c)?.is_gt().into()))),
        ("enum_cmp", |s, c| Ok(Some((order(s, c)? as i32).into()))),
        ("enum_smaller", |s, c| {
            let first = order(s, c)?.is_lt();
            Ok(c.arg_opt(usize::from(!first)).cloned())
        }),
        ("enum_larger", |s, c| {
            let first = order(s, c)?.is_gt();
            Ok(c.arg_opt(usize::from(!first)).cloned())
        }),
        ("enum_first", |s, c| endpoint(s, c, <[Rc<Row>]>::first)),
        ("enum_last", |s, c| endpoint(s, c, <[Rc<Row>]>::last)),
        ("enum_range_all", |s, c| range(s, c, None, None)),
        ("enum_range_bounds", |s, c| {
            let bound = |n| c.arg_opt(n).map(Datum::as_oid).transpose();
            let (lower, upper) = (bound(0)?, bound(1)?);
            range(s, c, lower, upper)
        }),
    ]);
}

/// Fails with a value that the transaction in course added to a type it did not make.
fn check_safe(s: &mut Session, row: &Row) -> SqlResult<()> {
    if !is_uncommitted(s, row.oid(pg_enum::OID)?) {
        return Ok(());
    }
    let name = format_type(s, row.oid(pg_enum::ENUMTYPID)?)?;
    let label = row.str(pg_enum::ENUMLABEL)?;
    Err(SqlError::new(
        states::UNSAFE_NEW_ENUM_VALUE_USAGE,
        format!("unsafe use of new value \"{label}\" of enum type {name}"),
    )
    .hint("New enum values must be committed before they can be used."))
}

fn find(s: &mut Session, label: &[u8], type_oid: Oid) -> Read<Oid> {
    if label.len() < NAME_LENGTH {
        let keys = [type_oid.into(), Datum::bytes(label)];
        if let Some(row) = s.lookup(CacheId::Enumtypoidname, &keys)? {
            check_safe(s, &row)?;
            return row.oid(pg_enum::OID).map_err(Fail::Hard);
        }
    }
    let (name, label) = (format_type(s, type_oid)?, String::from_utf8_lossy(label));
    soft(SqlError::new(
        states::INVALID_TEXT_REPRESENTATION,
        format!("invalid input value for enum {name}: \"{label}\""),
    ))
}

fn row_of(s: &mut Session, value: Oid) -> SqlResult<Rc<Row>> {
    s.lookup(CacheId::Enumoid, &[value.into()])?.ok_or_else(|| {
        SqlError::new(
            states::INVALID_BINARY_REPRESENTATION,
            format!("invalid internal value for enum: {value}"),
        )
    })
}

fn label(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let row = row_of(s, call.arg_oid(0)?)?;
    Ok(row.get(pg_enum::ENUMLABEL).cloned())
}

#[derive(Default)]
struct Cache {
    version: u64,
    /// The place of each value of each type.
    types: HashMap<Oid, Rc<HashMap<Oid, f32>>>,
}

/// The order of two values. Those with an even identifier were made in order.
fn order(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Ordering> {
    let (a, b) = (call.arg_oid(0)?, call.arg_oid(1)?);
    if a == b || a.0 % 2 == 0 && b.0 % 2 == 0 {
        return Ok(a.cmp(&b));
    }
    let type_oid = row_of(s, a)?.oid(pg_enum::ENUMTYPID)?;
    let places = places(s, type_oid)?;
    let mut place = |value: Oid| match places.get(&value) {
        Some(place) => Ok(*place),
        None => {
            let name = format_type(s, type_oid)?;
            Err(SqlError::internal(format!(
                "enum value {value} not found in cache for enum {name}"
            )))
        }
    };
    Ok(place(a)?.total_cmp(&place(b)?))
}

fn places(s: &mut Session, type_oid: Oid) -> SqlResult<Rc<HashMap<Oid, f32>>> {
    let version = s.catalog().version(s);
    let cache = s.slot::<Cache>();
    if cache.version != version {
        *cache = Cache { version, types: HashMap::default() };
    }
    if let Some(places) = cache.types.get(&type_oid) {
        return Ok(places.clone());
    }
    if s.type_info(type_oid)?.kind != pg_type::TYPTYPE_ENUM {
        let name = format_type(s, type_oid)?;
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, format!("{name} is not an enum")));
    }
    let mut places = HashMap::default();
    for row in rows(s, type_oid)? {
        places.insert(row.oid(pg_enum::OID)?, row.need(pg_enum::ENUMSORTORDER)?.as_f32()?);
    }
    let places = Rc::new(places);
    s.slot::<Cache>().types.insert(type_oid, places.clone());
    Ok(places)
}

/// The values of a type in their order.
fn rows(s: &mut Session, type_oid: Oid) -> SqlResult<Vec<Rc<Row>>> {
    let filter = [(pg_enum::ENUMTYPID, type_oid.into())];
    let rows = s.catalog().scan(s, pg_enum::ENUM_RELATION_ID, &filter)?;
    let place = |row: Rc<Row>| Ok((row.need(pg_enum::ENUMSORTORDER)?.as_f32()?, row));
    let mut rows = rows.into_iter().map(place).collect::<SqlResult<Vec<_>>>()?;
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(rows.into_iter().map(|r| r.1).collect())
}

fn fail<T>(code: SqlState, message: String) -> SqlResult<T> {
    Err(SqlError::new(code, message))
}

/// The type of the first argument, which is there only to say it.
fn asked_type(call: &FnCall<'_>) -> SqlResult<Oid> {
    match call.info.arg_types.first() {
        Some(oid) if oid.is_valid() && *oid != pg_type::ANYENUMOID => Ok(*oid),
        _ => fail(states::FEATURE_NOT_SUPPORTED, "could not determine actual enum type".into()),
    }
}

fn endpoint(
    s: &mut Session,
    call: &mut FnCall<'_>,
    end: fn(&[Rc<Row>]) -> Option<&Rc<Row>>,
) -> SqlResult<Option<Datum>> {
    let type_oid = asked_type(call)?;
    let rows = rows(s, type_oid)?;
    let Some(row) = end(&rows) else {
        let name = format_type(s, type_oid)?;
        let message = format!("enum {name} contains no values");
        return fail(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message);
    };
    check_safe(s, row)?;
    Ok(Some(row.oid(pg_enum::OID)?.into()))
}

fn range(
    s: &mut Session,
    call: &mut FnCall<'_>,
    lower: Option<Oid>,
    upper: Option<Oid>,
) -> SqlResult<Option<Datum>> {
    let type_oid = asked_type(call)?;
    let mut values = Vec::new();
    let mut inside = lower.is_none();
    for row in rows(s, type_oid)? {
        let value = row.oid(pg_enum::OID)?;
        inside |= lower == Some(value);
        if inside {
            check_safe(s, &row)?;
            values.push(Some(value.into()));
        }
        if upper == Some(value) {
            break;
        }
    }
    let array = if values.is_empty() {
        crate::array::empty(type_oid)
    } else {
        Array::vector(type_oid, values)
    };
    put_together(s, &array).map(Some)
}
