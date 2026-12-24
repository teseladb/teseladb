//! The class of `tsvector` for GiST and its type of keys, `gtsvector`: the check sums of the lexemes of a row or, when they
//! are many and in the pages above, the bits they set. Translated from utils/adt/tsgistidx.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, OpclassOptions,
    PLACEHOLDER, Support, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::signature::{Signatures, split};
use crate::fts::query::execute::{Check, Flags, Places, Ternary};
use crate::fts::query::{Operand, Query, crc};
use crate::fts::vector::Vector;

/// The bytes of a signature, when the index does not say them, and those it can say.
const LENGTH: i32 = 124;
const LENGTHS: std::ops::RangeInclusive<i32> = 1..=2024;

/// The most bytes of a key with check sums, counting the eight before them in the reference.
const MOST_BYTES: usize = 510;
const HEADER: usize = 8;

/// How much it matters that both pages of a split have as many keys.
const BALANCE: f64 = 0.1;

/// The first byte of a key.
const SUMS: u8 = 1;
const BITS: u8 = 2;
const ALL: u8 = 4;

#[derive(Clone, Debug, PartialEq)]
enum Key {
    /// The check sums, in order.
    Sums(Vec<i32>),
    Bits(Vec<u8>),
    /// A signature with every bit.
    All,
}

fn set(bits: &mut [u8], sum: i32) {
    let bit = sum as u32 as usize % (bits.len() * 8);
    bits[bit / 8] |= 1 << (bit % 8);
}

fn ones(bits: &[u8]) -> i32 {
    bits.iter().map(|b| b.count_ones() as i32).sum()
}

fn different(a: &[u8], b: &[u8]) -> i32 {
    a.iter().zip(b).map(|(a, b)| (a ^ b).count_ones() as i32).sum()
}

impl Key {
    fn read(key: &Datum) -> SqlResult<Key> {
        let broken = || SqlError::new(states::DATA_CORRUPTED, "a gtsvector is not complete");
        let (flags, data) = key.as_bytes()?.split_first().ok_or_else(broken)?;
        Ok(match *flags {
            SUMS => {
                let (sums, _) = data.as_chunks::<4>();
                Key::Sums(sums.iter().map(|b| i32::from_le_bytes(*b)).collect())
            }
            flags if flags & ALL != 0 => Key::All,
            _ if data.is_empty() => return Err(broken()),
            _ => Key::Bits(data.to_vec()),
        })
    }

    fn to_datum(&self) -> Datum {
        let mut bytes = Vec::new();
        match self {
            Key::Sums(sums) => {
                bytes.push(SUMS);
                sums.iter().for_each(|sum| bytes.extend(sum.to_le_bytes()));
            }
            Key::Bits(bits) => {
                bytes.push(BITS);
                bytes.extend(bits);
            }
            Key::All => bytes.push(BITS | ALL),
        }
        bytes.into()
    }

    /// The same as a signature.
    fn signed(self, length: usize) -> Key {
        match self {
            Key::Sums(sums) => {
                let mut bits = vec![0; length];
                sums.iter().for_each(|sum| set(&mut bits, *sum));
                Key::Bits(bits)
            }
            other => other,
        }
    }

    /// How many bits are different in two signatures of `length` bytes.
    fn distance(&self, other: &Key, length: usize) -> i32 {
        match (self, other) {
            (Key::Bits(a), Key::Bits(b)) => different(a, b),
            (Key::Bits(bits), _) | (_, Key::Bits(bits)) => (length * 8) as i32 - ones(bits),
            _ => 0,
        }
    }
}

/// The length of the signatures of the index.
fn length<T>(support: &Support<T>) -> usize {
    let given = support.options.as_ref().and_then(|made| made.downcast_ref::<usize>());
    given.copied().unwrap_or(LENGTH as usize)
}

fn options(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<OpclassOptions>(call)?;
    let mut data = support.set();
    let length = data.only_integer("siglen", LENGTH, LENGTHS)? as usize;
    data.made = Some(Rc::new(length));
    Ok(Some(PLACEHOLDER))
}

fn input(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let message = "cannot accept a value of type gtsvector";
    Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message))
}

fn output(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let text = match Key::read(call.arg(0)?)? {
        Key::Sums(sums) => format!("{} unique words", sums.len()),
        Key::All => "all true bits".to_owned(),
        Key::Bits(bits) => {
            let set = ones(&bits);
            format!("{set} true bits, {} false bits", (bits.len() * 8) as i32 - set)
        }
    };
    Ok(Some(Datum::text(text)))
}

fn compress(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistEntry>(call)?;
    let length = length(&support);
    let mut entry = support.set();
    if entry.leaf {
        let mut sums: Vec<i32> = Vector::new(&entry.key)?.iter().map(|l| crc(l.word)).collect();
        sums.sort_unstable();
        sums.dedup();
        let is_long = HEADER + sums.len() * 4 > MOST_BYTES;
        let key = Key::Sums(sums);
        entry.key = if is_long { key.signed(length) } else { key }.to_datum();
    } else if let Key::Bits(bits) = Key::read(&entry.key)?
        && bits.iter().all(|b| *b == 0xff)
    {
        entry.key = Key::All.to_datum();
    }
    Ok(Some(PLACEHOLDER))
}

fn decompress(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    context::<GistEntry>(call)?;
    Ok(Some(PLACEHOLDER))
}

impl Check for Key {
    fn check(
        &mut self,
        _: &mut Session,
        _: usize,
        word: &Operand<&[u8]>,
        _: Option<&mut Places>,
    ) -> SqlResult<Ternary> {
        let possible = match self {
            // The check sum of a word says nothing of how it starts.
            _ if word.prefix => true,
            Key::Sums(sums) => sums.binary_search(&word.crc).is_ok(),
            Key::Bits(bits) => {
                let bit = word.crc as u32 as usize % (bits.len() * 8);
                bits[bit / 8] & 1 << (bit % 8) != 0
            }
            Key::All => true,
        };
        Ok(if possible { Ternary::Maybe } else { Ternary::No })
    }
}

fn consistent(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(call)?;
    let mut data = support.set();
    data.recheck = true;
    let query = Query::new(call.arg(1)?)?;
    if query.is_empty() {
        return Ok(Some(false.into()));
    }
    let mut key = Key::read(&data.key)?;
    if key == Key::All {
        return Ok(Some(true.into()));
    }
    let flags = Flags { phrase_without_places: true, ..Flags::default() };
    Ok(Some((query.execute(s, flags, &mut key)? != Ternary::No).into()))
}

fn join(all: &mut Key, other: &Key) {
    match (all, other) {
        (Key::Bits(all), Key::Bits(other)) => {
            all.iter_mut().zip(other).for_each(|(all, other)| *all |= other);
        }
        (Key::Bits(all), Key::Sums(sums)) => sums.iter().for_each(|sum| set(all, *sum)),
        (all, Key::All) => *all = Key::All,
        _ => {}
    }
}

fn union(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistUnion>(call)?;
    let mut all = Key::Bits(vec![0; length(&support)]);
    for key in &support.get().entries {
        join(&mut all, &Key::read(key)?);
    }
    Ok(Some(all.to_datum()))
}

fn same(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let same = Key::read(call.arg(0)?)? == Key::read(call.arg(1)?)?;
    context::<GistSame>(call)?.set().same = same;
    Ok(Some(PLACEHOLDER))
}

fn penalty(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistPenalty>(call)?;
    let length = length(&support);
    let mut data = support.set();
    let (original, new) = (Key::read(&data.original)?, Key::read(&data.new)?);
    let of_row = matches!(new, Key::Sums(_));
    let distance = original.distance(&new.signed(length), length) as f32;
    // A row does not change a page that has every bit, but other pages are better for it.
    let bits = (length * 8) as f32;
    data.penalty = if of_row && original == Key::All { distance / (bits + 1.0) } else { distance };
    Ok(Some(PLACEHOLDER))
}

/// The keys of a page as signatures.
struct Keys {
    keys: Vec<Key>,
    length: usize,
}

impl Signatures for Keys {
    type Union = Key;

    fn distance(&self, a: usize, b: usize) -> i32 {
        self.keys[a].distance(&self.keys[b], self.length)
    }

    fn start(&self, n: usize) -> Key {
        self.keys[n].clone()
    }

    fn growth(&self, union: &Key, n: usize) -> i32 {
        union.distance(&self.keys[n], self.length)
    }

    fn join(&self, union: &mut Key, n: usize) {
        match (union, &self.keys[n]) {
            // The reference sets every bit and does not say that they are all there.
            (Key::Bits(bits), Key::All) => bits.fill(0xff),
            (union, key) => join(union, key),
        }
    }
}

fn pick_split(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistSplit>(call)?;
    let length = length(&support);
    let mut data = support.set();
    let keys = data.entries.iter().map(|key| Ok(Key::read(key)?.signed(length)));
    let keys = Keys { keys: keys.collect::<SqlResult<_>>()?, length };
    let [left, right] = split(&keys, keys.keys.len(), BALANCE);
    (data.left, data.left_key) = (left.0, Some(left.1.to_datum()));
    (data.right, data.right_key) = (right.0, Some(right.1.to_datum()));
    Ok(Some(PLACEHOLDER))
}

/// Adds the functions of the class and of its type.
pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("gtsvectorin", input),
        ("gtsvectorout", output),
        ("gtsvector_compress", compress),
        ("gtsvector_decompress", decompress),
        ("gtsvector_consistent", consistent),
        ("gtsvector_consistent_oldsig", consistent),
        ("gtsvector_union", union),
        ("gtsvector_same", same),
        ("gtsvector_penalty", penalty),
        ("gtsvector_picksplit", pick_split),
        ("gtsvector_options", options),
    ]);
}
