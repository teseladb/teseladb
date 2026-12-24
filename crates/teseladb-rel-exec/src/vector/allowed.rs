//! The functions a part of a plan can use when it works on columns (D-258): a closed list, by the name of the function in the
//! table of functions and the types of its arguments. A test compares each one with the function of the types.
//!
//! A function that fails for some values can be here with any error: the part then runs again by rows, which gives the
//! error of the reference or none (see `vector`).

use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::ids::{pg_collation, pg_language};
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};

use Storage::{Bool, Bytes, Char, Float4, Float8, Int2, Int4, Int8};

/// How two values are compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

/// What works out a function over columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kernel {
    /// Integers, identifiers, booleans and bytes.
    Compare(Order),
    /// Floats, among which a NaN is equal to another and greater than the rest, and the two zeros are equal.
    CompareFloats(Order),
    /// Integers, in the type of the result.
    Arith(Arith),
    Floats(Arith),
    Negate,
    /// To the type of the result.
    Cast,
}

/// What a comparison asks of the collation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Collates {
    Nothing,
    /// Equal texts have the same bytes.
    Deterministic,
    /// The order is that of the bytes.
    ByBytes,
}

/// A function of the list.
#[derive(Debug)]
pub(crate) struct Allowed {
    pub name: &'static str,
    pub args: &'static [Storage],
    pub result: Storage,
    pub kernel: Kernel,
    pub collates: Collates,
}

impl Allowed {
    /// Whether it fails for some values.
    pub fn fails(&self) -> bool {
        match self.kernel {
            Kernel::Arith(_) | Kernel::Floats(_) => true,
            Kernel::Negate => !matches!(self.result, Float4 | Float8),
            Kernel::Cast => {
                matches!((self.args[0], self.result), (Int4 | Int8, Int2) | (Int8, Int4))
            }
            Kernel::Compare(_) | Kernel::CompareFloats(_) => false,
        }
    }
}

const fn entry(
    name: &'static str,
    args: &'static [Storage],
    result: Storage,
    kernel: Kernel,
) -> Allowed {
    Allowed { name, args, result, kernel, collates: Collates::Nothing }
}

macro_rules! compare {
    ($kernel:ident, $a:expr, $b:expr, $prefix:literal) => {
        &[
            entry(concat!($prefix, "eq"), &[$a, $b], Bool, Kernel::$kernel(Order::Eq)),
            entry(concat!($prefix, "ne"), &[$a, $b], Bool, Kernel::$kernel(Order::Ne)),
            entry(concat!($prefix, "lt"), &[$a, $b], Bool, Kernel::$kernel(Order::Lt)),
            entry(concat!($prefix, "le"), &[$a, $b], Bool, Kernel::$kernel(Order::Le)),
            entry(concat!($prefix, "gt"), &[$a, $b], Bool, Kernel::$kernel(Order::Gt)),
            entry(concat!($prefix, "ge"), &[$a, $b], Bool, Kernel::$kernel(Order::Ge)),
        ]
    };
}

macro_rules! arith {
    ($kernel:ident, $a:expr, $b:expr, $result:expr, $prefix:literal) => {
        &[
            entry(concat!($prefix, "pl"), &[$a, $b], $result, Kernel::$kernel(Arith::Add)),
            entry(concat!($prefix, "mi"), &[$a, $b], $result, Kernel::$kernel(Arith::Sub)),
            entry(concat!($prefix, "mul"), &[$a, $b], $result, Kernel::$kernel(Arith::Mul)),
            entry(concat!($prefix, "div"), &[$a, $b], $result, Kernel::$kernel(Arith::Div)),
        ]
    };
}

const fn text(name: &'static str, order: Order, collates: Collates) -> Allowed {
    Allowed { name, args: &[Bytes, Bytes], result: Bool, kernel: Kernel::Compare(order), collates }
}

/// The list.
pub(crate) static ALLOWED: &[&[Allowed]] = &[
    compare!(Compare, Int2, Int2, "int2"),
    compare!(Compare, Int4, Int4, "int4"),
    compare!(Compare, Int8, Int8, "int8"),
    compare!(Compare, Int2, Int4, "int24"),
    compare!(Compare, Int4, Int2, "int42"),
    compare!(Compare, Int2, Int8, "int28"),
    compare!(Compare, Int8, Int2, "int82"),
    compare!(Compare, Int4, Int8, "int48"),
    compare!(Compare, Int8, Int4, "int84"),
    compare!(Compare, Storage::Oid, Storage::Oid, "oid"),
    compare!(Compare, Bool, Bool, "bool"),
    compare!(Compare, Char, Char, "char"),
    compare!(Compare, Int4, Int4, "date_"),
    compare!(Compare, Int8, Int8, "time_"),
    compare!(Compare, Int8, Int8, "timestamp_"),
    compare!(Compare, Int8, Int8, "cash_"),
    compare!(Compare, Bytes, Bytes, "bytea"),
    compare!(Compare, Bytes, Bytes, "uuid_"),
    compare!(CompareFloats, Float4, Float4, "float4"),
    compare!(CompareFloats, Float8, Float8, "float8"),
    compare!(CompareFloats, Float4, Float8, "float48"),
    compare!(CompareFloats, Float8, Float4, "float84"),
    &[
        text("texteq", Order::Eq, Collates::Deterministic),
        text("textne", Order::Ne, Collates::Deterministic),
        text("text_lt", Order::Lt, Collates::ByBytes),
        text("text_le", Order::Le, Collates::ByBytes),
        text("text_gt", Order::Gt, Collates::ByBytes),
        text("text_ge", Order::Ge, Collates::ByBytes),
        entry("enum_eq", &[Storage::Oid, Storage::Oid], Bool, Kernel::Compare(Order::Eq)),
        entry("enum_ne", &[Storage::Oid, Storage::Oid], Bool, Kernel::Compare(Order::Ne)),
    ],
    arith!(Arith, Int2, Int2, Int2, "int2"),
    arith!(Arith, Int4, Int4, Int4, "int4"),
    arith!(Arith, Int8, Int8, Int8, "int8"),
    arith!(Arith, Int2, Int4, Int4, "int24"),
    arith!(Arith, Int4, Int2, Int4, "int42"),
    arith!(Arith, Int2, Int8, Int8, "int28"),
    arith!(Arith, Int8, Int2, Int8, "int82"),
    arith!(Arith, Int4, Int8, Int8, "int48"),
    arith!(Arith, Int8, Int4, Int8, "int84"),
    arith!(Floats, Float4, Float4, Float4, "float4"),
    arith!(Floats, Float8, Float8, Float8, "float8"),
    arith!(Floats, Float4, Float8, Float8, "float48"),
    arith!(Floats, Float8, Float4, Float8, "float84"),
    &[
        entry("int2mod", &[Int2, Int2], Int2, Kernel::Arith(Arith::Rem)),
        entry("int4mod", &[Int4, Int4], Int4, Kernel::Arith(Arith::Rem)),
        entry("int8mod", &[Int8, Int8], Int8, Kernel::Arith(Arith::Rem)),
        entry("int2um", &[Int2], Int2, Kernel::Negate),
        entry("int4um", &[Int4], Int4, Kernel::Negate),
        entry("int8um", &[Int8], Int8, Kernel::Negate),
        entry("float4um", &[Float4], Float4, Kernel::Negate),
        entry("float8um", &[Float8], Float8, Kernel::Negate),
        entry("i2toi4", &[Int2], Int4, Kernel::Cast),
        entry("i4toi2", &[Int4], Int2, Kernel::Cast),
        entry("int28", &[Int2], Int8, Kernel::Cast),
        entry("int48", &[Int4], Int8, Kernel::Cast),
        entry("int82", &[Int8], Int2, Kernel::Cast),
        entry("int84", &[Int8], Int4, Kernel::Cast),
        entry("i2tof", &[Int2], Float4, Kernel::Cast),
        entry("i4tof", &[Int4], Float4, Kernel::Cast),
        entry("i8tof", &[Int8], Float4, Kernel::Cast),
        entry("i2tod", &[Int2], Float8, Kernel::Cast),
        entry("i4tod", &[Int4], Float8, Kernel::Cast),
        entry("i8tod", &[Int8], Float8, Kernel::Cast),
        entry("ftod", &[Float4], Float8, Kernel::Cast),
    ],
];

/// How the state of an aggregate is worked out over a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reduce {
    /// A count, which starts at 0.
    Count,
    /// A sum of small integers in a `bigint`, null without values.
    Sum,
    /// The count and the sum of small integers, in an array.
    Pair,
    /// The count and the sum of `bigint`, with 128 bits, in a state of its own.
    Wide,
    Max,
    Min,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
}

/// A function that adds a row to the state of an aggregate.
#[derive(Debug)]
pub(crate) struct Transition {
    pub name: &'static str,
    /// The type of its argument: `None` for any or for none.
    pub arg: Option<Storage>,
    pub reduce: Reduce,
}

const fn transition(name: &'static str, arg: Storage, reduce: Reduce) -> Transition {
    Transition { name, arg: Some(arg), reduce }
}

/// The aggregates of the list, by their transition function.
pub(crate) static TRANSITIONS: &[Transition] = &[
    Transition { name: "int8inc", arg: None, reduce: Reduce::Count },
    Transition { name: "int8inc_any", arg: None, reduce: Reduce::Count },
    transition("int2_sum", Int2, Reduce::Sum),
    transition("int4_sum", Int4, Reduce::Sum),
    transition("int2_avg_accum", Int2, Reduce::Pair),
    transition("int4_avg_accum", Int4, Reduce::Pair),
    transition("int8_avg_accum", Int8, Reduce::Wide),
    transition("int2larger", Int2, Reduce::Max),
    transition("int4larger", Int4, Reduce::Max),
    transition("int8larger", Int8, Reduce::Max),
    transition("oidlarger", Storage::Oid, Reduce::Max),
    transition("date_larger", Int4, Reduce::Max),
    transition("time_larger", Int8, Reduce::Max),
    transition("timestamp_larger", Int8, Reduce::Max),
    transition("cashlarger", Int8, Reduce::Max),
    transition("int2smaller", Int2, Reduce::Min),
    transition("int4smaller", Int4, Reduce::Min),
    transition("int8smaller", Int8, Reduce::Min),
    transition("oidsmaller", Storage::Oid, Reduce::Min),
    transition("date_smaller", Int4, Reduce::Min),
    transition("time_smaller", Int8, Reduce::Min),
    transition("timestamp_smaller", Int8, Reduce::Min),
    transition("cashsmaller", Int8, Reduce::Min),
    transition("booland_statefunc", Bool, Reduce::And),
    transition("boolor_statefunc", Bool, Reduce::Or),
    transition("int2and", Int2, Reduce::BitAnd),
    transition("int4and", Int4, Reduce::BitAnd),
    transition("int8and", Int8, Reduce::BitAnd),
    transition("int2or", Int2, Reduce::BitOr),
    transition("int4or", Int4, Reduce::BitOr),
    transition("int8or", Int8, Reduce::BitOr),
    transition("int2xor", Int2, Reduce::BitXor),
    transition("int4xor", Int4, Reduce::BitXor),
    transition("int8xor", Int8, Reduce::BitXor),
];

/// The name of a function in the table of functions, when it is one of those.
pub(crate) fn internal_name(s: &mut Session, function: Oid) -> SqlResult<Option<std::rc::Rc<str>>> {
    let info = s.function(function)?;
    let plain = info.language == pg_language::INTERNALLANGUAGE_ID && !info.returns_set;
    Ok(plain.then(|| info.source.clone()))
}

/// The function of the list a call of `function` in this collation is, if it is one.
pub(crate) fn find(
    s: &mut Session,
    function: Oid,
    args: &[Storage],
    collation: Oid,
) -> SqlResult<Option<&'static Allowed>> {
    let Some(name) = internal_name(s, function)? else { return Ok(None) };
    let same = |a: &&Allowed| *a.name == *name && a.args == args;
    let Some(found) = ALLOWED.iter().copied().flatten().find(same) else { return Ok(None) };
    let fits = match found.collates {
        Collates::Nothing => true,
        Collates::Deterministic => is_deterministic(s, collation)?,
        Collates::ByBytes => is_by_bytes(s, collation),
    };
    Ok(fits.then_some(found))
}

fn is_deterministic(s: &mut Session, collation: Oid) -> SqlResult<bool> {
    match s.lookup(CacheId::Colloid, &[collation.into()])? {
        Some(row) => row.bool(pg_collation::COLLISDETERMINISTIC),
        None => Ok(false),
    }
}

/// Whether the order of a collation is that of the bytes. One the session cannot order by is left to the rows, which give the
/// error.
fn is_by_bytes(s: &mut Session, collation: Oid) -> bool {
    let SortKeys(key) = *s.slot::<SortKeys>();
    key(s, collation, "").is_ok_and(|key| key == SortKey::Bytes)
}
