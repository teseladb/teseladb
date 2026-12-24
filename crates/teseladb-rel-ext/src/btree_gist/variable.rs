//! The types whose values are of any length. The key of a row is its value, and that of a page the least of its values and the
//! greatest one, which some types shorten. Translated from contrib/btree_gist/btree_utils_var.c and from the file of each
//! type of the reference (see NOTICE).

use std::cmp::Ordering;

use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, PLACEHOLDER, context,
};
use teseladb_rel_core::{
    Datum, FnCall, FnInfo, FnState, Oid, PgFn, Session, SqlError, SqlResult, states,
};
use teseladb_rel_data::support::sort::try_sort;
use teseladb_rel_types::numeric::{self, Numeric};
use teseladb_rel_types::support::Arg;

use super::strategy;

/// A type of the index.
pub(super) struct Kind {
    /// The function that compares two values.
    order: &'static str,
    /// The function that compares what the pages have.
    page_order: &'static str,
    /// Whether the keys of the pages are shortened, so that they are only the start of a value.
    shortens: bool,
    /// Whether the values are of letters, and not of bytes.
    letters: bool,
    /// What a page has of a value.
    to_page: Option<fn(&Datum) -> SqlResult<Datum>>,
}

pub(super) const TEXT: Kind = Kind {
    order: "bttextcmp",
    page_order: "bttextcmp",
    shortens: false,
    letters: true,
    to_page: None,
};
pub(super) const BPCHAR: Kind = Kind { order: "bpcharcmp", page_order: "bpcharcmp", ..TEXT };
pub(super) const BYTEA: Kind = Kind {
    order: "byteacmp",
    page_order: "byteacmp",
    shortens: true,
    letters: false,
    to_page: None,
};
pub(super) const NUMERIC: Kind =
    Kind { order: "numeric_cmp", page_order: "numeric_cmp", shortens: false, ..BYTEA };
pub(super) const BIT: Kind = Kind { order: "bitcmp", to_page: Some(only_bits), ..BYTEA };

/// The bytes of a string of bits without its length, up to a multiple of four.
fn only_bits(value: &Datum) -> SqlResult<Datum> {
    let mut bytes = teseladb_rel_types::bit::View::read(value)?.bytes.to_vec();
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    Ok(Datum::bytes(bytes))
}

/// The key of a row, with only `lower`, or that of a page. In the index, each value goes after its length.
#[derive(Clone)]
struct Key {
    lower: Datum,
    upper: Option<Datum>,
}

impl Key {
    fn read(key: &Datum) -> SqlResult<Key> {
        fn value(bytes: &[u8]) -> Option<(Datum, &[u8])> {
            let (length, rest) = bytes.split_first_chunk()?;
            let (value, rest) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
            Some((Datum::bytes(value), rest))
        }
        let read = |bytes| {
            let (lower, rest) = value(bytes)?;
            if rest.is_empty() {
                return Some(Key { lower, upper: None });
            }
            let (upper, rest) = value(rest)?;
            rest.is_empty().then_some(Key { lower, upper: Some(upper) })
        };
        let wrong = || SqlError::new(states::DATA_CORRUPTED, "a key of an index is not well made");
        read(key.as_bytes()?).ok_or_else(wrong)
    }

    fn to_datum(&self) -> SqlResult<Datum> {
        let mut out = Vec::new();
        for value in [Some(&self.lower), self.upper.as_ref()].into_iter().flatten() {
            let bytes = value.as_bytes()?;
            let length = u32::try_from(bytes.len()).map_err(|_| too_long())?;
            out.extend_from_slice(&length.to_le_bytes());
            out.extend_from_slice(bytes);
        }
        Ok(Datum::bytes(out))
    }

    fn upper(&self) -> &Datum {
        self.upper.as_ref().unwrap_or(&self.lower)
    }
}

#[cold]
fn too_long() -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "a key of an index is too long")
}

/// The key that a page starts with, from that of a row or of another page.
fn of_page(key: Key, kind: &Kind) -> SqlResult<Key> {
    if key.upper.is_some() {
        return Ok(key);
    }
    let lower = match kind.to_page {
        Some(to_page) => to_page(&key.lower)?,
        None => key.lower,
    };
    Ok(Key { upper: Some(lower.clone()), lower })
}

/// The comparisons of a call.
struct Order<'a> {
    rows: PgFn,
    pages: PgFn,
    collation: Oid,
    info: &'a FnInfo,
    state: FnState,
}

impl<'a> Order<'a> {
    fn new(s: &Session, c: &FnCall<'a>, kind: &Kind) -> SqlResult<Order<'a>> {
        let find = |name: &str| {
            let missing = || SqlError::internal(format!("function {name} is missing"));
            s.functions().get(name).ok_or_else(missing)
        };
        Ok(Order {
            rows: find(kind.order)?,
            pages: find(kind.page_order)?,
            collation: c.collation,
            info: c.info,
            state: FnState::default(),
        })
    }

    fn with(&mut self, s: &mut Session, f: PgFn, a: &Datum, b: &Datum) -> SqlResult<Ordering> {
        let args = [Some(a.clone()), Some(b.clone())];
        let (collation, info) = (self.collation, self.info);
        let mut call = FnCall { args: &args, collation, info, state: &mut self.state };
        Ok(f(s, &mut call)?.map_or(Ok(0), |order| order.as_i32())?.cmp(&0))
    }

    fn rows(&mut self, s: &mut Session, a: &Datum, b: &Datum) -> SqlResult<Ordering> {
        self.with(s, self.rows, a, b)
    }

    fn pages(&mut self, s: &mut Session, a: &Datum, b: &Datum) -> SqlResult<Ordering> {
        self.with(s, self.pages, a, b)
    }

    /// The key that has those of two pages.
    fn join(&mut self, s: &mut Session, page: Key, new: &Key) -> SqlResult<Key> {
        let mut joined = page;
        if self.pages(s, &joined.lower, &new.lower)?.is_gt() {
            joined.lower = new.lower.clone();
        }
        if self.pages(s, joined.upper(), new.upper())?.is_lt() {
            joined.upper = Some(new.upper().clone());
        }
        Ok(joined)
    }

    fn join_all(&mut self, s: &mut Session, keys: &[Key]) -> SqlResult<Key> {
        let (first, rest) =
            keys.split_first().ok_or_else(|| SqlError::internal("a page without keys"))?;
        rest.iter().try_fold(first.clone(), |all, key| self.join(s, all, key))
    }
}

/// How many bytes the two ends of a page start with in common.
fn common(key: &Key, kind: &Kind) -> SqlResult<usize> {
    if kind.letters {
        let (a, b) = (key.lower.as_str()?, key.upper().as_str()?);
        return Ok(a
            .chars()
            .zip(b.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum());
    }
    let (a, b) = (key.lower.as_bytes()?, key.upper().as_bytes()?);
    Ok(a.iter().zip(b).take_while(|(a, b)| a == b).count())
}

/// The key with a byte more than some.
fn shortened(key: &Key, bytes: usize) -> SqlResult<Key> {
    let start = |value: &Datum| -> SqlResult<Datum> {
        let value = value.as_bytes()?;
        Ok(Datum::bytes(&value[..value.len().min(bytes + 1)]))
    };
    Ok(Key { lower: start(&key.lower)?, upper: Some(start(key.upper())?) })
}

type Answer = SqlResult<Option<Datum>>;

pub(super) fn compress(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistEntry>(c)?;
    let mut entry = support.set();
    if entry.leaf {
        entry.key = Key { lower: entry.key.clone(), upper: None }.to_datum()?;
    }
    Ok(Some(PLACEHOLDER))
}

pub(super) fn fetch(_: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistEntry>(c)?;
    let mut entry = support.set();
    entry.key = Key::read(&entry.key)?.lower;
    Ok(Some(PLACEHOLDER))
}

pub(super) fn consistent(s: &mut Session, c: &mut FnCall<'_>, kind: &Kind) -> Answer {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = false;
    let mut order = Order::new(s, c, kind)?;
    let (key, query, number) = (Key::read(&data.key)?, c.arg(1)?, c.arg_i16(2)?);
    if data.leaf {
        let order = order.rows(s, query, &key.lower)?;
        return Ok(Some(strategy::meets(number, order.reverse()).into()));
    }
    let own;
    let query = match kind.to_page {
        Some(to_page) => {
            own = to_page(query)?;
            &own
        }
        None => query,
    };
    if number == strategy::NOT_EQUAL {
        // A page with one value alone that is the one asked for has none of the others.
        let one = !kind.shortens
            && order.pages(s, query, &key.lower)?.is_eq()
            && order.pages(s, query, key.upper())?.is_eq();
        return Ok(Some((!one).into()));
    }
    let between = match number {
        strategy::LESS | strategy::LESS_EQUAL => order.pages(s, query, &key.lower)?.is_ge(),
        strategy::EQUAL => {
            order.pages(s, query, &key.lower)?.is_ge()
                && order.pages(s, query, key.upper())?.is_le()
        }
        strategy::GREATER | strategy::GREATER_EQUAL => order.pages(s, query, key.upper())?.is_le(),
        _ => return Ok(Some(false.into())),
    };
    let query = query.as_bytes()?;
    let starts = || -> SqlResult<bool> {
        Ok(query.starts_with(key.lower.as_bytes()?) || query.starts_with(key.upper().as_bytes()?))
    };
    Ok(Some((between || kind.shortens && starts()?).into()))
}

pub(super) fn union(s: &mut Session, c: &mut FnCall<'_>, kind: &Kind) -> Answer {
    let support = context::<GistUnion>(c)?;
    let data = support.get();
    let read = |key| of_page(Key::read(key)?, kind);
    let keys: Vec<Key> = data.entries.iter().map(read).collect::<SqlResult<_>>()?;
    let mut key = Order::new(s, c, kind)?.join_all(s, &keys)?;
    if kind.shortens {
        key = shortened(&key, common(&key, kind)? + 1)?;
    }
    key.to_datum().map(Some)
}

pub(super) fn same(s: &mut Session, c: &mut FnCall<'_>, kind: &Kind) -> Answer {
    let mut order = Order::new(s, c, kind)?;
    let (a, b) = (Key::read(c.arg(0)?)?, Key::read(c.arg(1)?)?);
    let same = order.pages(s, &a.lower, &b.lower)?.is_eq()
        && order.pages(s, a.upper(), b.upper())?.is_eq();
    context::<GistSame>(c)?.set().same = same;
    Ok(Some(PLACEHOLDER))
}

/// The penalty is greater the fewer letters the values of the page start with in common, and then the farther the next ones
/// are.
pub(super) fn penalty(s: &mut Session, c: &mut FnCall<'_>, kind: &Kind) -> Answer {
    let support = context::<GistPenalty>(c)?;
    let mut data = support.set();
    data.penalty = 0.0;
    let mut order = Order::new(s, c, kind)?;
    let page = of_page(Key::read(&data.original)?, kind)?;
    let new = of_page(Key::read(&data.new)?, kind)?;
    let (lower, upper) = (page.lower.as_bytes()?, page.upper().as_bytes()?);
    if lower.is_empty() && upper.is_empty() {
        return Ok(Some(PLACEHOLDER));
    }
    let inside = (order.pages(s, &new.lower, &page.lower)?.is_ge()
        || new.lower.as_bytes()?.starts_with(lower))
        && (order.pages(s, new.upper(), page.upper())?.is_le()
            || new.upper().as_bytes()?.starts_with(upper));
    if inside {
        return Ok(Some(PLACEHOLDER));
    }
    let joined = order.join(s, page.clone(), &new)?;
    let (before, after) = (common(&page, kind)?, common(&joined, kind)?);
    let worse = if after < before {
        (before - after) as f64
    } else {
        let next = |value: &[u8]| i32::from(value.get(after).copied().unwrap_or(0));
        let apart = (next(lower) - next(joined.lower.as_bytes()?)).abs()
            + (next(joined.upper().as_bytes()?) - next(upper)).abs();
        f64::from(apart) / 256.0
    };
    let share = (worse / (before + 1) as f64) as f32;
    data.penalty = (f32::MIN_POSITIVE + share) * (f32::MAX / 2.0);
    Ok(Some(PLACEHOLDER))
}

/// That of numbers is by how much the page grows.
pub(super) fn numeric_penalty(s: &mut Session, c: &mut FnCall<'_>) -> Answer {
    let support = context::<GistPenalty>(c)?;
    let mut data = support.set();
    let page = Key::read(&data.original)?;
    let joined = Order::new(s, c, &NUMERIC)?.join(s, page.clone(), &Key::read(&data.new)?)?;
    let size = |key: &Key| numeric::sub(&Numeric::read(key.upper())?, &Numeric::read(&key.lower)?);
    let (before, after) = (size(&page)?, size(&joined)?);
    let grown = numeric::sub(&after, &before)?;
    let share = if after.is_nan() {
        if before.is_nan() { 0.0 } else { 1.0 }
    } else if grown.is_nan() || grown.signum() > 0 {
        f32::MIN_POSITIVE + numeric::div(&grown, &after)?.to_f64() as f32
    } else {
        0.0
    };
    data.penalty = if share > 0.0 { share * (f32::MAX / 2.0) } else { share };
    Ok(Some(PLACEHOLDER))
}

/// Puts the lower half in a page and the upper one in the other.
pub(super) fn picksplit(s: &mut Session, c: &mut FnCall<'_>, kind: &Kind) -> Answer {
    let support = context::<GistSplit>(c)?;
    let mut data = support.set();
    let mut order = Order::new(s, c, kind)?;
    let read = |key| of_page(Key::read(key)?, kind);
    let keys: Vec<Key> = data.entries.iter().map(read).collect::<SqlResult<_>>()?;
    let sorted = try_sort((0..keys.len()).collect(), |a: &usize, b: &usize| {
        let (a, b) = (&keys[*a], &keys[*b]);
        match order.pages(s, &a.lower, &b.lower)? {
            Ordering::Equal => order.pages(s, a.upper(), b.upper()),
            other => Ok(other),
        }
    })?;
    let (left, right) = sorted.split_at(sorted.len() / 2);
    let half = |places: &[usize]| places.iter().map(|i| keys[*i].clone()).collect::<Vec<_>>();
    let mut ends = [order.join_all(s, &half(left))?, order.join_all(s, &half(right))?];
    if kind.shortens {
        let most = common(&ends[0], kind)?.max(common(&ends[1], kind)?) + 1;
        ends = [shortened(&ends[0], most)?, shortened(&ends[1], most)?];
    }
    data.left_key = Some(ends[0].to_datum()?);
    data.right_key = Some(ends[1].to_datum()?);
    (data.left, data.right) = (left.to_vec(), right.to_vec());
    Ok(Some(PLACEHOLDER))
}
