//! The class of operators of trigrams for GiST: a row has its trigrams and a page a signature, some bits that the trigrams
//! of all its rows set.

use std::rc::Rc;

use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, OpclassOptions,
    PLACEHOLDER, Support, context,
};
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlResult};

use super::regexp::{self, Graph};
use super::trigram::{Trigram, generate, of_pattern, similarity};
use super::{Strategy, Threshold, unrecognized};
use crate::signature::{self, Signature, Splitter};
use crate::support::{IntOption, int_option};

/// The bytes of a signature.
const LENGTH: IntOption = IntOption { name: "siglen", default: 12, min: 1, max: 2024 };

/// The first byte of a key that has trigrams and not a signature.
const TRIGRAMS: u8 = 1;

enum Key {
    Trigrams(Vec<Trigram>),
    Signature(Signature),
}

impl Key {
    fn read(key: &Datum) -> SqlResult<Key> {
        let Some((&TRIGRAMS, data)) = key.as_bytes()?.split_first() else {
            return Signature::read(key).map(Key::Signature);
        };
        let (trigrams, _) = data.as_chunks::<3>();
        Ok(Key::Trigrams(trigrams.iter().copied().map(Trigram::from_bytes).collect()))
    }

    fn into_signature(self, length: usize) -> Signature {
        match self {
            Key::Trigrams(trigrams) => {
                let mut bits = vec![0; length];
                // The last bit is of no trigram.
                bits[length - 1] |= 0x80;
                trigrams.iter().for_each(|t| set(&mut bits, *t));
                Signature::Bits(bits)
            }
            Key::Signature(signature) => signature,
        }
    }
}

fn of_trigrams(trigrams: &[Trigram]) -> Datum {
    let bytes = trigrams.iter().flat_map(|t| t.bytes());
    [TRIGRAMS].into_iter().chain(bytes).collect::<Vec<u8>>().into()
}

/// How many bits of a signature are of trigrams.
fn width(length: usize) -> usize {
    length * 8 - 1
}

fn bit(trigram: Trigram, length: usize) -> usize {
    let [a, b, c] = trigram.bytes();
    u32::from_le_bytes([a, b, c, 0]) as usize % width(length)
}

fn set(bits: &mut [u8], trigram: Trigram) {
    signature::set(bits, bit(trigram, bits.len()));
}

fn has(bits: &[u8], trigram: Trigram) -> bool {
    signature::has(bits, bit(trigram, bits.len()))
}

/// The length of the signatures of the index.
fn length<T>(support: &Support<T>) -> usize {
    let given = support.options.as_ref().and_then(|o| o.downcast_ref::<i32>());
    given.copied().unwrap_or(LENGTH.default) as usize
}

pub(super) fn options(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<OpclassOptions>(c)?;
    let mut options = support.set();
    options.made = Some(Rc::new(int_option(&options.given, &LENGTH)?));
    Ok(Some(PLACEHOLDER))
}

pub(super) fn compress(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistEntry>(c)?;
    let mut entry = support.set();
    if entry.leaf {
        entry.key = of_trigrams(&generate(s, entry.key.as_str()?)?);
    } else if let Key::Signature(signature) = Key::read(&entry.key)? {
        entry.key = signature.compress().to_datum();
    }
    Ok(Some(PLACEHOLDER))
}

/// What a query looks for, kept from a key to the next: taking a query apart costs more than looking at a key.
struct Query {
    text: Datum,
    number: i16,
    collation: Oid,
    trigrams: Vec<Trigram>,
    /// The graph of a regular expression that has one.
    graph: Option<Rc<Graph>>,
}

#[derive(Default)]
struct LastQuery(Option<Rc<Query>>);

/// The query of a call, whose argument 1 is the text and 2 the strategy.
fn query(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Rc<Query>> {
    let (text, number, collation) = (c.arg(1)?, c.arg_i16(2)?, c.collation);
    let last = s.slot::<LastQuery>().0.clone();
    if let Some(last) =
        last.filter(|q| q.number == number && q.collation == collation && q.text == *text)
    {
        return Ok(last);
    }
    let value = text.as_str()?;
    let (trigrams, graph) = match Strategy::of(number)? {
        Strategy::Like => (of_pattern(s, value)?, None),
        Strategy::RegExp => match regexp::analyse(s, value, collation)? {
            Some((trigrams, graph)) if !trigrams.is_empty() => (trigrams, Some(graph)),
            _ => (Vec::new(), None),
        },
        _ => (generate(s, value)?, None),
    };
    let query = Rc::new(Query { text: text.clone(), number, collation, trigrams, graph });
    s.slot::<LastQuery>().0 = Some(query.clone());
    Ok(query)
}

/// The part of the trigrams of the query that the bits have.
fn share(trigrams: &[Trigram], bits: &[u8]) -> Option<f64> {
    let shared = trigrams.iter().filter(|t| has(bits, **t)).count();
    (!trigrams.is_empty()).then(|| shared as f64 / trigrams.len() as f64)
}

pub(super) fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let query = query(s, c)?;
    let strategy = Strategy::of(query.number)?;
    let mut data = support.set();
    let exact = strategy == Strategy::Alike(Threshold::Similarity);
    data.recheck = !exact;
    let wanted = &query.trigrams;
    // Whether the key has each trigram of the query. That of a page can say that it has one that it has not.
    let present = |has: &dyn Fn(Trigram) -> bool| wanted.iter().map(|t| has(*t)).collect();
    let possible = match (strategy, Key::read(&data.key)?) {
        (Strategy::Distance { .. }, _) => return Err(unrecognized(query.number)),
        (_, Key::Signature(Signature::All)) => true,
        (Strategy::Alike(threshold), Key::Trigrams(key)) => {
            f64::from(similarity(wanted, &key, !exact)) >= threshold.get(s)
        }
        (Strategy::Alike(threshold), Key::Signature(Signature::Bits(bits))) => {
            share(wanted, &bits).is_some_and(|share| share >= threshold.get(s))
        }
        (strategy, key) => {
            let present: Vec<bool> = match key {
                Key::Trigrams(key) => present(&|t| key.binary_search(&t).is_ok()),
                Key::Signature(Signature::Bits(bits)) => present(&|t| has(&bits, t)),
                Key::Signature(Signature::All) => Vec::new(),
            };
            match (strategy, &query.graph) {
                (Strategy::RegExp, Some(graph)) => graph.matches(&present),
                (Strategy::RegExp, None) => true,
                _ => present.iter().all(|p| *p),
            }
        }
    };
    Ok(Some(possible.into()))
}

pub(super) fn distance(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let number = c.arg_i16(2)?;
    let Strategy::Distance { exact } = Strategy::of(number)? else {
        return Err(unrecognized(number));
    };
    let query = query(s, c)?;
    let mut data = support.set();
    data.recheck = !exact;
    let distance = match Key::read(&data.key)? {
        Key::Trigrams(key) => 1.0 - f64::from(similarity(&query.trigrams, &key, !exact)),
        Key::Signature(Signature::All) => 0.0,
        Key::Signature(Signature::Bits(bits)) => {
            share(&query.trigrams, &bits).map_or(-1.0, |share| 1.0 - share)
        }
    };
    Ok(Some(distance.into()))
}

pub(super) fn union(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistUnion>(c)?;
    let length = length(&support);
    let data = support.get();
    let signatures = data.entries.iter().map(|key| match Key::read(key)? {
        Key::Signature(signature) => Ok(signature),
        Key::Trigrams(trigrams) => {
            let mut bits = vec![0; length];
            trigrams.iter().for_each(|t| set(&mut bits, *t));
            Ok(Signature::Bits(bits))
        }
    });
    let signatures = signatures.collect::<SqlResult<Vec<_>>>()?;
    Ok(Some(Signature::union(length, signatures).to_datum()))
}

pub(super) fn same(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    context::<GistSame>(c)?.set().same = c.arg_bytes(0)? == c.arg_bytes(1)?;
    Ok(Some(PLACEHOLDER))
}

pub(super) fn penalty(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistPenalty>(c)?;
    let length = length(&support);
    let mut data = support.set();
    let original = Key::read(&data.original)?.into_signature(length);
    let new = Key::read(&data.new)?;
    let of_row = matches!(new, Key::Trigrams(_));
    let distance = original.distance(&new.into_signature(length), width(length));
    // For a row, a page that has every bit costs less than one.
    let scale = if of_row && original == Signature::All { (width(length) + 1) as f32 } else { 1.0 };
    data.penalty = distance / scale;
    Ok(Some(PLACEHOLDER))
}

pub(super) fn pick_split(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistSplit>(c)?;
    let length = length(&support);
    let mut data = support.set();
    let keys = data.entries.iter().map(|k| Key::read(k).map(|k| k.into_signature(length)));
    let keys = keys.collect::<SqlResult<Vec<Signature>>>()?;
    let distance = |a: &Signature, b: &Signature| a.distance(b, width(length));
    let splitter =
        Splitter { waste: distance, growth: distance, join: Signature::join, balance: 0.1 };
    let [left, right] = splitter.split(&keys);
    data.left_key = Some(left.key.to_datum());
    data.right_key = Some(right.key.to_datum());
    (data.left, data.right) = (left.members, right.members);
    Ok(Some(PLACEHOLDER))
}
