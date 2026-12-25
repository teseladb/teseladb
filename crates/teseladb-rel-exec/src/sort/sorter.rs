//! Rows put in order, in memory while they fit and in runs of a temporary file that are merged from there on. Translated from
//! utils/sort/tuplesort.c and utils/sort/tuplesortvariants.c of the reference (see NOTICE).

use std::cmp::Ordering;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Session, SqlResult};

use teseladb_rel_nodes::instrument::{SortMethod, SortReport, Space};

use super::key::{Entry, Order, SortKeys};
use super::{Heap, quick, radix};
use crate::rows::{Reader, RowFile, RowStore, step, work_mem};
use crate::state::Slot;

/// The rows of a run go to the file in pieces of this size.
const PIECE_BYTES: usize = 64 * 1024;
/// How many runs are merged at once, at least and at most.
const FEWEST_RUNS: usize = 6;
const MOST_RUNS: usize = 500;

/// Where the rows in order come from.
enum Sorted {
    /// They are not in order yet.
    No,
    Memory,
    /// The next row of each run.
    Runs(Merge),
    /// All of them, for whoever goes back over rows that were in runs.
    Kept(RowStore),
}

struct Merge {
    /// The next row of each run, with the number of the run.
    heap: Heap<(Entry, usize)>,
    readers: Vec<Reader>,
    /// Whether it said there are no more rows.
    ended: bool,
}

/// Puts rows in order.
pub(crate) struct Sorter {
    keys: SortKeys,
    /// What the keys are made of, until the first rows come.
    order: Option<Order>,
    /// Only this many of the first ones are wanted.
    bound: Option<usize>,
    entries: Vec<Entry>,
    used: usize,
    /// The first `bound` rows, with the last one of them on top.
    first: Option<Heap<Entry>>,
    runs: Vec<RowFile>,
    sorted: Sorted,
    at: usize,
    bound_used: bool,
}

fn in_order(
    s: &mut Session,
    keys: &mut SortKeys,
    a: &(Entry, usize),
    b: &(Entry, usize),
) -> SqlResult<Ordering> {
    let order = keys.entries(s, &a.0, &b.0)?;
    // Equal rows come out in the order of their runs, which is the one they came in.
    Ok(order.then(a.1.cmp(&b.1)))
}

impl Merge {
    fn new(s: &mut Session, keys: &mut SortKeys, runs: &mut [RowFile]) -> SqlResult<Merge> {
        let mut entries = Vec::with_capacity(runs.len());
        let mut readers = Vec::with_capacity(runs.len());
        for (i, run) in runs.iter_mut().enumerate() {
            let mut reader = Reader::default();
            if let Some((_, slot)) = run.read(s, &mut reader)? {
                entries.push((keys.entry(slot)?, i));
            }
            readers.push(reader);
        }
        let heap = Heap::new(entries, &mut |a, b| in_order(s, keys, a, b))?;
        Ok(Merge { heap, readers, ended: false })
    }

    fn next(
        &mut self,
        s: &mut Session,
        keys: &mut SortKeys,
        runs: &mut [RowFile],
    ) -> SqlResult<Option<Slot>> {
        let Some((entry, run)) = self.heap.first_mut() else { return Ok(None) };
        let slot = match runs[*run].read(s, &mut self.readers[*run])? {
            Some((_, next)) => std::mem::replace(entry, keys.entry(next)?).slot,
            None => {
                let ended = self.heap.pop(&mut |a, b| in_order(s, keys, a, b))?;
                return Ok(ended.map(|(entry, _)| entry.slot));
            }
        };
        self.heap.moved_first(&mut |a, b| in_order(s, keys, a, b))?;
        Ok(Some(slot))
    }
}

impl Sorter {
    pub fn new(keys: SortKeys) -> Sorter {
        Sorter {
            keys,
            order: None,
            bound: None,
            entries: Vec::new(),
            used: 0,
            first: None,
            runs: Vec::new(),
            sorted: Sorted::No,
            at: 0,
            bound_used: false,
        }
    }

    /// Sorts by some columns of a plan. An operator without a function to compare fails with the first rows, as in the
    /// reference, and not for who only looks at the plan.
    pub fn by(order: Order) -> Sorter {
        Sorter { order: Some(order), ..Sorter::new(SortKeys::default()) }
    }

    fn ready(&mut self, s: &mut Session) -> SqlResult<()> {
        if let Some(order) = &self.order {
            self.keys = order.keys(s)?;
            self.order = None;
        }
        Ok(())
    }

    /// Forgets the rows, to sort others of which only the first `bound` may be wanted.
    pub fn restart(&mut self, bound: Option<u64>) {
        let bound = bound.filter(|b| *b <= i32::MAX as u64 / 2).map(|b| b as usize);
        let keys = std::mem::take(&mut self.keys);
        *self = Sorter { bound, order: self.order.take(), ..Sorter::new(keys) };
    }

    /// How the rows were sorted and what they took.
    pub fn report(&self) -> SortReport {
        let (method, space) = match self.runs.len() {
            0 if self.bound_used => (SortMethod::TopN, None),
            0 => (SortMethod::Quick, None),
            1 => (SortMethod::External, Some(self.runs.iter())),
            _ => (SortMethod::ExternalMerge, Some(self.runs.iter())),
        };
        let bytes = space.map_or(self.used as u64, |runs| runs.map(RowFile::bytes).sum());
        SortReport { method, space: Space { on_disk: !self.runs.is_empty(), bytes } }
    }

    /// Whether it kept only the first rows.
    pub fn bound_used(&self) -> bool {
        self.bound_used
    }

    pub fn push(&mut self, s: &mut Session, slot: Slot) -> SqlResult<()> {
        self.ready(s)?;
        let size = slot.size();
        let entry = self.keys.entry(slot)?;
        if let Some(heap) = &mut self.first {
            let keys = &mut self.keys;
            let Some(top) = heap.first_mut() else { return Ok(()) };
            if keys.entries(s, &entry, top)?.is_ge() {
                return Ok(());
            }
            *top = entry;
            return heap.moved_first(&mut |a, b| keys.entries(s, b, a));
        }
        self.entries.push(entry);
        self.used += size;
        let full = self.used > work_mem(s);
        match self.bound {
            Some(bound)
                if self.runs.is_empty()
                    && (self.entries.len() > bound * 2 || (self.entries.len() > bound && full)) =>
            {
                self.keep_first(s, bound)
            }
            _ if full => self.write_run(s),
            _ => Ok(()),
        }
    }

    /// Keeps only the first rows from here on.
    fn keep_first(&mut self, s: &mut Session, bound: usize) -> SqlResult<()> {
        let keys = &mut self.keys;
        let mut entries = std::mem::take(&mut self.entries).into_iter();
        let mut heap = Heap::default();
        for entry in entries.by_ref().take(bound) {
            heap.push(entry, &mut |a, b| keys.entries(s, b, a))?;
        }
        for entry in entries {
            if let Some(top) = heap.first_mut()
                && keys.entries(s, &entry, top)?.is_lt()
            {
                *top = entry;
                heap.moved_first(&mut |a, b| keys.entries(s, b, a))?;
            }
        }
        self.first = Some(heap);
        Ok(())
    }

    fn sort_memory(&mut self, s: &mut Session) -> SqlResult<()> {
        let keys = &mut self.keys;
        if self.entries.len() >= radix::FEWEST && keys.by_bytes() {
            return radix::sort_by_bytes(s, &mut self.entries, keys);
        }
        let mut order = |s: &mut Session, a: &Entry, b: &Entry| keys.entries(s, a, b);
        quick::sort(s, &mut self.entries, &mut order)
    }

    /// Writes the rows in memory in their order.
    fn write_run(&mut self, s: &mut Session) -> SqlResult<()> {
        self.sort_memory(s)?;
        let mut run = RowFile::new(s, PIECE_BYTES)?;
        for entry in self.entries.drain(..) {
            run.push(s, 0, &entry.slot)?;
        }
        run.finish(s)?;
        self.runs.push(run);
        self.used = 0;
        Ok(())
    }

    /// Puts in order the rows given.
    pub fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        self.ready(s)?;
        if let Some(mut heap) = self.first.take() {
            let keys = &mut self.keys;
            while let Some(entry) = heap.pop(&mut |a, b| keys.entries(s, b, a))? {
                self.entries.push(entry);
            }
            self.entries.reverse();
            self.bound_used = true;
            self.sorted = Sorted::Memory;
            return Ok(());
        }
        if self.runs.is_empty() {
            self.sorted = Sorted::Memory;
            return self.sort_memory(s);
        }
        if !self.entries.is_empty() {
            self.write_run(s)?;
        }
        let most = (work_mem(s) / (2 * PIECE_BYTES)).clamp(FEWEST_RUNS, MOST_RUNS);
        while self.runs.len() > most {
            let mut runs = std::mem::take(&mut self.runs);
            for some in runs.chunks_mut(most) {
                let mut run = RowFile::new(s, PIECE_BYTES)?;
                let mut merge = Merge::new(s, &mut self.keys, some)?;
                while let Some(slot) = merge.next(s, &mut self.keys, some)? {
                    s.check()?;
                    run.push(s, 0, &slot)?;
                }
                run.finish(s)?;
                self.runs.push(run);
            }
        }
        self.sorted = Sorted::Runs(Merge::new(s, &mut self.keys, &mut self.runs)?);
        Ok(())
    }

    /// The next row in a direction.
    pub fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<Slot>> {
        if direction == Direction::Backward && matches!(self.sorted, Sorted::Runs(_)) {
            let mut merge = Merge::new(s, &mut self.keys, &mut self.runs)?;
            let mut kept = RowStore::default();
            while let Some(slot) = merge.next(s, &mut self.keys, &mut self.runs)? {
                s.check()?;
                kept.push(s, slot)?;
            }
            self.sorted = Sorted::Kept(kept);
        }
        match &mut self.sorted {
            Sorted::No => Ok(None),
            Sorted::Memory => {
                let at = step(&mut self.at, self.entries.len(), direction);
                Ok(at.map(|i| self.entries[i].slot.clone()))
            }
            Sorted::Kept(rows) => match step(&mut self.at, rows.len(), direction) {
                Some(at) => rows.get(s, at),
                None => Ok(None),
            },
            Sorted::Runs(merge) => {
                let row = merge.next(s, &mut self.keys, &mut self.runs)?;
                // After the end it stays one past it.
                if row.is_some() || !merge.ended {
                    self.at += 1;
                }
                merge.ended = row.is_none();
                Ok(row)
            }
        }
    }

    /// Goes back to the first row.
    pub fn rewind(&mut self, s: &mut Session) -> SqlResult<()> {
        self.at = 0;
        if let Sorted::Runs(merge) = &mut self.sorted {
            *merge = Merge::new(s, &mut self.keys, &mut self.runs)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::{Datum, Oid, Row};
    use teseladb_rel_testkit::Kit;

    use super::*;

    const INT2_LT: u32 = 95;
    const INT4_LT: u32 = 97;
    const INT4_GT: u32 = 521;

    /// A kit with the functions the comparisons are of; none is called for numbers.
    fn kit() -> Kit {
        Kit::new(&[
            ("btint2cmp", |_, _| Err(teseladb_rel_core::SqlError::internal("called"))),
            ("btint4cmp", |_, _| Err(teseladb_rel_core::SqlError::internal("called"))),
        ])
    }

    fn sorter(kit: &mut Kit, operator: u32, nulls_first: bool) -> Sorter {
        let operators = [Oid(operator)];
        let keys = SortKeys::new(&mut kit.session, &[2], &operators, &[], &[nulls_first]);
        Sorter::new(keys.unwrap())
    }

    /// The first column of the rows from 1 to `count`, sorted by what `key` makes of it.
    fn sorted(
        kit: &mut Kit,
        sorter: &mut Sorter,
        count: i32,
        key: impl Fn(i32) -> Option<Datum>,
    ) -> Vec<i32> {
        let s = &mut kit.session;
        for i in 1..=count {
            sorter.push(s, Slot::new(Row(vec![Some(i.into()), key(i)]))).unwrap();
        }
        sorter.finish(s).unwrap();
        all(s, sorter, Direction::Forward)
    }

    fn all(s: &mut Session, sorter: &mut Sorter, direction: Direction) -> Vec<i32> {
        let mut out = Vec::new();
        while let Some(slot) = sorter.next(s, direction).unwrap() {
            out.push(slot.get(1).unwrap().as_i32().unwrap());
        }
        out
    }

    #[test]
    fn equal_rows_come_out_as_in_the_reference() {
        let mut kit = kit();
        let mut by = sorter(&mut kit, INT4_LT, false);
        let out = sorted(&mut kit, &mut by, 100, |i| Some((i % 7).into()));
        assert_eq!(
            out,
            [
                7, 14, 21, 28, 35, 42, 56, 70, 84, 98, 91, 49, 63, 77, 1, 8, 22, 29, 36, 43, 50,
                57, 71, 85, 99, 15, 78, 92, 64, 2, 9, 23, 37, 44, 51, 58, 65, 72, 86, 100, 30, 79,
                93, 16, 3, 10, 17, 24, 38, 52, 66, 59, 87, 94, 31, 73, 80, 45, 4, 11, 18, 25, 39,
                53, 67, 81, 60, 74, 88, 32, 95, 46, 5, 12, 19, 26, 33, 40, 54, 68, 82, 96, 61, 89,
                47, 75, 6, 13, 20, 27, 34, 41, 55, 69, 83, 97, 76, 90, 62, 48
            ]
        );
        let mut by = sorter(&mut kit, INT4_LT, false);
        assert_eq!(
            sorted(&mut kit, &mut by, 30, |i| Some((i % 3).into())),
            [
                21, 12, 27, 18, 15, 6, 3, 24, 9, 30, 16, 4, 7, 10, 13, 1, 19, 22, 25, 28, 11, 2,
                23, 8, 29, 26, 17, 14, 5, 20
            ]
        );
        let mut by = sorter(&mut kit, INT2_LT, false);
        let out = sorted(&mut kit, &mut by, 100, |i| Some(((i % 7) as i16).into()));
        assert_eq!(
            out,
            [
                84, 49, 63, 7, 35, 21, 98, 56, 42, 77, 91, 14, 28, 70, 78, 29, 43, 99, 71, 36, 85,
                50, 15, 57, 64, 92, 22, 8, 1, 58, 72, 65, 16, 2, 93, 23, 100, 30, 86, 37, 44, 79,
                51, 9, 45, 24, 80, 73, 17, 94, 10, 52, 59, 3, 38, 87, 31, 66, 88, 4, 11, 18, 25,
                32, 39, 46, 53, 60, 67, 74, 81, 95, 61, 12, 75, 54, 47, 82, 40, 33, 89, 26, 19, 5,
                96, 68, 13, 27, 69, 76, 55, 90, 48, 62, 6, 20, 83, 41, 97, 34
            ]
        );
        let mut by = sorter(&mut kit, INT4_GT, true);
        let out = sorted(&mut kit, &mut by, 60, |i| (i % 5 != 2).then(|| (i % 5).into()));
        assert_eq!(
            out,
            [
                2, 7, 12, 17, 22, 27, 32, 37, 42, 47, 52, 57, 14, 19, 24, 29, 34, 44, 59, 39, 49,
                9, 54, 4, 18, 23, 3, 28, 8, 33, 43, 48, 13, 58, 53, 38, 1, 16, 21, 6, 31, 36, 46,
                11, 56, 51, 26, 41, 15, 5, 20, 30, 35, 45, 55, 60, 40, 10, 25, 50
            ]
        );
    }

    #[test]
    fn only_the_first_rows_are_kept_when_no_more_are_wanted() {
        let mut kit = kit();
        let mut by = sorter(&mut kit, INT4_LT, false);
        by.restart(Some(9));
        let out = sorted(&mut kit, &mut by, 100, |i| Some((i % 7).into()));
        assert_eq!(out, [49, 56, 42, 14, 28, 7, 21, 35, 63]);
        assert!(by.bound_used());
        by.restart(Some(9));
        assert_eq!(sorted(&mut kit, &mut by, 12, |i| Some((-i).into())).len(), 12);
        assert!(!by.bound_used());
    }

    #[test]
    fn what_does_not_fit_is_merged_from_a_file_and_read_both_ways() {
        let mut kit = kit();
        kit.session.guc.set("work_mem", "64");
        let mut by = sorter(&mut kit, INT4_LT, false);
        let count = 20_000;
        // It needs more runs than are merged at once.
        let mut wanted: Vec<i32> = (1..=count).collect();
        wanted.sort_by_key(|i| (i.wrapping_mul(1_664_525) >> 8) % 1000);
        let out = sorted(&mut kit, &mut by, count, |i| {
            Some(((i.wrapping_mul(1_664_525) >> 8) % 1000).into())
        });
        assert!(kit.temp_bytes() > 0);
        assert!(by.runs.len() > 1 && by.runs.len() <= FEWEST_RUNS);
        let key = |i: &i32| (i.wrapping_mul(1_664_525) >> 8) % 1000;
        assert!(out.iter().map(key).eq(wanted.iter().map(key)));
        let s = &mut kit.session;
        assert!(by.next(s, Direction::Forward).unwrap().is_none());
        by.rewind(s).unwrap();
        assert_eq!(all(s, &mut by, Direction::Forward), out);
        let mut back = all(s, &mut by, Direction::Backward);
        back.reverse();
        assert_eq!(back, out);
        assert_eq!(all(s, &mut by, Direction::Forward), out);
    }
}
