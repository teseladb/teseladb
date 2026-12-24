//! `btree_gin`: the classes of operators that put the types with an order in GIN indexes. Translated from
//! contrib/btree_gin/btree_gin.c of the reference (see NOTICE).
//!
//! The number of a strategy has that of the B-tree in its low four bits, and in the others which type is on the right.

use teseladb_rel_core::ids::pg_enum;
use teseladb_rel_core::index_support::{
    GinConsistent, GinPartial, GinQuery, GinValue, PLACEHOLDER, context,
};
use teseladb_rel_core::{Datum, Extension, FnCall, Oid, PgFn, Session, SqlError, SqlResult};
use teseladb_rel_types::datetime::{END_TIMESTAMP, Interval};
use teseladb_rel_types::inet::Inet;
use teseladb_rel_types::macaddr::Mac;
use teseladb_rel_types::numeric::Numeric;
use teseladb_rel_types::support::clip;
use teseladb_rel_types::text::NAME_LENGTH;
use teseladb_rel_types::time::TimeTz;
use teseladb_rel_types::{bit, date, timestamp};

/// The microseconds of an hour.
const HOUR: i64 = 3_600_000_000;
/// The hour before all the others of a day, in the zone that no other is before.
const EARLY_TIME: TimeTz = TimeTz { time: 0, west: -24 * 3600 };

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "btree_gin",
    control: include_str!("../sql/btree_gin/btree_gin.control"),
    scripts: &[
        ("1.0", include_str!("../sql/btree_gin/btree_gin--1.0.sql")),
        ("1.0--1.1", include_str!("../sql/btree_gin/btree_gin--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../sql/btree_gin/btree_gin--1.1--1.2.sql")),
        ("1.2--1.3", include_str!("../sql/btree_gin/btree_gin--1.2--1.3.sql")),
        ("1.3--1.4", include_str!("../sql/btree_gin/btree_gin--1.3--1.4.sql")),
    ],
    library: "btree_gin",
    functions: FUNCTIONS,
    settings: &[],
};

/// Makes a value of the type of the index from which a scan finds every row that can meet a condition with a value of another
/// type: the one it is equal to, or one close to it.
type Convert = fn(&mut Session, &Datum) -> SqlResult<Datum>;

/// A type that can be on the right of an operator: the function that compares it with that of the index, and how a value of
/// it is made one of the index if it is not one.
type Side = (&'static str, Option<Convert>);

/// A type of the index.
struct Kind {
    /// A value that none is before, of the type of the one asked for.
    first: fn(&mut Session, &Datum) -> SqlResult<Datum>,
    /// The types on the right, by their number in the strategy.
    sides: &'static [Side],
}

/// What a query leaves for the comparison with the keys.
struct Asked {
    /// The strategy of the B-tree.
    strategy: i16,
    /// The value asked for, and not the key made from it.
    value: Datum,
    /// The function that compares it with a key.
    compare: PgFn,
}

/// The strategies of the B-tree.
mod strategy {
    pub const LESS: i16 = 1;
    pub const LESS_EQUAL: i16 = 2;
    pub const EQUAL: i16 = 3;
    pub const GREATER_EQUAL: i16 = 4;
    pub const GREATER: i16 = 5;
}

fn unknown(number: i16) -> SqlError {
    SqlError::internal(format!("unrecognized strategy number: {number}"))
}

/// A function that compares, of the server or one of the two of the library.
fn function(s: &Session, name: &str) -> SqlResult<PgFn> {
    let own = || FUNCTIONS.iter().find(|(own, _)| *own == name).map(|(_, f)| *f);
    let missing = || SqlError::internal(format!("function {name} is missing"));
    s.functions().get(name).or_else(own).ok_or_else(missing)
}

fn extract_value(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let key = c.arg(0)?.clone();
    context::<GinValue>(c)?.set().keys = vec![Some(key)];
    Ok(Some(PLACEHOLDER))
}

fn extract_query(s: &mut Session, c: &mut FnCall<'_>, kind: &Kind) -> SqlResult<Option<Datum>> {
    let (value, number) = (c.arg(0)?.clone(), c.arg_i16(2)?);
    let strategy = number & 0x0F;
    let side = usize::try_from(number >> 4).ok().and_then(|side| kind.sides.get(side));
    let (compare, convert) = side.ok_or_else(|| unknown(number))?;
    let (key, partial) = match strategy {
        strategy::LESS | strategy::LESS_EQUAL => ((kind.first)(s, &value)?, true),
        strategy::EQUAL | strategy::GREATER_EQUAL | strategy::GREATER => match convert {
            // The key is only close to the value, so that the rows with that key are looked at.
            Some(convert) => (convert(s, &value)?, true),
            None => (value.clone(), strategy != strategy::EQUAL),
        },
        _ => return Err(unknown(number)),
    };
    let compare = function(s, compare)?;
    let asked = Asked { strategy, value, compare };
    let support = context::<GinQuery>(c)?;
    let mut data = support.set();
    data.keys = vec![Some(key)];
    data.partial = vec![partial];
    data.extra = vec![Some(std::rc::Rc::new(asked))];
    Ok(Some(PLACEHOLDER))
}

/// Whether a key meets the condition: 0 if it does, 1 if none after it does and -1 if another can.
fn compare_prefix(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let extra = context::<GinPartial>(c)?.get().extra.clone();
    let asked = extra
        .as_ref()
        .and_then(|extra| extra.downcast_ref::<Asked>())
        .ok_or_else(|| SqlError::internal("a partial key without its query"))?;
    let args = [Some(asked.value.clone()), Some(c.arg(1)?.clone())];
    let mut call = FnCall { args: &args, collation: c.collation, info: c.info, state: c.state };
    let order = (asked.compare)(s, &mut call)?.map_or(Ok(0), |order| order.as_i32())?;
    let (meets, otherwise) = match asked.strategy {
        strategy::LESS => (order > 0, 1),
        strategy::LESS_EQUAL => (order >= 0, 1),
        // A value that is not of the type of the index is equal to none of its keys.
        strategy::EQUAL => (order == 0, 1),
        strategy::GREATER_EQUAL => (order <= 0, -1),
        strategy::GREATER => (order < 0, -1),
        other => return Err(unknown(other)),
    };
    Ok(Some(if meets { 0 } else { otherwise }.into()))
}

fn consistent(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    context::<GinConsistent>(c)?.set().recheck = false;
    Ok(Some(true.into()))
}

/// Compares two keys of a type in whose place the scans of the reference can have something that is not a value and that goes
/// before all of them, where `is_first` says which one it is. Here the scans start at the first value.
fn compare_with_first(
    s: &mut Session,
    c: &mut FnCall<'_>,
    server: &str,
    is_first: fn(&Datum) -> SqlResult<bool>,
) -> SqlResult<Option<Datum>> {
    let (a, b) = (is_first(c.arg(0)?)?, is_first(c.arg(1)?)?);
    if a || b {
        return Ok(Some((i32::from(b) - i32::from(a)).into()));
    }
    function(s, server)?(s, c)
}

fn clamped<T>(value: &Datum, min: T, max: T) -> SqlResult<i64>
where
    i64: From<T>,
{
    let value = match value {
        Datum::Int8(value) => *value,
        value => value.as_i32()?.into(),
    };
    Ok(value.clamp(min.into(), max.into()))
}

fn to_int2(_: &mut Session, value: &Datum) -> SqlResult<Datum> {
    Ok((clamped(value, i16::MIN, i16::MAX)? as i16).into())
}

fn to_int4(_: &mut Session, value: &Datum) -> SqlResult<Datum> {
    Ok((clamped(value, i32::MIN, i32::MAX)? as i32).into())
}

/// The midnight or the instant that is closest to what is beyond the last one.
fn nearest<T>(value: Result<T, T>) -> T {
    value.unwrap_or_else(|extreme| extreme)
}

/// An instant in the zone of the session, never after the one it is made from: in the hour that is twice in the day when the
/// clocks go back, the conversion gives the later of the two.
fn local(s: &mut Session, value: &Datum) -> SqlResult<Datum> {
    let instant = value.as_i64()?;
    let mut local = nearest(timestamp::to_local(s, instant)?);
    if local == i64::MAX {
        local = END_TIMESTAMP;
    }
    while nearest(timestamp::to_zoned(s, local)?) > instant {
        local -= HOUR;
    }
    Ok(local.into())
}

fn empty(_: &mut Session, _: &Datum) -> SqlResult<Datum> {
    Ok(Datum::text(""))
}

fn no_bits(_: &mut Session, _: &Datum) -> SqlResult<Datum> {
    bit::parse("", -1, true).map(Datum::from)
}

fn first_address(_: &mut Session, _: &Datum) -> SqlResult<Datum> {
    Ok(Inet { bits: 0, ..Inet::v4([0; 4]) }.into())
}

/// The first value of the enumerated type that a value is of.
fn first_of_type(s: &mut Session, value: &Datum) -> SqlResult<Datum> {
    let (catalog, relation) = (s.catalog(), pg_enum::ENUM_RELATION_ID);
    let of = catalog.scan(s, relation, &[(pg_enum::OID, value.clone())])?;
    let Some(of) = of.first() else { return Ok(value.clone()) };
    let type_oid = of.oid(pg_enum::ENUMTYPID)?;
    let mut first: Option<(f32, Oid)> = None;
    for row in catalog.scan(s, relation, &[(pg_enum::ENUMTYPID, type_oid.into())])? {
        let place = row.get(pg_enum::ENUMSORTORDER).map_or(Ok(0.0), Datum::as_f32)?;
        if first.is_none_or(|(least, _)| place < least) {
            first = Some((place, row.oid(pg_enum::OID)?));
        }
    }
    Ok(first.map_or_else(|| value.clone(), |(_, oid)| oid.into()))
}

const INT2: Kind = Kind {
    first: |_, _| Ok(i16::MIN.into()),
    sides: &[("btint2cmp", None), ("btint42cmp", Some(to_int2)), ("btint82cmp", Some(to_int2))],
};
const INT4: Kind = Kind {
    first: |_, _| Ok(i32::MIN.into()),
    sides: &[
        ("btint4cmp", None),
        ("btint24cmp", Some(|_, v| Ok(i32::from(v.as_i16()?).into()))),
        ("btint84cmp", Some(to_int4)),
    ],
};
const INT8: Kind = Kind {
    first: |_, _| Ok(i64::MIN.into()),
    sides: &[
        ("btint8cmp", None),
        ("btint28cmp", Some(|_, v| Ok(i64::from(v.as_i16()?).into()))),
        ("btint48cmp", Some(|_, v| Ok(i64::from(v.as_i32()?).into()))),
    ],
};
const FLOAT4: Kind = Kind {
    first: |_, _| Ok(f32::NEG_INFINITY.into()),
    sides: &[("btfloat4cmp", None), ("btfloat84cmp", Some(|_, v| Ok((v.as_f64()? as f32).into())))],
};
const FLOAT8: Kind = Kind {
    first: |_, _| Ok(f64::NEG_INFINITY.into()),
    sides: &[
        ("btfloat8cmp", None),
        ("btfloat48cmp", Some(|_, v| Ok(f64::from(v.as_f32()?).into()))),
    ],
};
const MONEY: Kind = Kind { first: |_, _| Ok(i64::MIN.into()), sides: &[("cash_cmp", None)] };
const OID: Kind = Kind { first: |_, _| Ok(Oid(0).into()), sides: &[("btoidcmp", None)] };
const TIMESTAMP: Kind = Kind {
    first: |_, _| Ok(i64::MIN.into()),
    sides: &[
        ("timestamp_cmp", None),
        ("date_cmp_timestamp", Some(|_, v| Ok(nearest(date::to_timestamp(v.as_i32()?)).into()))),
        ("timestamptz_cmp_timestamp", Some(local)),
    ],
};
const TIMESTAMPTZ: Kind = Kind {
    first: |_, _| Ok(i64::MIN.into()),
    sides: &[
        ("timestamp_cmp", None),
        (
            "date_cmp_timestamptz",
            Some(|s, v| Ok(nearest(date::to_timestamp_zoned(s, v.as_i32()?)?).into())),
        ),
        (
            "timestamp_cmp_timestamptz",
            Some(|s, v| Ok(nearest(timestamp::to_zoned(s, v.as_i64()?)?).into())),
        ),
    ],
};
const DATE: Kind = Kind {
    first: |_, _| Ok(i32::MIN.into()),
    sides: &[
        ("date_cmp", None),
        ("timestamp_cmp_date", Some(|_, v| Ok(nearest(date::from_timestamp(v.as_i64()?)).into()))),
        (
            "timestamptz_cmp_date",
            Some(|s, v| Ok(nearest(date::from_timestamp_zoned(s, v.as_i64()?)?).into())),
        ),
    ],
};
const TIME: Kind = Kind { first: |_, _| Ok(0_i64.into()), sides: &[("time_cmp", None)] };
const TIMETZ: Kind = Kind { first: |_, _| Ok(EARLY_TIME.into()), sides: &[("timetz_cmp", None)] };
const INTERVAL: Kind =
    Kind { first: |_, _| Ok(Interval::EARLY.into()), sides: &[("interval_cmp", None)] };
const MACADDR: Kind =
    Kind { first: |_, _| Ok(Mac([0; 6]).into()), sides: &[("macaddr_cmp", None)] };
const MACADDR8: Kind =
    Kind { first: |_, _| Ok(Mac([0; 8]).into()), sides: &[("macaddr8_cmp", None)] };
const ADDRESS: Kind = Kind { first: first_address, sides: &[("network_cmp", None)] };
const TEXT: Kind = Kind {
    first: empty,
    sides: &[("bttextcmp", None), ("btnametextcmp", Some(|_, v| Ok(v.clone())))],
};
const BPCHAR: Kind = Kind { first: empty, sides: &[("bpcharcmp", None)] };
const CHAR: Kind = Kind { first: |_, _| Ok(0_u8.into()), sides: &[("btcharcmp", None)] };
const BYTEA: Kind = Kind { first: empty, sides: &[("byteacmp", None)] };
const BIT: Kind = Kind { first: no_bits, sides: &[("bitcmp", None)] };
const NUMERIC: Kind = Kind {
    first: |_, _| Ok(Datum::bytes(Numeric::NEG_INFINITY.to_bytes())),
    sides: &[("gin_numeric_cmp", None)],
};
const ENUM: Kind = Kind { first: first_of_type, sides: &[("gin_enum_cmp", None)] };
const UUID: Kind = Kind { first: |_, _| Ok(Datum::bytes([0; 16])), sides: &[("uuid_cmp", None)] };
const NAME: Kind = Kind {
    first: empty,
    sides: &[
        ("btnamecmp", None),
        ("bttextnamecmp", Some(|_, v| Ok(Datum::text(clip(v.as_str()?, NAME_LENGTH))))),
    ],
};
const BOOL: Kind = Kind { first: |_, _| Ok(false.into()), sides: &[("btboolcmp", None)] };

macro_rules! functions {
    ($($name:literal: $kind:ident),*) => {
        &[
            ("gin_btree_consistent", consistent),
            ("gin_numeric_cmp", numeric_order),
            ("gin_enum_cmp", enum_order),
            $(
                (concat!("gin_extract_value_", $name), extract_value),
                (concat!("gin_extract_query_", $name), |s, c| extract_query(s, c, &$kind)),
                (concat!("gin_compare_prefix_", $name), compare_prefix),
            )*
        ]
    };
}

fn numeric_order(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    compare_with_first(s, c, "numeric_cmp", |v| Ok(v.as_bytes()?.is_empty()))
}

fn enum_order(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    compare_with_first(s, c, "enum_cmp", |v| Ok(v.as_oid()? == Oid(0)))
}

const FUNCTIONS: &[(&str, PgFn)] = functions!(
    "int2": INT2, "int4": INT4, "int8": INT8, "float4": FLOAT4, "float8": FLOAT8, "money": MONEY, "oid": OID,
    "timestamp": TIMESTAMP, "timestamptz": TIMESTAMPTZ, "time": TIME, "timetz": TIMETZ, "date": DATE,
    "interval": INTERVAL, "macaddr": MACADDR, "macaddr8": MACADDR8, "inet": ADDRESS, "cidr": ADDRESS, "text": TEXT,
    "bpchar": BPCHAR, "char": CHAR, "bytea": BYTEA, "bit": BIT, "varbit": BIT, "numeric": NUMERIC, "anyenum": ENUM,
    "uuid": UUID, "name": NAME, "bool": BOOL
);
