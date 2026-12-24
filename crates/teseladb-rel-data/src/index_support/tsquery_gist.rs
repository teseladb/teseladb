//! The class of `tsquery` for GiST: 64 bits that say which words a query has. Translated from utils/adt/tsquery_gist.c of
//! the reference (see NOTICE).

use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, PLACEHOLDER, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlResult};

use super::signature::{Signatures, split};
use crate::fts::query::{Item, Query};

const CONTAINS: i16 = 7;
const CONTAINED_BY: i16 = 8;

/// How much it matters that both pages of a split have as many keys.
const BALANCE: f64 = 0.05;

/// The signature of a query.
fn sign(query: &Datum) -> SqlResult<u64> {
    let words = Query::new(query)?.items().map(|item| match item {
        Item::Operand(word) => 1 << (word.crc as u32 % u64::BITS),
        Item::Operator { .. } => 0,
    });
    Ok(words.fold(0, |all, bit| all | bit))
}

fn read(key: &Datum) -> SqlResult<u64> {
    Ok(key.as_i64()? as u64)
}

fn compress(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistEntry>(call)?;
    let mut entry = support.set();
    if entry.leaf {
        entry.key = (sign(&entry.key)? as i64).into();
    }
    Ok(Some(PLACEHOLDER))
}

fn consistent(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(call)?;
    let mut data = support.set();
    data.recheck = true;
    let (key, query) = (read(&data.key)?, sign(call.arg(1)?)?);
    // The number was wider in the old declaration.
    let strategy = match call.arg(2)? {
        Datum::Int4(number) => *number as i16,
        _ => call.arg_i16(2)?,
    };
    let both = key & query;
    Ok(Some(
        match strategy {
            CONTAINS if data.leaf => both == query,
            CONTAINED_BY if data.leaf => both == key,
            CONTAINS | CONTAINED_BY => both != 0,
            _ => false,
        }
        .into(),
    ))
}

fn union(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistUnion>(call)?;
    let mut all = 0;
    for key in &support.get().entries {
        all |= read(key)?;
    }
    Ok(Some((all as i64).into()))
}

fn same(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let same = call.arg_i64(0)? == call.arg_i64(1)?;
    context::<GistSame>(call)?.set().same = same;
    Ok(Some(PLACEHOLDER))
}

fn penalty(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistPenalty>(call)?;
    let mut data = support.set();
    data.penalty = (read(&data.original)? ^ read(&data.new)?).count_ones() as f32;
    Ok(Some(PLACEHOLDER))
}

struct Keys(Vec<u64>);

impl Signatures for Keys {
    type Union = u64;

    fn distance(&self, a: usize, b: usize) -> i32 {
        self.growth(&self.0[a], b)
    }

    fn start(&self, n: usize) -> u64 {
        self.0[n]
    }

    fn growth(&self, union: &u64, n: usize) -> i32 {
        (union ^ self.0[n]).count_ones() as i32
    }

    fn join(&self, union: &mut u64, n: usize) {
        *union |= self.0[n];
    }
}

fn pick_split(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistSplit>(call)?;
    let mut data = support.set();
    let keys = Keys(data.entries.iter().map(read).collect::<SqlResult<_>>()?);
    let [left, right] = split(&keys, keys.0.len(), BALANCE);
    (data.left, data.left_key) = (left.0, Some((left.1 as i64).into()));
    (data.right, data.right_key) = (right.0, Some((right.1 as i64).into()));
    Ok(Some(PLACEHOLDER))
}

/// Adds the functions of the class.
pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("gtsquery_compress", compress),
        ("gtsquery_consistent", consistent),
        ("gtsquery_consistent_oldsig", consistent),
        ("gtsquery_union", union),
        ("gtsquery_same", same),
        ("gtsquery_penalty", penalty),
        ("gtsquery_picksplit", pick_split),
    ]);
}
