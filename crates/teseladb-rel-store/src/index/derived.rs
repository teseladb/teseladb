//! The rows of the indexes of a search in memory, which the sessions of a core share (038 FR-004). They come from the entries of
//! the ranges and only say which rows to read: each search first brings them to its snapshot with what changed since, and
//! what its transaction wrote is in them only while it looks.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_keys::Hlc;
use teseladb_keys::rel::PART_LEN;
use teseladb_rel_core::index_method::{SearchColumn, SearchRows};
use teseladb_rel_core::{Session, SqlResult};

use super::ranked::kept_rows;
use crate::heap::Reader;
use crate::kv::{Kept, See, Span, account};
use crate::table::{Index, entry_row};

/// The bytes a core keeps at most; the last index looked at stays even if it takes more.
const MOST_BYTES: u64 = 256 << 20;
/// The changes of an index remembered, for the snapshots from before them.
const MOST_CHANGES: usize = 4096;
/// How many times a search tries again because another one moved the rows ahead while it read.
const TRIES: usize = 4;

/// What an index was made with: another definition of it needs other rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    /// Its columns.
    pub columns: Vec<SearchColumn>,
    /// Its options.
    pub options: Vec<(String, String)>,
}

/// What the rows in memory of an index are and how they are made.
pub struct Rows<'a> {
    /// What it was made with.
    pub made: &'a Rc<Made>,
    /// Makes them, without any.
    pub empty: &'a dyn Fn() -> SqlResult<Box<dyn SearchRows>>,
    /// What they get of an entry.
    pub read: &'a dyn Fn(&mut Session, &[u8]) -> SqlResult<Vec<u8>>,
}

/// The key of a row and what the index has of it; `None` when it has nothing.
type Change = (Vec<u8>, Option<Vec<u8>>);

/// Keys that changed together.
struct Moved {
    /// The mark the rows went to.
    to: Hlc,
    keys: Vec<Vec<u8>>,
}

/// The rows of an index.
struct Shared {
    /// The first key of its entries.
    start: Vec<u8>,
    made: Rc<Made>,
    upto: Kept,
    rows: Box<dyn SearchRows>,
    bytes: u64,
    /// The changes since `since`, the oldest first.
    moved: VecDeque<Moved>,
    since: Hlc,
}

impl Shared {
    /// The keys that may have another value at a mark; `None` when they are not known any more.
    fn changed_after(&self, mark: Hlc) -> Option<Vec<Vec<u8>>> {
        if mark < self.since {
            return None;
        }
        let after = self.moved.iter().rev().take_while(|m| m.to > mark);
        Some(after.flat_map(|m| m.keys.iter().cloned()).collect())
    }

    /// Goes on to a later snapshot.
    fn go_on(&mut self, changes: Vec<Change>, upto: Kept) -> SqlResult<()> {
        self.upto = upto;
        if changes.is_empty() {
            return Ok(());
        }
        for (key, entry) in &changes {
            self.rows.put(key, entry.as_deref())?;
        }
        let keys = changes.into_iter().map(|(key, _)| key).collect();
        self.moved.push_back(Moved { to: upto.seen, keys });
        while self.moved.iter().map(|m| m.keys.len()).sum::<usize>() > MOST_CHANGES {
            if let Some(oldest) = self.moved.pop_front() {
                self.since = oldest.to;
            }
        }
        Ok(())
    }
}

/// The indexes a core has in memory, the last one looked at the last.
#[derive(Default)]
pub struct Derived(RefCell<Vec<Shared>>);

/// Looks in rows with some changes that are only for who looks.
fn with_changes<R>(
    rows: &mut dyn SearchRows,
    changes: &[Change],
    look: impl FnOnce(&dyn SearchRows) -> SqlResult<R>,
) -> SqlResult<SqlResult<R>> {
    let mut before = Vec::with_capacity(changes.len());
    for (key, entry) in changes {
        before.push((key, rows.entry(key)?));
        rows.put(key, entry.as_deref())?;
    }
    let found = look(rows);
    for (key, entry) in before.into_iter().rev() {
        rows.put(key, entry.as_deref())?;
    }
    Ok(found)
}

impl Derived {
    /// How many indexes there are.
    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Asks the rows of an index something, if they are here.
    fn of<R>(&self, start: &[u8], made: &Made, ask: impl FnOnce(&Shared) -> R) -> Option<R> {
        let all = self.0.borrow();
        all.iter().find(|one| one.start == start && *one.made == *made).map(ask)
    }

    /// Keeps the rows of an index in the place of those there were.
    fn keep(&self, one: Shared) {
        let mut all = self.0.borrow_mut();
        all.retain(|old| old.start != one.start);
        all.push(one);
        while all.len() > 1 && all.iter().map(|one| one.bytes).sum::<u64>() > MOST_BYTES {
            all.remove(0);
        }
    }

    /// Changes the rows of an index and looks in them. `None` when `is_ready` says they are not as they were.
    fn look<R>(
        &self,
        start: &[u8],
        is_ready: impl Fn(&Shared) -> bool,
        change: impl FnOnce(&mut Shared) -> SqlResult<()>,
        own: &[Change],
        look: impl FnOnce(&dyn SearchRows) -> SqlResult<R>,
    ) -> SqlResult<Option<R>> {
        let mut all = self.0.borrow_mut();
        let Some(at) = all.iter().position(|one| one.start == start && is_ready(one)) else {
            return Ok(None);
        };
        // It is out while it changes, so that rows left half changed are not kept.
        let mut one = all.remove(at);
        change(&mut one)?;
        one.rows.settle()?;
        one.bytes = one.rows.bytes();
        let found = with_changes(&mut *one.rows, own, look)?;
        drop(all);
        self.keep(one);
        found.map(Some)
    }
}

/// What changed in the entries of an index.
struct Read {
    changes: Vec<Change>,
    own: Vec<Change>,
    upto: Kept,
}

fn change_of(
    s: &mut Session,
    rows: &Rows<'_>,
    key: &[u8],
    entry: Option<&[u8]>,
) -> SqlResult<Change> {
    Ok(match entry {
        None => (key[PART_LEN..].to_vec(), None),
        Some(entry) => {
            let (row, kept) = entry_row(&key[PART_LEN..], entry)?;
            (row.to_vec(), Some((rows.read)(s, kept)?))
        }
    })
}

/// What changed since some rows were kept; `None` when the history does not say.
fn read(
    s: &mut Session,
    (reader, span): (&Reader, &Span),
    rows: &Rows<'_>,
    since: Kept,
) -> SqlResult<Option<Read>> {
    let changes = reader.kv.borrow_mut().changes(span.clone(), since, reader.at)?;
    let Some(mut changes) = changes else { return Ok(None) };
    let (mut others, mut own) = (Vec::new(), Vec::new());
    while let Some(change) = changes.next()? {
        s.check()?;
        let entry = change.value.as_ref().map(|v| &v.bytes[..]);
        let to = if change.own { &mut own } else { &mut others };
        to.push(change_of(s, rows, &change.key, entry)?);
    }
    account(s, &reader.kv);
    Ok(changes.upto().map(|upto| Read { changes: others, own, upto }))
}

/// Looks in the rows of an index as they are at the snapshot of a reader.
pub fn looking<R>(
    s: &mut Session,
    reader: &Reader,
    index: &Index,
    what: Rows<'_>,
    look: impl Fn(&dyn SearchRows) -> SqlResult<R>,
) -> SqlResult<R> {
    let span = Span::prefix(reader.table.space.part(index.part));
    let derived = reader.kv.borrow_mut().derived();
    let (mark, made) = (reader.at.mark, what.made);
    for _ in 0..TRIES {
        let Some(derived) = &derived else { break };
        let kept = derived.of(&span.start, made, |one| (one.upto, one.changed_after(mark)));
        let found = match kept {
            None => {
                let Some(read) = read(s, (reader, &span), &what, Kept::default())? else {
                    continue;
                };
                let mut rows = (what.empty)()?;
                for (key, entry) in &read.changes {
                    s.check()?;
                    rows.put(key, entry.as_deref())?;
                }
                if read.changes.is_empty() {
                    // Nothing to share: a table of the session, or one others have not filled yet.
                    return with_changes(&mut *rows, &read.own, &look)?;
                }
                // Another session may have made them meanwhile, and gone on.
                if derived.of(&span.start, made, |one| one.upto.seen > mark) == Some(true) {
                    return with_changes(&mut *rows, &read.own, &look)?;
                }
                let bytes = rows.bytes();
                derived.keep(Shared {
                    start: span.start.clone(),
                    made: made.clone(),
                    upto: read.upto,
                    rows,
                    bytes,
                    moved: VecDeque::new(),
                    since: read.upto.seen,
                });
                let same = |one: &Shared| one.upto == read.upto;
                derived.look(&span.start, same, |_| Ok(()), &read.own, &look)?
            }
            Some((upto, _)) if upto.seen <= mark => {
                let Some(read) = read(s, (reader, &span), &what, upto)? else {
                    derived.0.borrow_mut().retain(|one| one.start != span.start);
                    continue;
                };
                // What was read goes from a mark they had to this one, wherever they are now between both.
                let before = |one: &Shared| *one.made == **made && one.upto.seen <= mark;
                let Read { changes, own, upto } = read;
                derived.look(&span.start, before, |one| one.go_on(changes, upto), &own, &look)?
            }
            // They are of after the snapshot, and those keys are read at it.
            Some((upto, Some(keys))) => {
                // A transaction that had not ended when they were read may have committed since, before the snapshot.
                let now = Kept { from: upto.from.min(mark), seen: mark };
                let Some(read) = read(s, (reader, &span), &what, now)? else { break };
                let changed = at_mark(s, (reader, &span), &what, keys)?;
                let changed: Vec<Change> =
                    changed.into_iter().chain(read.changes).chain(read.own).collect();
                let same = |one: &Shared| *one.made == **made && one.upto == upto;
                derived.look(&span.start, same, |_| Ok(()), &changed, &look)?
            }
            Some((_, None)) => break,
        };
        if let Some(found) = found {
            return Ok(found);
        }
    }
    let mut rows = (what.empty)()?;
    let mut entries = kept_rows(reader, index)?;
    while let Some((key, entry)) = entries(s)? {
        rows.put(&key, Some(&(what.read)(s, &entry)?))?;
    }
    look(&*rows)
}

/// The entries of some rows at the snapshot of a reader.
fn at_mark(
    s: &mut Session,
    (reader, span): (&Reader, &Span),
    rows: &Rows<'_>,
    changed: Vec<Vec<u8>>,
) -> SqlResult<Vec<Change>> {
    let keys: Vec<Vec<u8>> =
        changed.iter().map(|row| [&span.start[..PART_LEN], row].concat()).collect();
    let values = reader.kv.borrow_mut().get_many(&keys, reader.at.seeing(See::Snapshot))?;
    account(s, &reader.kv);
    let entries = values.iter().map(|value| value.as_ref().map(|v| &v.bytes[..]));
    keys.iter().zip(entries).map(|(key, entry)| change_of(s, rows, key, entry)).collect()
}
