//! The class of operators for GiST of the paths. A row has its path, and a page the first and the last of its rows and a
//! signature with a bit for each of their labels.

use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSplit, GistUnion, OpclassOptions, PLACEHOLDER,
    context,
};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};
use teseladb_rel_types::collation::Locale;

use super::label::{self, Wanted};
use super::lquery::Pattern;
use super::path::{compare, distance, levels};
use super::{Test, pattern, patterns, text_query};
use crate::condition::Condition;
use crate::signature::{self, Class, Signature};
use crate::support::{IntOption, database_locale};

const CLASS: Class =
    Class { length: IntOption { name: "siglen", default: 8, min: 4, max: 2024 }, balance: 0.0 };

/// The first byte of the key of a row. That of a page is a zero, the start of a length.
const PATH: u8 = 1;

enum Key<'a> {
    Path(&'a str),
    Page { first: &'a str, last: &'a str, signature: Signature },
}

fn broken() -> SqlError {
    SqlError::internal("a key of ltree is broken")
}

fn text(bytes: &[u8]) -> SqlResult<&str> {
    std::str::from_utf8(bytes).map_err(|_| broken())
}

impl Key<'_> {
    /// Takes a key apart. That of a page is `length(u32) · first path · length(u32) · last path · signature`.
    fn read(key: &Datum) -> SqlResult<Key<'_>> {
        let bytes = key.as_bytes()?;
        if let Some((&PATH, path)) = bytes.split_first() {
            return text(path).map(Key::Path);
        }
        let (first, rest) = read_path(bytes)?;
        let (last, signature) = read_path(rest)?;
        Ok(Key::Page { first, last, signature: Signature::read(&Datum::bytes(signature))? })
    }

    fn first(&self) -> &str {
        match self {
            Key::Path(path) => path,
            Key::Page { first, .. } => first,
        }
    }

    fn last(&self) -> &str {
        match self {
            Key::Path(path) => path,
            Key::Page { last, .. } => last,
        }
    }
}

fn read_path(bytes: &[u8]) -> SqlResult<(&str, &[u8])> {
    let (length, rest) = bytes.split_first_chunk().ok_or_else(broken)?;
    let length = u32::from_be_bytes(*length) as usize;
    let (path, rest) = rest.split_at_checked(length).ok_or_else(broken)?;
    Ok((text(path)?, rest))
}

fn page(first: &str, last: &str, signature: Signature) -> SqlResult<Datum> {
    let mut out = Vec::with_capacity(16 + first.len() + last.len());
    for path in [first, last] {
        out.extend_from_slice(&(path.len() as u32).to_be_bytes());
        out.extend_from_slice(path.as_bytes());
    }
    out.extend_from_slice(signature.compress().to_datum().as_bytes()?);
    Ok(out.into())
}

pub(super) fn options(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    CLASS.options(c)?;
    let support = context::<OpclassOptions>(c)?;
    let options = support.get();
    let length = options.made.as_ref().and_then(|m| m.downcast_ref::<i32>());
    if length.is_some_and(|l| l % 4 != 0) {
        let message = "siglen value must be a multiple of 4";
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    Ok(Some(PLACEHOLDER))
}

pub(super) fn compress(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistEntry>(c)?;
    let mut entry = support.set();
    if entry.leaf {
        entry.key = [&[PATH], entry.key.as_bytes()?].concat().into();
    }
    Ok(Some(PLACEHOLDER))
}

/// The key of a page with these ones.
fn join<'a>(
    locale: &Locale,
    length: usize,
    keys: impl IntoIterator<Item = &'a Key<'a>>,
) -> SqlResult<Datum> {
    let mut bits = Signature::Bits(vec![0; length]);
    let mut ends: Option<(&str, &str)> = None;
    for key in keys {
        match key {
            Key::Path(path) => {
                let mut of_path = vec![0; length];
                sign(locale, &mut of_path, path);
                bits.join(&Signature::Bits(of_path));
            }
            Key::Page { signature, .. } => bits.join(signature),
        }
        let (first, last) = ends.unwrap_or((key.first(), key.last()));
        let sooner = compare(levels(key.first()), levels(first)) < 0;
        let later = compare(levels(key.last()), levels(last)) > 0;
        ends =
            Some((if sooner { key.first() } else { first }, if later { key.last() } else { last }));
    }
    let (first, last) = ends.ok_or_else(broken)?;
    page(first, last, bits)
}

/// Sets the bits of the labels of a path.
pub(super) fn sign(locale: &Locale, bits: &mut [u8], path: &str) {
    for label in levels(path) {
        let bit = bit(label::hash(locale, label), bits.len());
        signature::set(bits, bit);
    }
}

fn bit(hash: u32, length: usize) -> usize {
    hash as usize % (length * 8)
}

pub(super) fn union(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistUnion>(c)?;
    let data = support.get();
    let keys = data.entries.iter().map(Key::read).collect::<SqlResult<Vec<_>>>()?;
    join(&*database_locale(s)?, CLASS.length(&support), &keys).map(Some)
}

pub(super) fn penalty(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistPenalty>(c)?;
    let mut data = support.set();
    let penalty = {
        let (original, new) = (Key::read(&data.original)?, Key::read(&data.new)?);
        distance(original.first(), new.first()).max(0.0)
            + distance(new.last(), original.last()).max(0.0)
    };
    data.penalty = penalty;
    Ok(Some(PLACEHOLDER))
}

/// Leaves half of the keys, those that go first, in a page and the rest in the other.
pub(super) fn pick_split(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistSplit>(c)?;
    let (locale, length) = (database_locale(s)?, CLASS.length(&support));
    let mut data = support.set();
    let (left, right, left_key, right_key) = {
        let keys = data.entries.iter().map(Key::read).collect::<SqlResult<Vec<_>>>()?;
        let mut left: Vec<usize> = (0..keys.len()).collect();
        left.sort_by(|a, b| compare(levels(keys[*a].first()), levels(keys[*b].first())).cmp(&0));
        let right = left.split_off(keys.len() / 2);
        let key = |side: &[usize]| join(&locale, length, side.iter().map(|i| &keys[*i]));
        let (left_key, right_key) = (key(&left)?, key(&right)?);
        (left, right, left_key, right_key)
    };
    (data.left, data.right) = (left, right);
    (data.left_key, data.right_key) = (Some(left_key), Some(right_key));
    Ok(Some(PLACEHOLDER))
}

/// Whether the labels of some path of the pattern can be among those of a signature.
pub(super) fn may_match(locale: &Locale, signature: &Signature, pattern: &Pattern) -> bool {
    let Signature::Bits(bits) = signature else { return true };
    // A level that can have no labels proves nothing.
    pattern.levels.iter().filter(|l| !l.not && !l.variants.is_empty() && l.least() > 0).all(|l| {
        let hashes: Option<Vec<u32>> = l.variants.iter().map(|v| v.hash(locale)).collect();
        hashes.is_none_or(|h| h.iter().any(|h| signature::has(bits, bit(*h, bits.len()))))
    })
}

/// Whether the labels of a signature can meet a condition.
pub(super) fn may_meet(
    locale: &Locale,
    signature: &Signature,
    query: &Condition<Wanted>,
) -> SqlResult<bool> {
    let Signature::Bits(bits) = signature else { return Ok(true) };
    let has = |wanted: &Wanted| {
        wanted.hash(locale).is_none_or(|h| signature::has(bits, bit(h, bits.len())))
    };
    query.matches(has, false)
}

/// Whether a signature has every label of a path.
pub(super) fn may_have(locale: &Locale, signature: &Signature, path: &str) -> bool {
    let Signature::Bits(bits) = signature else { return true };
    levels(path).all(|l| signature::has(bits, bit(label::hash(locale, l), bits.len())))
}

pub(super) fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = false;
    let (query, number) = (c.arg(1)?, c.arg_i16(2)?);
    let key = Key::read(&data.key)?;
    if let 1..=5 = number {
        let query = query.as_str()?;
        let first = compare(levels(query), levels(key.first()));
        let last = compare(levels(query), levels(key.last()));
        let possible = match number {
            1 if data.leaf => first > 0,
            1 | 2 => first >= 0,
            3 => first >= 0 && last <= 0,
            5 if data.leaf => last < 0,
            _ => last <= 0,
        };
        return Ok(Some(possible.into()));
    }
    let test = Test::of(number)?;
    let (first, last, signature) = match &key {
        Key::Path(path) => return test.meets(s, path, query).map(|m| Some(m.into())),
        Key::Page { first, last, signature } => (levels(first), levels(last), signature),
    };
    let locale = database_locale(s)?;
    let may_be = |pattern: &Pattern| {
        let length = pattern.start().count();
        may_match(&locale, signature, pattern)
            && compare(first.clone().take(length), pattern.start()) <= 0
            && compare(last.clone().take(length), pattern.start()) >= 0
    };
    let possible = match test {
        // Some path above the query, or the query itself, is between both ends.
        Test::Ancestor => {
            let query = levels(query.as_str()?);
            (0..=query.clone().count()).any(|n| {
                compare(query.clone().take(n), first.clone()) >= 0
                    && compare(query.clone().take(n), last.clone()) <= 0
            })
        }
        Test::Descendant => {
            let query = levels(query.as_str()?);
            let length = query.clone().count();
            compare(query.clone(), first.take(length)) >= 0
                && compare(query, last.take(length)) <= 0
        }
        Test::Pattern => may_be(&*pattern(s, query)?),
        Test::AnyPattern => patterns(s, query)?.iter().any(|p| may_be(p)),
        Test::Text => may_meet(&locale, signature, &*text_query(s, query)?)?,
    };
    Ok(Some(possible.into()))
}
