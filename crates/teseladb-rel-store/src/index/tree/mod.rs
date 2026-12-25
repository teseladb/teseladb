//! What GiST and SP-GiST have in common (FR-005). A tree is written whole and never changed: a change of a row leaves a
//! loose entry at the key of the row, which nobody else writes, so that two transactions never meet at the top of a
//! tree. An entry of a tree names the row by its hidden number too, which each change of the row renews, and with
//! another number it is no longer of that row. [`merge`] takes the loose entries to a tree.

pub mod search;

use std::rc::Rc;

use teseladb_keys::rel::{COUNTERS, TableSpace, put_varint, tag, take_varint};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult};

use super::gist::build::GistGrow;
use super::spgist::build::SpgGrow;
use super::{gist, spgist};
use crate::heap::Reader;
use crate::key::corrupted;
use crate::kv::{Expect, KvSource, KvWrite, ReadAt, ScanOpts, See, Span, WriteBatch};
use crate::maintenance::{Garbage, note};
use crate::scan::found::{Finder, Found, finder_of};
use crate::table::{Entry, Index, Method, ROW_IN_KEY, entry_row};

/// The kinds of key in the part of the index.
const HEAD: u8 = 0;
const LOOSE: u8 = 1;
/// The first of the parts that hold trees. Each one is used once.
const TREES: u32 = 0xFE00_0000;
/// The rows of a tree built in memory at once.
const MOST_ROWS: usize = 1 << 16;
/// The writes that go together.
const BATCH: usize = 256;
/// The loose entries worth a tree.
pub const LEAST_LOOSE: usize = 1000;

/// Some trees written together, each from its root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trees {
    /// The part of the table with their nodes.
    pub part: u32,
    /// How many rows they have.
    pub rows: u64,
    /// Their roots.
    pub roots: Vec<u64>,
}

/// The trees of an index, the last ones written at the end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Forest(pub Vec<Trees>);

impl Forest {
    fn write(&self) -> Vec<u8> {
        let mut out = vec![tag::RECORD];
        put_varint(self.0.len() as u64, &mut out);
        for trees in &self.0 {
            put_varint(u64::from(trees.part), &mut out);
            put_varint(trees.rows, &mut out);
            put_varint(trees.roots.len() as u64, &mut out);
            trees.roots.iter().for_each(|r| put_varint(*r, &mut out));
        }
        out
    }

    fn parse(bytes: &[u8]) -> Option<Forest> {
        let mut rest = bytes.strip_prefix(&[tag::RECORD])?;
        let count = take_varint(&mut rest)?;
        let mut out = Vec::new();
        for _ in 0..count {
            let part = u32::try_from(take_varint(&mut rest)?).ok()?;
            let rows = take_varint(&mut rest)?;
            let roots = take_varint(&mut rest)?;
            let roots = (0..roots).map(|_| take_varint(&mut rest)).collect::<Option<_>>()?;
            out.push(Trees { part, rows, roots });
        }
        rest.is_empty().then_some(Forest(out))
    }

    /// The trees of the index of a part, and what a write that changes them has to expect.
    pub fn read(reader: &Reader, part: u32) -> SqlResult<(Forest, Expect)> {
        let at = match reader.at.see {
            // Trees that nobody has committed have nothing that is not loose too.
            See::Dirty => reader.at.seeing(See::Latest),
            _ => reader.at,
        };
        let found = reader.kv.borrow_mut().get(&head(reader.table.space, part), at)?;
        let Some(found) = found else { return Ok((Forest::default(), Expect::Absent)) };
        let forest = Forest::parse(&found.bytes).ok_or_else(|| corrupted("the trees of an index"));
        Ok((forest?, Expect::Version(found.version)))
    }
}

fn head(space: TableSpace, part: u32) -> Vec<u8> {
    let mut key = space.part(part);
    key.push(HEAD);
    key
}

fn loose_prefix(space: TableSpace, index: &Index) -> Vec<u8> {
    let mut key = space.part(index.part);
    key.push(LOOSE);
    key
}

/// The key of a node.
pub fn node_key(space: TableSpace, part: u32, node: u64) -> Vec<u8> {
    let mut key = space.part(part);
    key.extend_from_slice(&node.to_be_bytes());
    key
}

/// Fails if an index does not take the values of a new row that is in it: its entry goes to the trees later, where the error
/// would be of who did not write it.
pub fn check(s: &mut Session, index: &Index, row: &Row) -> SqlResult<()> {
    let values = index.values(s, row, index.info.columns.len())?;
    match index.method {
        Method::Gist => gist::leaf_keys(s, index, values).map(drop),
        _ => spgist::check(s, index, values),
    }
}

/// The loose entry of a row.
pub fn entry(index: &Index, space: TableSpace, row_key: &[u8], number: u64) -> Entry {
    let mut key = loose_prefix(space, index);
    key.extend_from_slice(row_key);
    let mut value = vec![tag::ENTRY, ROW_IN_KEY];
    put_varint(row_key.len() as u64, &mut value);
    put_varint(number, &mut value);
    Entry { key, value, unique: false, ordered: false }
}

/// The keys of the rows with a loose entry, in order.
pub fn loose(reader: &Reader, index: &Index) -> SqlResult<Vec<Vec<u8>>> {
    let latest = reader.at.seeing(See::Latest);
    // While another transaction takes loose entries to a tree, its deletions are not seen yet as made.
    let moments =
        if reader.at.see == See::Dirty { vec![latest, reader.at] } else { vec![reader.at] };
    let mut out = Vec::new();
    for at in moments {
        let span = Span::prefix(loose_prefix(reader.table.space, index));
        let mut cursor = reader.kv.borrow_mut().scan(span, at, ScanOpts::default())?;
        while let Some((key, value)) = cursor.next()? {
            out.push(entry_row(&key, &value.bytes)?.0.to_vec());
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Writes the nodes of a part.
pub struct Nodes<'a> {
    reader: &'a Reader,
    part: u32,
    next: u64,
    batch: WriteBatch,
}

impl<'a> Nodes<'a> {
    fn new(reader: &'a Reader) -> SqlResult<Nodes<'a>> {
        let mut counter = reader.table.space.part(COUNTERS);
        counter.push(u8::MAX - 1);
        let part = TREES + reader.kv.borrow_mut().reserve(&counter, 1)? as u32;
        let batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
        Ok(Nodes { reader, part, next: 0, batch })
    }

    /// The number of a new node.
    pub fn number(&mut self) -> u64 {
        self.next += 1;
        self.next - 1
    }

    /// Writes a node.
    pub fn write(&mut self, node: u64, bytes: Vec<u8>) -> SqlResult<()> {
        self.batch.put(node_key(self.reader.table.space, self.part, node), bytes);
        if self.batch.ops.len() >= BATCH { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> SqlResult<()> {
        if self.batch.ops.is_empty() {
            return Ok(());
        }
        let next = WriteBatch { at: self.reader.at, ..WriteBatch::default() };
        self.reader.kv.borrow_mut().write(std::mem::replace(&mut self.batch, next))?;
        Ok(())
    }
}

/// A tree that grows in memory.
pub trait Grow {
    /// Adds a row, with the values of all the columns of the index.
    fn add(
        &mut self,
        s: &mut Session,
        row: (Vec<u8>, u64),
        values: Vec<Option<Datum>>,
    ) -> SqlResult<()>;
    /// Writes the tree, gives its root and leaves an empty one.
    fn finish(&mut self, s: &mut Session, nodes: &mut Nodes<'_>) -> SqlResult<u64>;
}

/// Writes trees with some rows.
pub struct Planter<'a> {
    index: Rc<Index>,
    nodes: Nodes<'a>,
    tree: Box<dyn Grow>,
    held: usize,
    trees: Trees,
}

impl<'a> Planter<'a> {
    fn new(s: &mut Session, reader: &'a Reader, index: &Rc<Index>) -> SqlResult<Planter<'a>> {
        let nodes = Nodes::new(reader)?;
        let tree: Box<dyn Grow> = match index.method {
            Method::Gist => Box::new(GistGrow::new(index.clone())),
            Method::Spgist => Box::new(SpgGrow::new(s, index.clone())?),
            _ => return Err(SqlError::internal("an index that is not a tree")),
        };
        let trees = Trees { part: nodes.part, ..Trees::default() };
        Ok(Planter { index: index.clone(), nodes, tree, held: 0, trees })
    }

    /// Adds a row, if it goes in the index.
    pub fn add(
        &mut self,
        s: &mut Session,
        (suffix, number): (&[u8], u64),
        row: &Row,
    ) -> SqlResult<()> {
        if !self.index.takes(s, row)? {
            return Ok(());
        }
        let values = self.index.values(s, row, self.index.info.columns.len())?;
        self.tree.add(s, (suffix.to_vec(), number), values)?;
        self.trees.rows += 1;
        self.held += 1;
        if self.held == MOST_ROWS { self.plant(s) } else { Ok(()) }
    }

    fn plant(&mut self, s: &mut Session) -> SqlResult<()> {
        if self.held > 0 {
            let root = self.tree.finish(s, &mut self.nodes)?;
            self.trees.roots.push(root);
            self.held = 0;
        }
        Ok(())
    }

    fn finish(mut self, s: &mut Session) -> SqlResult<Trees> {
        self.plant(s)?;
        self.nodes.flush()?;
        Ok(self.trees)
    }
}

/// Notes the trees of the index of a part to be freed.
pub fn discard(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    reader: &Reader,
    part: u32,
) -> SqlResult<()> {
    let space = reader.table.space;
    for trees in Forest::read(&reader.seeing(See::Latest), part)?.0.0 {
        note(source, s, Garbage { space, part: Some(trees.part) })?;
    }
    Ok(())
}

/// Fills an empty index with the rows that `rows` hands over.
pub fn fill(
    s: &mut Session,
    reader: &Reader,
    index: &Rc<Index>,
    rows: impl FnOnce(&mut Session, &mut Planter<'_>) -> SqlResult<()>,
) -> SqlResult<u64> {
    let mut planter = Planter::new(s, reader, index)?;
    rows(s, &mut planter)?;
    let trees = planter.finish(s)?;
    let count = trees.rows;
    let mut batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
    batch.put(head(reader.table.space, index.part), Forest(vec![trees]).write());
    reader.kv.borrow_mut().write(batch)?;
    Ok(count)
}

/// Adds to a planter the rows something finds, if they are still those of their entries.
fn move_rows(
    s: &mut Session,
    reader: &Reader,
    planter: &mut Planter<'_>,
    mut finder: Box<dyn Finder>,
) -> SqlResult<()> {
    loop {
        s.check()?;
        let mut found: Vec<Found> = Vec::with_capacity(BATCH);
        while found.len() < BATCH {
            match finder.next(s)? {
                Some(row) => found.push(row),
                None => break,
            }
        }
        if found.is_empty() {
            return Ok(());
        }
        let keys: Vec<_> = found.iter().map(|f| f.suffix.clone()).collect();
        let rows = reader.numbered(s, &keys)?;
        for (found, row) in found.into_iter().zip(rows) {
            if let Some((number, row)) = row
                && found.number.is_none_or(|n| n == number)
            {
                planter.add(s, (&found.suffix, number), &row.row)?;
            }
        }
    }
}

/// Takes the loose entries of an index to a tree, with the last trees that are not much larger, and gives how many they
/// were. The whole of it is what the snapshot sees, so it is right for every reader of what comes out. It leaves the index
/// as it is when there are few or when another transaction is doing it.
pub fn merge(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    reader: &Reader,
    index: &Rc<Index>,
    least: Option<usize>,
) -> SqlResult<usize> {
    let reader = Reader { columns: None, ..reader.seeing(See::Snapshot) };
    let (space, at) = (reader.table.space, reader.at);
    let span = Span::prefix(loose_prefix(space, index));
    let mut found = Vec::new();
    let mut cursor = reader.kv.borrow_mut().scan(span, at, ScanOpts::default())?;
    while let Some(entry) = cursor.next()? {
        found.push(entry);
    }
    drop(cursor);
    if found.len() < least.unwrap_or(LEAST_LOOSE) {
        return Ok(0);
    }
    let (Forest(mut forest), expect) = Forest::read(&reader, index.part)?;
    // Whoever changes the trees writes here first.
    let same = Forest(forest.clone()).write();
    if !take_head(&reader, head(space, index.part), same, expect)? {
        return Ok(0);
    }
    let mut size = found.len() as u64;
    let mut joined = Vec::new();
    while let Some(trees) = forest.pop_if(|t| t.rows <= size.saturating_mul(2)) {
        size += trees.rows;
        joined.push(trees);
    }
    let mut planter = Planter::new(s, &reader, index)?;
    let finder = finder_of(s, &reader, index, joined.clone())?;
    move_rows(s, &reader, &mut planter, finder)?;
    forest.push(planter.finish(s)?);
    let mut batch = WriteBatch { at, wait: WaitPolicy::Skip, ..WriteBatch::default() };
    batch.put(head(space, index.part), Forest(forest).write());
    let count = found.len();
    for (key, value) in found {
        batch.add(key, None, Expect::Version(value.version));
    }
    write_some(&reader, batch)?;
    for trees in joined {
        note(source, s, Garbage { space, part: Some(trees.part) })?;
    }
    Ok(count)
}

/// Writes the key that whoever changes what is kept of an index writes first; `false` when another has got ahead.
pub fn take_head(reader: &Reader, key: Vec<u8>, value: Vec<u8>, expect: Expect) -> SqlResult<bool> {
    let at = ReadAt { see: See::Latest, ..reader.at };
    let mut batch = WriteBatch { at, wait: WaitPolicy::Skip, ..WriteBatch::default() };
    batch.add(key, Some(value), expect);
    let written = reader.kv.borrow_mut().write(batch)?;
    Ok(matches!(written, KvWrite::Done(_)))
}

/// Writes a batch without the removals that others have got ahead of: a row that is both loose and in a tree is found
/// once.
pub fn write_some(reader: &Reader, mut batch: WriteBatch) -> SqlResult<()> {
    loop {
        let written = reader.kv.borrow_mut().write(batch.clone())?;
        match written {
            KvWrite::Done(_) => return Ok(()),
            KvWrite::Exists { op, .. } | KvWrite::Changed { op, .. } | KvWrite::Blocked { op } => {
                if op == 0 {
                    return Err(SqlError::internal("the trees of an index changed while held"));
                }
                batch.ops.remove(op);
            }
        }
    }
}
