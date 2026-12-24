//! The bytes of a program and of what it gives.

use teseladb_keys::rel::row::Kind;
use teseladb_types::{DecodeError, Decoder, Encoder};

use super::{Call, Filter, MAX_DEPTH, Order, Output, Page, Program, Side, State, Test};

type Decoded<T> = Result<T, DecodeError>;

const ORDERS: [Order; 4] = [Order::Signed, Order::Unsigned, Order::Float, Order::Bytes];
const TESTS: [Test; 6] = [
    Test::Less,
    Test::LessOrEqual,
    Test::Equal,
    Test::NotEqual,
    Test::GreaterOrEqual,
    Test::Greater,
];
/// The kinds whose code says all.
const KINDS: [Kind; 10] = [
    Kind::Bool,
    Kind::Char,
    Kind::Int2,
    Kind::Int4,
    Kind::Uint4,
    Kind::Int8,
    Kind::Float4,
    Kind::Float8,
    Kind::Var,
    Kind::InKey,
];
const FIXED: u8 = 10;

fn put_all<T>(e: &mut Encoder, items: &[T], mut put: impl FnMut(&mut Encoder, &T)) {
    e.var(items.len() as u64);
    items.iter().for_each(|i| put(e, i));
}

/// Every item takes a byte at least, so a count past the bytes that are left ends at the first one that is missing.
fn get_all<T>(
    d: &mut Decoder<'_>,
    mut get: impl FnMut(&mut Decoder<'_>) -> Decoded<T>,
) -> Decoded<Vec<T>> {
    let n = d.var()?;
    let mut out = Vec::new();
    for _ in 0..n {
        out.push(get(d)?);
    }
    Ok(out)
}

fn put_opt<T>(e: &mut Encoder, item: Option<&T>, put: impl FnOnce(&mut Encoder, &T)) {
    e.bool(item.is_some());
    if let Some(i) = item {
        put(e, i);
    }
}

fn get_opt<T>(
    d: &mut Decoder<'_>,
    get: impl FnOnce(&mut Decoder<'_>) -> Decoded<T>,
) -> Decoded<Option<T>> {
    if d.bool()? { get(d).map(Some) } else { Ok(None) }
}

fn put_opt_bytes(e: &mut Encoder, bytes: Option<&[u8]>) {
    e.bool(bytes.is_some());
    if let Some(bytes) = bytes {
        e.bytes(bytes);
    }
}

fn get_bytes(d: &mut Decoder<'_>) -> Decoded<Vec<u8>> {
    d.bytes().map(<[u8]>::to_vec)
}

fn put_column(e: &mut Encoder, column: &u16) {
    e.var(u64::from(*column));
}

fn get_column(d: &mut Decoder<'_>) -> Decoded<u16> {
    let offset = d.position();
    u16::try_from(d.var()?).map_err(|_| DecodeError::InvalidValue { offset })
}

fn get_one<T: Copy>(d: &mut Decoder<'_>, all: &[T]) -> Decoded<T> {
    let offset = d.position();
    all.get(usize::from(d.u8()?)).copied().ok_or(DecodeError::InvalidValue { offset })
}

fn put_kind(e: &mut Encoder, kind: &Kind) {
    match (kind, KINDS.iter().position(|k| k == kind)) {
        (_, Some(code)) => e.u8(code as u8),
        (Kind::Fixed(width), None) => e.u8(FIXED).var(u64::from(*width)),
        (_, None) => unreachable!("every kind without a width is among those with a code"),
    };
}

fn get_kind(d: &mut Decoder<'_>) -> Decoded<Kind> {
    let offset = d.position();
    match d.u8()? {
        FIXED => get_column(d).map(Kind::Fixed),
        code => KINDS.get(usize::from(code)).copied().ok_or(DecodeError::InvalidValue { offset }),
    }
}

fn put_filter(e: &mut Encoder, filter: &Filter) {
    match filter {
        Filter::All(all) => {
            e.u8(0);
            put_all(e, all, put_filter);
        }
        Filter::Any(all) => {
            e.u8(1);
            put_all(e, all, put_filter);
        }
        Filter::Not(filter) => {
            e.u8(2);
            put_filter(e, filter);
        }
        Filter::IsNull(column) => {
            e.u8(3);
            put_column(e, column);
        }
        Filter::Compare(column, order, test, side) => {
            e.u8(4);
            put_column(e, column);
            e.u8(*order as u8).u8(*test as u8);
            match side {
                Side::Column(other) => {
                    e.u8(0);
                    put_column(e, other);
                }
                Side::Value(value) => {
                    e.u8(1).bytes(value);
                }
            }
        }
    }
}

fn get_filter(d: &mut Decoder<'_>, depth: usize) -> Decoded<Filter> {
    let offset = d.position();
    let bad = DecodeError::InvalidValue { offset };
    if depth >= MAX_DEPTH {
        return Err(bad);
    }
    Ok(match d.u8()? {
        0 => Filter::All(get_all(d, |d| get_filter(d, depth + 1))?),
        1 => Filter::Any(get_all(d, |d| get_filter(d, depth + 1))?),
        2 => Filter::Not(Box::new(get_filter(d, depth + 1)?)),
        3 => Filter::IsNull(get_column(d)?),
        4 => {
            let (column, order, test) = (get_column(d)?, get_one(d, &ORDERS)?, get_one(d, &TESTS)?);
            let side = match d.u8()? {
                0 => Side::Column(get_column(d)?),
                1 => Side::Value(get_bytes(d)?),
                _ => return Err(bad),
            };
            Filter::Compare(column, order, test, side)
        }
        _ => return Err(bad),
    })
}

fn put_call(e: &mut Encoder, call: &Call) {
    let (code, column, order) = match call {
        Call::Rows => (0, None, None),
        Call::Count(column) => (1, Some(column), None),
        Call::Sum(column) => (2, Some(column), None),
        Call::Min(column, order) => (3, Some(column), Some(*order)),
        Call::Max(column, order) => (4, Some(column), Some(*order)),
    };
    e.u8(code);
    if let Some(column) = column {
        put_column(e, column);
    }
    if let Some(order) = order {
        e.u8(order as u8);
    }
}

fn get_call(d: &mut Decoder<'_>) -> Decoded<Call> {
    let offset = d.position();
    Ok(match d.u8()? {
        0 => Call::Rows,
        1 => Call::Count(get_column(d)?),
        2 => Call::Sum(get_column(d)?),
        3 => Call::Min(get_column(d)?, get_one(d, &ORDERS)?),
        4 => Call::Max(get_column(d)?, get_one(d, &ORDERS)?),
        _ => return Err(DecodeError::InvalidValue { offset }),
    })
}

fn put_state(e: &mut Encoder, state: &State) {
    match state {
        State::Count(n) => {
            e.u8(0).var(*n);
        }
        State::Sum(total, n) => {
            e.u8(1).u128(total.cast_unsigned()).var(*n);
        }
        State::Best(best) => {
            e.u8(2);
            put_opt_bytes(e, best.as_deref());
        }
    }
}

fn get_state(d: &mut Decoder<'_>) -> Decoded<State> {
    let offset = d.position();
    Ok(match d.u8()? {
        0 => State::Count(d.var()?),
        1 => State::Sum(d.u128()?.cast_signed(), d.var()?),
        2 => State::Best(get_opt(d, get_bytes)?),
        _ => return Err(DecodeError::InvalidValue { offset }),
    })
}

impl Program {
    /// Writes it.
    pub fn encode(&self, e: &mut Encoder) {
        put_all(e, &self.kinds, put_kind);
        put_opt(e, self.filter.as_ref(), put_filter);
        match &self.output {
            Output::Rows(columns) => {
                e.u8(0);
                put_opt(e, columns.as_ref(), |e, columns| put_all(e, columns, put_column));
            }
            Output::Groups { by, calls } => {
                e.u8(1);
                put_all(e, by, put_column);
                put_all(e, calls, put_call);
            }
        }
    }

    /// Reads one that can be done.
    ///
    /// # Errors
    ///
    /// The bytes are not one, or it cannot be done.
    pub fn decode(d: &mut Decoder<'_>) -> Decoded<Program> {
        let offset = d.position();
        let kinds = get_all(d, get_kind)?;
        let filter = get_opt(d, |d| get_filter(d, 0))?;
        let output = match d.u8()? {
            0 => Output::Rows(get_opt(d, |d| get_all(d, get_column))?),
            1 => Output::Groups { by: get_all(d, get_column)?, calls: get_all(d, get_call)? },
            _ => return Err(DecodeError::InvalidValue { offset }),
        };
        let program = Program { kinds, filter, output };
        if program.check() { Ok(program) } else { Err(DecodeError::InvalidValue { offset }) }
    }
}

impl Page {
    /// Writes it.
    pub fn encode(&self, e: &mut Encoder) {
        put_all(e, &self.rows, |e, (key, value, is_in)| {
            e.bytes(key).bytes(value).bool(*is_in);
        });
        put_all(e, &self.groups, |e, (group, states)| {
            put_all(e, group, |e, value| put_opt_bytes(e, value.as_deref()));
            put_all(e, states, put_state);
        });
        put_opt_bytes(e, self.next.as_deref());
    }

    /// Reads one.
    ///
    /// # Errors
    ///
    /// The bytes are not one.
    pub fn decode(d: &mut Decoder<'_>) -> Decoded<Page> {
        let rows = get_all(d, |d| Ok((get_bytes(d)?, get_bytes(d)?, d.bool()?)))?;
        let groups =
            get_all(d, |d| Ok((get_all(d, |d| get_opt(d, get_bytes))?, get_all(d, get_state)?)))?;
        Ok(Page { rows, groups, next: get_opt(d, get_bytes)? })
    }
}
