//! The table of a join by hash, whose rows go to temporary files in batches when they do not fit. Translated from
//! executor/nodeHash.c and from the batches of executor/nodeHashjoin.c of the reference (see NOTICE). The most common values
//! have no place of their own: they are in the batch of their hash, as when the reference has no statistics.

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::instrument::HashReport;
use teseladb_rel_nodes::{Hash, Node};
use teseladb_sqlexec::operator::Took;

use crate::rows::{Reader, RowFile, hash_mem};
use crate::state::{Slot, SlotData};

/// The size of a block, and of the pieces the rows of a batch are written in.
const BLOCK: usize = 8192;
/// The size of a pointer to a row, of what goes before a row in the table and of the header of a row.
const POINTER: usize = 8;
const OVERHEAD: usize = 16;
const HEADER: usize = 16;
/// The memory for the most common values, and what each one takes.
const COMMON_PERCENT: usize = 2;
const COMMON_BYTES: usize = 8 * POINTER + 4 + 16;
const FEWEST_BUCKETS: usize = 1024;
/// The most bytes the reference takes at once.
const MOST_BYTES: usize = 0x3fff_ffff;

pub(crate) const END: u32 = u32::MAX;

struct Held {
    hash: u32,
    /// The next one of its bucket, or [`END`].
    next: u32,
    matched: bool,
    slot: Slot,
}

/// How big the table is made at first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Size {
    buckets: usize,
    batches: usize,
    allowed: usize,
}

impl Size {
    /// The report of a table made of this size that ended with the size `came` and whose memory was `peak` at most.
    fn report(self, came: Size, peak: usize) -> HashReport {
        HashReport {
            buckets: self.buckets.max(came.buckets) as u64,
            first_buckets: self.buckets as u64,
            batches: came.batches as u64,
            first_batches: self.batches as u64,
            peak: peak as u64,
        }
    }

    fn choose(memory: usize, rows: f64, width: i32, common: bool) -> Size {
        let rows = if rows <= 0.0 { 1000.0 } else { rows };
        let row = OVERHEAD + HEADER + (width.max(0) as usize).next_multiple_of(8);
        let bytes = rows * row as f64;
        let mut allowed = memory;
        let mut memory = memory;
        if common {
            let each = row + COMMON_BYTES;
            memory -= memory / each * COMMON_PERCENT / 100 * each;
        }
        let most = prev_power(memory.min(MOST_BYTES) / POINTER).min(1 << 30);
        let wanted = rows.ceil().min(most as f64) as usize;
        let mut buckets = wanted.max(FEWEST_BUCKETS).next_power_of_two();
        let mut batches = 1;
        if bytes + (POINTER * buckets) as f64 > memory as f64 {
            let bucket = row + POINTER;
            let some = if memory <= bucket { 1 } else { (memory / bucket).next_power_of_two() };
            buckets = some.min(most).next_power_of_two();
            let room = (memory - (buckets * POINTER).min(memory - 1)) as f64;
            let count = (bytes / room).ceil().min(most as f64) as usize;
            batches = count.max(2).next_power_of_two();
        }
        // Many batches take more memory for their files than a table twice as big.
        while batches > 1 && buckets <= MOST_BYTES / POINTER / 2 && batches >= allowed / BLOCK {
            buckets *= 2;
            allowed *= 2;
            batches /= 2;
        }
        Size { buckets, batches, allowed }
    }
}

/// What the planner thinks of the side of a join that goes to the table.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Estimate {
    pub rows: f64,
    pub width: i32,
    /// Whether it knows its most common values.
    pub common: bool,
}

impl Estimate {
    pub fn new(hash: &Hash) -> Estimate {
        let common = hash.skew_table.is_valid();
        let Some(side) = hash.plan.lefttree.as_ref().and_then(Node::plan) else {
            return Estimate { common, ..Estimate::default() };
        };
        // The side of a table that all the sessions share is a part of it for each one, and here each one takes it whole.
        let rows = if hash.plan.parallel_aware { hash.rows_total } else { side.plan_rows };
        Estimate { rows, width: side.plan_width, common }
    }

    /// What a table of columns says of itself. Its memory is the one it took, and it has one batch if none of it went to
    /// disk. If some did, its batches are those of a table of rows for what came, which tell how far the planner was.
    pub fn report(self, memory: usize, came: u64, took: &Took) -> HashReport {
        let size = |rows| Size::choose(memory, rows, self.width, self.common);
        let first = size(self.rows);
        let mut then = if came as f64 > self.rows { size(came as f64) } else { first };
        if took.runs.get() == 0 {
            then.batches = 1;
        } else if took.parts.get() == 1 {
            // Rows with the same hash stay together: it tries once.
            then.batches = then.batches.min(first.batches * 2);
        }
        first.report(then, took.peak.get())
    }
}

fn prev_power(n: usize) -> usize {
    if n.is_power_of_two() { n } else { (n / 2 + 1).next_power_of_two() }
}

/// The bytes of a row in the table of the reference.
fn stored_size(slot: &SlotData) -> usize {
    use teseladb_rel_core::Datum;
    let columns = &slot.row.0;
    let nulls = if columns.iter().any(Option::is_none) { columns.len().div_ceil(8) } else { 0 };
    let mut size = (HEADER - 1 + nulls).next_multiple_of(8);
    for value in columns.iter().flatten() {
        let (length, align) = match value {
            Datum::Bool(_) | Datum::Char(_) => (1, 1),
            Datum::Int2(_) => (2, 2),
            Datum::Int4(_) | Datum::Oid(_) | Datum::Float4(_) => (4, 4),
            Datum::Int8(_) | Datum::Float8(_) => (8, 8),
            // A short value has a header of a byte and no alignment.
            Datum::Bytes(b) if b.len() < 127 => (b.len() + 1, 1),
            Datum::Bytes(b) => (b.len() + 4, 4),
        };
        size = size.next_multiple_of(align) + length;
    }
    OVERHEAD + size
}

/// The rows of a side of a join by their hash.
pub(crate) struct JoinTable {
    /// The last row that came to each bucket, or [`END`].
    buckets: Vec<u32>,
    rows: Vec<Held>,
    /// How many buckets there should be.
    wanted: usize,
    batches: usize,
    /// How many batches there were at first, and when the other side began.
    first_batches: usize,
    outer_batches: usize,
    current: usize,
    inner: Vec<Option<RowFile>>,
    outer: Vec<Option<RowFile>>,
    reader: Reader,
    grows: bool,
    /// In how many batches the only one is parted: two for each session that reads the side.
    splits: usize,
    total: u64,
    used: usize,
    allowed: usize,
    /// How many buckets it was made with, and the most it took.
    first_buckets: usize,
    peak: usize,
}

/// Writes a row to the file of a batch, made with its first row.
fn save(s: &mut Session, file: &mut Option<RowFile>, hash: u32, slot: &SlotData) -> SqlResult<()> {
    let file = match file {
        Some(file) => file,
        None => file.insert(RowFile::new(s, BLOCK)?),
    };
    file.push(s, hash, slot)
}

fn files(count: usize) -> Vec<Option<RowFile>> {
    (0..count).map(|_| None).collect()
}

impl JoinTable {
    /// A table for the rows the planner thinks there are, of a side that `sessions` read between them.
    pub fn new(s: &Session, estimate: Estimate, sessions: usize) -> JoinTable {
        let Estimate { rows, width, common } = estimate;
        let size = Size::choose(hash_mem(s), rows, width, common);
        JoinTable {
            buckets: vec![END; size.buckets],
            rows: Vec::new(),
            wanted: size.buckets,
            batches: size.batches,
            first_batches: size.batches,
            outer_batches: size.batches,
            current: 0,
            inner: files(size.batches),
            outer: files(size.batches),
            reader: Reader::default(),
            grows: true,
            splits: if sessions > 1 { (sessions * 2).next_power_of_two() } else { 2 },
            total: 0,
            used: 0,
            allowed: size.allowed,
            first_buckets: size.buckets,
            peak: 0,
        }
    }

    pub fn report(&self) -> HashReport {
        HashReport {
            buckets: self.buckets.len() as u64,
            first_buckets: self.first_buckets as u64,
            batches: self.batches as u64,
            first_batches: self.first_batches as u64,
            peak: self.peak as u64,
        }
    }

    /// How many rows came.
    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn batches(&self) -> usize {
        self.batches
    }

    /// The bucket and the batch of a hash.
    fn place(&self, hash: u32) -> (usize, usize) {
        let bits = self.buckets.len().trailing_zeros();
        (
            hash as usize & (self.buckets.len() - 1),
            hash.rotate_right(bits) as usize & (self.batches - 1),
        )
    }

    /// Adds a row of the inner side.
    pub fn insert(&mut self, s: &mut Session, hash: u32, slot: Slot) -> SqlResult<()> {
        self.add(s, hash, slot)?;
        self.total += 1;
        Ok(())
    }

    fn add(&mut self, s: &mut Session, hash: u32, slot: Slot) -> SqlResult<()> {
        let (bucket, batch) = self.place(hash);
        if batch != self.current {
            return save(s, &mut self.inner[batch], hash, &slot);
        }
        self.used += stored_size(&slot);
        self.peak = self.peak.max(self.used);
        let next = std::mem::replace(&mut self.buckets[bucket], self.rows.len() as u32);
        self.rows.push(Held { hash, next, matched: false, slot });
        if self.batches == 1
            && self.total > self.wanted as u64
            && self.wanted * 2 <= MOST_BYTES / POINTER
        {
            self.wanted *= 2;
        }
        if self.used + self.wanted * POINTER > self.allowed {
            self.more_batches(s)?;
        }
        Ok(())
    }

    /// Puts the rows that go in the batch in course in their buckets, and the others in their files.
    fn more_batches(&mut self, s: &mut Session) -> SqlResult<()> {
        if !self.grows || self.batches > MOST_BYTES / (POINTER * 2) {
            return Ok(());
        }
        // A table twice as big takes less than the files of more batches.
        if self.allowed <= self.batches * 2 * BLOCK {
            self.allowed *= 2;
            return Ok(());
        }
        self.batches *= if self.batches == 1 { self.splits } else { 2 };
        self.inner.resize_with(self.batches, || None);
        self.outer.resize_with(self.batches, || None);
        let rows = std::mem::take(&mut self.rows);
        let before = rows.len();
        self.buckets = vec![END; self.wanted];
        for held in rows {
            s.check()?;
            let (bucket, batch) = self.place(held.hash);
            if batch == self.current {
                let next = std::mem::replace(&mut self.buckets[bucket], self.rows.len() as u32);
                self.rows.push(Held { next, ..held });
            } else {
                self.used -= stored_size(&held.slot);
                save(s, &mut self.inner[batch], held.hash, &held.slot)?;
            }
        }
        // Rows that stay together, as those with the same hash, cannot be parted by more batches.
        self.grows = self.rows.len() != before && !self.rows.is_empty();
        Ok(())
    }

    /// All the rows of the inner side came.
    pub fn finish(&mut self) {
        if self.wanted != self.buckets.len() {
            self.buckets = vec![END; self.wanted];
            for i in 0..self.rows.len() {
                let bucket = self.place(self.rows[i].hash).0;
                self.rows[i].next = std::mem::replace(&mut self.buckets[bucket], i as u32);
            }
        }
        self.used += self.buckets.len() * POINTER;
        self.peak = self.peak.max(self.used);
        self.outer_batches = self.batches;
    }

    /// Keeps a row of the outer side for the batch it goes in, when it is not the one in course.
    pub fn defer(&mut self, s: &mut Session, hash: u32, slot: &Slot) -> SqlResult<bool> {
        let batch = self.place(hash).1;
        if batch == self.current {
            return Ok(false);
        }
        save(s, &mut self.outer[batch], hash, slot)?;
        Ok(true)
    }

    fn same_hash(&self, mut at: u32, hash: u32) -> u32 {
        while let Some(held) = self.rows.get(at as usize) {
            if held.hash == hash {
                break;
            }
            at = held.next;
        }
        at
    }

    /// The first row with a hash, or [`END`].
    pub fn first(&self, hash: u32) -> u32 {
        self.same_hash(self.buckets[self.place(hash).0], hash)
    }

    /// The next row with the same hash as another, or [`END`].
    pub fn after(&self, at: u32) -> u32 {
        self.rows.get(at as usize).map_or(END, |held| self.same_hash(held.next, held.hash))
    }

    pub fn row(&self, at: u32) -> Option<&Slot> {
        self.rows.get(at as usize).map(|held| &held.slot)
    }

    pub fn is_matched(&self, at: u32) -> bool {
        self.rows.get(at as usize).is_some_and(|held| held.matched)
    }

    pub fn set_matched(&mut self, at: u32) {
        if let Some(held) = self.rows.get_mut(at as usize) {
            held.matched = true;
        }
    }

    pub fn reset_matches(&mut self) {
        self.rows.iter_mut().for_each(|held| held.matched = false);
    }

    /// The next row without a match, bucket by bucket. `from` is the bucket to go on in and the row given last.
    pub fn unmatched(&self, from: &mut (usize, u32)) -> Option<&Slot> {
        loop {
            from.1 = match self.rows.get(from.1 as usize) {
                Some(held) => held.next,
                None => {
                    let bucket = self.buckets.get(from.0)?;
                    from.0 += 1;
                    *bucket
                }
            };
            if let Some(held) = self.rows.get(from.1 as usize).filter(|held| !held.matched) {
                return Some(&held.slot);
            }
        }
    }

    /// Whether the rows of the outer side come from a file.
    pub fn is_later_batch(&self) -> bool {
        self.current > 0
    }

    /// The next row of the outer side of a batch that is not the first one.
    pub fn outer_row(&mut self, s: &mut Session) -> SqlResult<Option<(u32, Slot)>> {
        match &mut self.outer[self.current] {
            Some(file) => file.read(s, &mut self.reader),
            None => Ok(None),
        }
    }

    /// Goes to the next batch that can give rows. The arguments say whether rows of each side without a match are given.
    pub fn next_batch(
        &mut self,
        s: &mut Session,
        fill_outer: bool,
        fill_inner: bool,
    ) -> SqlResult<bool> {
        self.outer[self.current] = None;
        let mut next = self.current + 1;
        while next < self.batches {
            let (inner, outer) = (self.inner[next].is_some(), self.outer[next].is_some());
            // More batches since the rows were written: some of them may go in a later one.
            let needed = inner && outer
                || outer && (fill_outer || self.batches != self.outer_batches)
                || inner && (fill_inner || self.batches != self.first_batches);
            if needed {
                break;
            }
            (self.inner[next], self.outer[next]) = (None, None);
            next += 1;
        }
        // At the end it stays where it is: a table with one batch is read again as it is.
        if next >= self.batches {
            return Ok(false);
        }
        self.current = next;
        self.rows.clear();
        self.buckets.fill(END);
        self.used = 0;
        self.reader = Reader::default();
        if let Some(mut file) = self.inner[self.current].take() {
            file.finish(s)?;
            let mut reader = Reader::default();
            while let Some((hash, slot)) = file.read(s, &mut reader)? {
                s.check()?;
                self.add(s, hash, slot)?;
            }
        }
        if let Some(file) = &mut self.outer[self.current] {
            file.finish(s)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::Row;
    use teseladb_rel_nodes::{Plan, ResultPlan};
    use teseladb_rel_testkit::Kit;

    use super::*;

    const TEN: Estimate = Estimate { rows: 10.0, width: 4, common: false };

    #[test]
    fn a_table_of_columns_says_what_the_rows_that_came_need() {
        let memory = 128 << 10;
        let took = Took::default();
        took.held(7);
        let of = |rows, came| Estimate { rows, ..TEN }.report(memory, came, &took);
        let sizes = |r: HashReport| (r.first_batches, r.batches, r.peak);
        assert_eq!(sizes(of(100.0, 100)), (1, 1, 7));
        // It took less than a table of rows.
        assert_eq!(sizes(of(100.0, 20_000)), (1, 1, 7));
        took.runs.set(3);
        let as_many = of(20_000.0, 20_000);
        assert!(as_many.batches > 1 && as_many.batches == as_many.first_batches, "{as_many:?}");
        // The planner thought of fewer rows than came, and of more.
        assert_eq!(sizes(of(100.0, 20_000)), (1, as_many.batches, 7));
        assert_eq!(of(20_000.0, 100), as_many);
        // With the same key in all of them, more batches do not part them.
        took.parts.set(1);
        assert_eq!(sizes(of(100.0, 20_000)), (1, 2, 7));
    }

    #[test]
    fn a_table_that_each_session_takes_whole_is_for_all_its_rows() {
        let side = Plan { plan_rows: 8_333.0, plan_width: 4, ..Plan::default() };
        let mut hash = Hash { rows_total: 20_000.0, ..Hash::default() };
        hash.plan.lefttree = Some(ResultPlan { plan: side, ..ResultPlan::default() }.into());
        assert_eq!(Estimate::new(&hash).rows, 8_333.0);
        hash.plan.parallel_aware = true;
        let estimate = Estimate::new(&hash);
        assert_eq!((estimate.rows, estimate.width, estimate.common), (20_000.0, 4, false));
    }

    #[test]
    fn the_first_size_is_that_of_the_reference() {
        let size = |buckets, batches, allowed| Size { buckets, batches, allowed };
        let memory = 8 << 20;
        assert_eq!(Size::choose(memory, 0.0, 4, false), size(1024, 1, memory));
        assert_eq!(Size::choose(memory, 100_000.0, 4, false), size(131_072, 1, memory));
        assert_eq!(Size::choose(memory, 1_000_000.0, 4, false), size(262_144, 8, memory));
        assert_eq!((prev_power(1), prev_power(5), prev_power(8)), (1, 4, 8));
    }

    fn row(i: i32) -> Slot {
        Slot::new(Row(vec![Some(i.into())]))
    }

    fn hash(i: i32) -> u32 {
        (i as u32).wrapping_mul(0x9e37_79b1)
    }

    #[test]
    fn rows_that_do_not_fit_wait_in_the_files_of_their_batches() {
        let mut kit = Kit::new(&[]);
        let s = &mut kit.session;
        s.guc.set("work_mem", "64");
        let mut table = JoinTable::new(s, TEN, 1);
        assert_eq!(table.batches(), 1);
        let count = 20_000;
        for i in 0..count {
            table.insert(s, hash(i), row(i)).unwrap();
        }
        table.finish();
        assert!(table.batches() > 1);
        assert_eq!(table.total(), count as u64);
        // Every other row of the outer side has its equal, once.
        let mut found = vec![0; count as usize * 2];
        let look = |table: &mut JoinTable, i: i32, found: &mut Vec<i32>| {
            let mut at = table.first(hash(i));
            while let Some(slot) = table.row(at) {
                if slot.get(1) == Some(&i.into()) {
                    found[i as usize] += 1;
                    table.set_matched(at);
                }
                at = table.after(at);
            }
        };
        for i in (0..count * 2).step_by(2) {
            if !table.defer(s, hash(i), &row(i)).unwrap() {
                look(&mut table, i, &mut found);
            }
        }
        let mut alone = 0;
        loop {
            let mut from = (0, END);
            while let Some(slot) = table.unmatched(&mut from) {
                assert!(slot.get(1).unwrap().as_i32().unwrap() % 2 == 1);
                alone += 1;
            }
            if !table.next_batch(s, false, true).unwrap() {
                break;
            }
            while let Some((h, slot)) = table.outer_row(s).unwrap() {
                let i = slot.get(1).unwrap().as_i32().unwrap();
                assert_eq!(h, hash(i));
                if !table.defer(s, h, &slot).unwrap() {
                    look(&mut table, i, &mut found);
                }
            }
        }
        assert_eq!(alone, count / 2);
        for (i, times) in found.iter().enumerate() {
            assert_eq!(*times, i32::from(i % 2 == 0 && i < count as usize));
        }
        assert!(kit.temp_bytes() > 0);
    }

    #[test]
    fn rows_with_one_hash_are_not_parted_for_ever() {
        let mut kit = Kit::new(&[]);
        let s = &mut kit.session;
        s.guc.set("work_mem", "64");
        let mut table = JoinTable::new(s, TEN, 1);
        for i in 0..20_000 {
            table.insert(s, 5, row(i)).unwrap();
        }
        table.finish();
        assert!(!table.grows);
        // The last one that came is the first one found.
        assert!(table.row(table.first(5)).unwrap().get(1) == Some(&19_999.into()));
        table.set_matched(table.first(5));
        assert!(table.is_matched(table.first(5)));
        table.reset_matches();
        assert!(!table.is_matched(table.first(5)));
        assert_eq!(table.first(6), END);
    }

    #[test]
    fn a_table_of_one_batch_is_read_again() {
        let mut kit = Kit::new(&[]);
        let s = &mut kit.session;
        let mut table = JoinTable::new(s, TEN, 1);
        table.insert(s, 5, row(5)).unwrap();
        table.finish();
        for _ in 0..2 {
            assert!(!table.is_later_batch());
            assert!(!table.defer(s, 5, &row(5)).unwrap());
            assert!(table.row(table.first(5)).is_some());
            assert!(!table.next_batch(s, true, true).unwrap());
        }
    }
}
