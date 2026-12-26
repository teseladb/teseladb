//! The numbers of the rows and of the values apart. A session takes them from the ranges by blocks, that grow while it
//! goes on writing, and the ones it does not use are lost.

use std::cell::RefCell;

use teseladb_keys::rel::{COUNTERS, TableSpace};
use teseladb_rel_core::{HashMap, Session, SqlResult};

use crate::kv::{KvHandle, ReadAt};

const FIRST_BLOCK: u64 = 32;
const LARGEST_BLOCK: u64 = 4096;

/// What is counted in a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Counter {
    /// The writes of its rows, which give `ctid`.
    Rows,
    /// The values kept apart.
    Values,
    /// The changes of its rows, for the statistics.
    Changes,
}

/// How many rows the sessions of a core have changed of each table: those they have not told yet, and those they have. They
/// tell them together: many that change a few each would keep them all for themselves, and nobody would see the statistics
/// grow old.
#[derive(Default)]
pub(crate) struct Changed(RefCell<HashMap<TableSpace, (u64, u64)>>);

/// The changes are told when they are so many and one in so many of those that were: the cores together have fewer to tell
/// than what makes the statistics of the smallest table old.
const FIRST_TOLD: u64 = 8;
const TOLD_FOR_ONE: u64 = 16;
/// The tables a core counts for: with more it starts again, and what it had not told of each is lost.
const MOST_TABLES: usize = 10_000;

impl Changed {
    /// Counts some changes, and gives those to tell now.
    pub(super) fn count(&self, space: TableSpace, count: u64) -> Option<u64> {
        let mut tables = self.0.borrow_mut();
        if tables.len() >= MOST_TABLES && !tables.contains_key(&space) {
            tables.clear();
        }
        let (pending, told) = tables.entry(space).or_default();
        *pending += count;
        if *pending < FIRST_TOLD.max(*told / TOLD_FOR_ONE) {
            return None;
        }
        *told += *pending;
        Some(std::mem::take(pending))
    }
}

/// The numbers a session has for itself.
#[derive(Default)]
struct Blocks(HashMap<(TableSpace, Counter), Block>);

#[derive(Clone, Copy, Default)]
struct Block {
    next: u64,
    end: u64,
    size: u64,
}

fn key(space: TableSpace, counter: Counter) -> Vec<u8> {
    let mut key = space.part(COUNTERS);
    key.push(counter as u8);
    key
}

/// How many times the rows of a table have changed, but for those that the cores have not told yet.
pub fn changes(kv: &KvHandle, space: TableSpace) -> SqlResult<u64> {
    kv.borrow_mut().counted(&key(space, Counter::Changes))
}

/// The same for some tables, or a little more, in one read.
pub fn changes_at_most(kv: &KvHandle, spaces: &[TableSpace], at: ReadAt) -> SqlResult<Vec<u64>> {
    let keys: Vec<_> = spaces.iter().map(|space| key(*space, Counter::Changes)).collect();
    kv.borrow_mut().counted_at_most(&keys, at)
}

/// Counts changes of rows, also if their transaction is undone.
pub(crate) fn count_changes(
    changed: &Changed,
    kv: &KvHandle,
    space: TableSpace,
    count: usize,
) -> SqlResult<()> {
    let Some(count) = changed.count(space, count as u64) else { return Ok(()) };
    kv.borrow_mut().reserve(&key(space, Counter::Changes), count).map(|_| ())
}

/// A number nobody else has.
pub fn next_number(
    s: &mut Session,
    kv: &KvHandle,
    space: TableSpace,
    counter: Counter,
) -> SqlResult<u64> {
    let held = s.slot::<Blocks>().0.get(&(space, counter)).copied().unwrap_or_default();
    let block = if held.next < held.end {
        held
    } else {
        let size = (held.size * 2).clamp(FIRST_BLOCK, LARGEST_BLOCK);
        let next = kv.borrow_mut().reserve(&key(space, counter), size)?;
        Block { next, end: next + size, size }
    };
    let number = block.next;
    let block = Block { next: number + 1, ..block };
    s.slot::<Blocks>().0.insert((space, counter), block);
    Ok(number)
}
