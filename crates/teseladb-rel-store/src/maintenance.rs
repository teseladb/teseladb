//! What a table leaves behind and how it is freed (FR-012).

use std::rc::Rc;

use teseladb_keys::rel::{TABLE_LEN, TableSpace, split, tag};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlResult};

use crate::key::corrupted;
use crate::kv::{Expect, KvHandle, KvSource, KvWrite, ReadAt, ScanOpts, Span, WriteBatch};
use crate::temp::discard;

/// The table whose keys are the notes of what to free. No relation has it.
const NOTES: u32 = 0;
/// The part of a note about a whole table.
const WHOLE: u32 = 0;
/// The part of the notes about whole databases, which are with what all of them share.
const DATABASES: u32 = 1;

/// Keys that nobody will read once the transaction that says so is committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Garbage {
    /// The table.
    pub space: TableSpace,
    /// One of its parts, or all of it.
    pub part: Option<u32>,
}

impl Garbage {
    /// The key of the note. A note of the rows of a table laid out by number is written in full, as `ROWS` is 0.
    fn key(self) -> Vec<u8> {
        let mut key = TableSpace { table: NOTES, ..self.space }.part(WHOLE);
        key.extend_from_slice(&self.space.table.to_be_bytes());
        if let Some(part) = self.part {
            key.extend_from_slice(&part.to_be_bytes());
        }
        key
    }

    fn read(key: &[u8]) -> SqlResult<Garbage> {
        let bad = || corrupted("a note of what to free");
        let (space, _, rest) = split(key).ok_or_else(bad)?;
        let (table, part) = rest.split_first_chunk::<4>().ok_or_else(bad)?;
        let part = match part {
            [] => None,
            part => Some(u32::from_be_bytes(part.try_into().map_err(|_| bad())?)),
        };
        let space = TableSpace { table: u32::from_be_bytes(*table), ..space };
        Ok(Garbage { space, part })
    }

    fn span(self) -> Span {
        let (start, end) = match self.part {
            Some(part) => self.space.part_span(part),
            None => self.space.span(),
        };
        Span { start, end }
    }
}

/// Writes down, in the transaction, some keys to free when it is committed.
pub fn note(source: &Rc<dyn KvSource>, s: &mut Session, garbage: Garbage) -> SqlResult<()> {
    if discard(s, &garbage.span())? {
        return Ok(());
    }
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    let mut batch = WriteBatch { at, ..WriteBatch::default() };
    batch.put(garbage.key(), vec![tag::RECORD]);
    kv.borrow_mut().write(batch)?;
    Ok(())
}

/// Frees what the committed transactions left in a database, and gives how many notes there were. `at` is outside any
/// transaction, at a mark no reader is behind of: who read those keys has finished. The background work of a node calls
/// it.
pub fn sweep(kv: &KvHandle, database: u32, at: ReadAt) -> SqlResult<usize> {
    let notes = TableSpace { database, table: NOTES };
    debug_assert_eq!(notes.prefix().len(), TABLE_LEN);
    let span = Span::prefix(notes.part(WHOLE));
    let mut cursor = kv.borrow_mut().scan(span, at, ScanOpts::default())?;
    let mut count = 0;
    while let Some((key, _)) = cursor.next()? {
        kv.borrow_mut().clear(Garbage::read(&key)?.span())?;
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.delete(key);
        kv.borrow_mut().write(batch)?;
        count += 1;
    }
    Ok(count)
}

/// The keys of a database.
pub fn database_span(database: u32) -> Span {
    let mut prefix = TableSpace { database, table: 0 }.prefix();
    prefix.truncate(TABLE_LEN - size_of::<u32>());
    Span::prefix(prefix)
}

/// The note that says that the keys of a database are to be freed, written at a moment: its key and its value. Whoever
/// makes the database commits it before the first of those keys, and takes it out in the transaction that makes the
/// database be there: one that stops halfway leaves the note.
pub fn database_note(database: u32, now: i64) -> (Vec<u8>, Vec<u8>) {
    let mut key = TableSpace { database: 0, table: NOTES }.part(DATABASES);
    key.extend_from_slice(&database.to_be_bytes());
    (key, [&[tag::RECORD], &now.to_be_bytes()[..]].concat())
}

/// Frees the databases noted before a moment, and gives how many they were. It is run in a transaction, which takes the
/// notes out: those that another transaction has are of databases that are being made, and stay.
pub fn sweep_databases(kv: &KvHandle, at: ReadAt, before: i64) -> SqlResult<usize> {
    let bad = || corrupted("a note of what to free");
    let span = Span::prefix(TableSpace { database: 0, table: NOTES }.part(DATABASES));
    let mut cursor = kv.borrow_mut().scan(span, at, ScanOpts::default())?;
    let mut count = 0;
    while let Some((key, note)) = cursor.next()? {
        let (_, _, database) = split(&key).ok_or_else(bad)?;
        let database = u32::from_be_bytes(database.try_into().map_err(|_| bad())?);
        let written = note.bytes.get(1..).and_then(|b| b.try_into().ok()).ok_or_else(bad)?;
        if i64::from_be_bytes(written) >= before {
            continue;
        }
        let mut batch = WriteBatch { at, wait: WaitPolicy::Skip, ..WriteBatch::default() };
        batch.add(key, None, Expect::Version(note.version));
        if matches!(kv.borrow_mut().write(batch)?, KvWrite::Done(_)) {
            kv.borrow_mut().clear(database_span(database))?;
            count += 1;
        }
    }
    Ok(count)
}

/// What was done to a table, for the statistics of its use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// `VACUUM`, without `FULL`.
    Vacuum,
    /// `ANALYZE`, also when nobody asked for it.
    Analyze {
        /// Whether nobody did.
        auto: bool,
    },
}

/// Who is told of what was done to a table: whoever keeps the views about the use of the tables (036) fills it. In a slot
/// of the session.
#[derive(Clone, Copy, Debug, Default)]
pub struct Report(pub Option<fn(&mut Session, Oid, Work)>);

/// Tells what was done to a table.
pub fn report(s: &mut Session, table: Oid, work: Work) {
    if let Some(tell) = s.slot::<Report>().0 {
        tell(s, table, work);
    }
}
