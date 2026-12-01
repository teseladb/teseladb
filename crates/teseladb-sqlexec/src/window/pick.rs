//! The values `first_value`, `last_value` and `nth_value` give over frames to the end of a spilled partition when they
//! are not the value at a fixed row after the frame's start (025 T223, FR-027, FR-051): with `IGNORE NULLS`, and
//! `nth_value` counted from the end of the frame or with `n` = 0. The original's evaluator gives, over a frame
//! `[start, end of the partition)`:
//!
//! - counted from the end (`n` < 0, or a reversed `nth_value`): the value `|n|` rows before the end of the partition,
//!   NULL when that row is before the start. The first pass keeps the values of the last `|n|` rows it read.
//! - `last_value IGNORE NULLS` and `nth_value(x, -m) IGNORE NULLS`: the `m`-th value from the end that is not NULL,
//!   NULL when it is before the start or the partition has fewer. The first pass keeps the last `m` of them, with their
//!   rows.
//! - `first_value IGNORE NULLS` and `nth_value(x, n) IGNORE NULLS`: the `n`-th value that is not NULL from the start
//!   on. The second pass keeps the values that are not NULL from the frame's start on, and needs nothing past them
//!   once it has `n`; with fewer, it knows from the first pass's count whether more come, and the first pass notes
//!   the runs of at least [`LARGE_NULL_RUN_ROWS`] NULLs with the `n` values after each, so a frame that starts in or
//!   before such a run gets its value without reading the run back first (which would hold its rows).
//! - `n` = 0: NULL.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::compute::{filter, is_not_null};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};

use crate::window::frame::{LARGE_PEER_GROUP_ROWS, Pick, Tail, index};

/// The NULLs in a row of the partition from which the first pass notes the run and the values after it, at most one
/// note for this many rows; a shorter run is read back, which holds at most this many rows.
pub(super) const LARGE_NULL_RUN_ROWS: u64 = LARGE_PEER_GROUP_ROWS;

/// A run of NULLs of at least [`LARGE_NULL_RUN_ROWS`] rows the first pass saw, and the values that are not NULL after
/// it, as many as the pick needs.
#[derive(Debug)]
struct NullRun {
    start: u64,
    end: u64,
    next: Vec<ScalarValue>,
}

/// What one pick keeps over a spilled partition, in its two passes.
#[derive(Debug)]
pub(super) struct Picker {
    pick: Pick,
    /// The NULL of the expression's type.
    null: ScalarValue,
    /// First pass, from the end: the rows read, and the values of the last rows (`FromEnd`).
    seen: u64,
    end: Tail,
    /// First pass, from the end ignoring NULLs: the last values that are not NULL, with their rows (`ValidFromEnd`).
    valid_end: VecDeque<(u64, ScalarValue)>,
    /// First pass, from the start ignoring NULLs (`ValidAt`): the values that are not NULL, the start of the run of
    /// NULLs that is open, and the large runs.
    valid_total: u64,
    run_from: Option<u64>,
    runs: VecDeque<NullRun>,
    /// Second pass (`ValidAt`): the values that are not NULL read back from the frame's start on (by their order among
    /// such values), their rows, how many were let go before them, and how many were read back.
    valid: Tail,
    valid_rows: VecDeque<u64>,
    valid_dropped: u64,
    valid_read: u64,
}

impl Picker {
    /// A picker of `pick`, whose values are of the type of `null`; `None` for the picks the plan follows itself.
    pub(super) fn new(pick: Pick, null: ScalarValue) -> Option<Self> {
        if pick.is_plain() {
            return None;
        }
        Some(Self {
            pick,
            null,
            seen: 0,
            end: Tail::default(),
            valid_end: VecDeque::new(),
            valid_total: 0,
            run_from: None,
            runs: VecDeque::new(),
            valid: Tail::default(),
            valid_rows: VecDeque::new(),
            valid_dropped: 0,
            valid_read: 0,
        })
    }

    /// The bytes it keeps outside the buffers of the columns, which their account already counts while the picker
    /// holds them: the values kept one by one and the rows of the values that are not NULL. The window operator
    /// charges them to the statement (FR-034).
    pub(super) fn scalar_bytes(&self) -> usize {
        let kept: usize = self.valid_end.iter().map(|(_, value)| 8 + value.size()).sum();
        let noted: usize = self
            .runs
            .iter()
            .map(|run| {
                std::mem::size_of::<NullRun>()
                    + run.next.iter().map(ScalarValue::size).sum::<usize>()
            })
            .sum();
        kept + noted + self.valid_rows.len() * std::mem::size_of::<u64>()
    }

    /// First pass: `arg`, the values of the next rows of the partition.
    pub(super) fn first(&mut self, arg: &ArrayRef) -> Result<()> {
        let at = self.seen;
        self.seen += arg.len() as u64;
        match self.pick {
            Pick::FromEnd(back) => {
                self.end.push(Rc::clone(arg));
                self.end.drop_to(self.seen.saturating_sub(back));
            }
            Pick::ValidFromEnd(back) => self.keep_last_valid(arg, at, back)?,
            Pick::ValidAt(after) => self.note_runs(arg, at, after)?,
            Pick::At(_) | Pick::Last | Pick::Never => {}
        }
        Ok(())
    }

    /// The last `back` values of the partition that are not NULL, after `arg`, whose first row is the `at`-th.
    fn keep_last_valid(&mut self, arg: &ArrayRef, at: u64, back: u64) -> Result<()> {
        let keep = usize::try_from(back).unwrap_or(usize::MAX);
        let mut last = Vec::new();
        for i in (0..arg.len()).rev() {
            if last.len() >= keep {
                break;
            }
            if arg.is_valid(i) {
                last.push((at + i as u64, ScalarValue::try_from_array(arg.as_ref(), i)?));
            }
        }
        self.valid_end.extend(last.into_iter().rev());
        while self.valid_end.len() > keep {
            self.valid_end.pop_front();
        }
        Ok(())
    }

    /// Counts the values of `arg` that are not NULL and notes the large runs of NULLs, with the `after + 1` values
    /// that follow each.
    fn note_runs(&mut self, arg: &ArrayRef, at: u64, after: u64) -> Result<()> {
        let want = usize::try_from(after).unwrap_or(usize::MAX).saturating_add(1);
        let open = |runs: &VecDeque<NullRun>| runs.back().is_some_and(|run| run.next.len() < want);
        if arg.null_count() == 0 && self.run_from.is_none() && !open(&self.runs) {
            self.valid_total += arg.len() as u64;
            return Ok(());
        }
        for i in 0..arg.len() {
            let row = at + i as u64;
            if arg.is_null(i) {
                if self.run_from.is_none() {
                    self.run_from = Some(row);
                }
                continue;
            }
            self.valid_total += 1;
            if let Some(from) = self.run_from.take()
                && row - from >= LARGE_NULL_RUN_ROWS
            {
                self.runs.push_back(NullRun { start: from, end: row, next: Vec::new() });
            }
            if !open(&self.runs) {
                continue;
            }
            // The runs that still want values are the last ones: an older run took every value a newer one took.
            let value = ScalarValue::try_from_array(arg.as_ref(), i)?;
            for run in self.runs.iter_mut().rev() {
                if run.next.len() >= want {
                    break;
                }
                run.next.push(value.clone());
            }
        }
        Ok(())
    }

    /// Second pass: `arg`, the values of the rows read back from the `at`-th.
    pub(super) fn second(&mut self, arg: &ArrayRef, at: u64) -> Result<()> {
        if !matches!(self.pick, Pick::ValidAt(_)) {
            return Ok(());
        }
        let valid = is_not_null(arg.as_ref())?;
        let count = valid.true_count();
        if count == 0 {
            return Ok(());
        }
        let values =
            if count == arg.len() { Rc::clone(arg) } else { filter(arg.as_ref(), &valid)? };
        self.valid_rows.extend((0..arg.len()).filter(|&i| arg.is_valid(i)).map(|i| at + i as u64));
        self.valid.push(values);
        self.valid_read += count as u64;
        Ok(())
    }

    /// Lets go of the values before the `start`-th row: the frames' starts only move forward.
    fn drop_to(&mut self, start: u64) {
        while self.valid_rows.front().is_some_and(|&row| row < start) {
            self.valid_rows.pop_front();
            self.valid_dropped += 1;
        }
        self.valid.drop_to(self.valid_dropped);
    }

    /// The value of a frame from the `start`-th row to the end of the partition, after `arrived` of its `rows` rows
    /// were read back; `None` while it depends on rows not read back yet.
    pub(super) fn value(
        &mut self,
        start: u64,
        arrived: u64,
        rows: u64,
    ) -> Result<Option<ScalarValue>> {
        let null = self.null.clone();
        Ok(match self.pick {
            Pick::Never => Some(null),
            Pick::FromEnd(back) => match rows.checked_sub(back) {
                Some(row) if row >= start => Some(self.end.value(row)?),
                _ => Some(null),
            },
            Pick::ValidFromEnd(back) => match self.valid_end.front() {
                Some((row, value)) if self.valid_end.len() as u64 >= back && *row >= start => {
                    Some(value.clone())
                }
                _ => Some(null),
            },
            Pick::ValidAt(after) => self.valid_at(after, start, arrived, rows)?,
            Pick::At(_) | Pick::Last => {
                return Err(SqlError::Internal("a plain pick given to a picker".into()));
            }
        })
    }

    /// The `after`-th value that is not NULL from the `start`-th row on.
    fn valid_at(
        &mut self,
        after: u64,
        start: u64,
        arrived: u64,
        rows: u64,
    ) -> Result<Option<ScalarValue>> {
        self.drop_to(start);
        // The values held are those from the start on that were read back: rows before `arrived`.
        let held = self.valid_rows.len() as u64;
        if held > after {
            return Ok(Some(self.valid.value(self.valid_dropped + after)?));
        }
        let later = self.valid_total.saturating_sub(self.valid_read);
        if held + later <= after || arrived >= rows {
            return Ok(Some(self.null.clone()));
        }
        while self.runs.front().is_some_and(|run| run.end <= arrived) {
            self.runs.pop_front();
        }
        // Rows from `arrived` to the run's end are NULL: the values from the start on that are not read back yet are
        // those the first pass noted after the run.
        Ok(match self.runs.front() {
            Some(run) if run.start <= arrived && start < run.end => Some(
                run.next.get(index(after - held)?).cloned().unwrap_or_else(|| self.null.clone()),
            ),
            _ => None,
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{ArrayRef, Int64Array};
    use teseladb_sqlplan::common::ScalarValue;

    use super::{LARGE_NULL_RUN_ROWS, Picker};
    use crate::window::frame::Pick;

    fn piece(values: &[Option<i64>]) -> ArrayRef {
        Rc::new(Int64Array::from(values.to_vec()))
    }

    fn int(v: i64) -> ScalarValue {
        ScalarValue::Int64(Some(v))
    }

    const NULL: ScalarValue = ScalarValue::Int64(None);

    /// The values of `pick` over `values`, a partition read in pieces of `size`, for frames starting at each row,
    /// reading back only as far as each answer needs; and the most rows read back past the frame start of a row
    /// still waiting for its value.
    fn answers(pick: Pick, values: &[Option<i64>], size: usize) -> (Vec<ScalarValue>, u64) {
        let mut picker = Picker::new(pick, NULL).expect("a picker");
        for chunk in values.chunks(size) {
            picker.first(&piece(chunk)).expect("first pass");
        }
        let rows = values.len() as u64;
        let (mut arrived, mut out, mut ahead) = (0_u64, Vec::new(), 0);
        let mut chunks = values.chunks(size);
        for row in 0..rows {
            loop {
                if let Some(value) = picker.value(row, arrived, rows).expect("a value") {
                    out.push(value);
                    break;
                }
                let chunk = chunks.next().expect("more rows to read back");
                picker.second(&piece(chunk), arrived).expect("second pass");
                arrived += chunk.len() as u64;
                ahead = ahead.max(arrived.saturating_sub(row));
            }
        }
        (out, ahead)
    }

    /// The `after`-th value that is not NULL from each row on, the frame's start.
    fn valid_at(values: &[Option<i64>], after: usize) -> Vec<ScalarValue> {
        (0..values.len())
            .map(|row| values[row..].iter().flatten().nth(after).map_or(NULL, |&v| int(v)))
            .collect()
    }

    fn sparse(rows: i64, every: i64) -> Vec<Option<i64>> {
        (0..rows).map(|i| (i % every < 3).then_some(i)).collect()
    }

    #[test]
    fn the_nth_value_ignoring_nulls_is_given_past_a_long_run_of_nulls_without_reading_it_back() {
        let values = sparse(10_000, 3_000);
        for after in [0, 2, 4] {
            let (out, ahead) = answers(Pick::ValidAt(after), &values, 100);
            assert_eq!(out, valid_at(&values, after as usize), "after {after}");
            // A run of ~3,000 NULLs is noted: no frame waits for it to be read back.
            assert!(ahead < LARGE_NULL_RUN_ROWS, "read {ahead} rows past a frame start");
        }
    }

    #[test]
    fn the_nth_value_ignoring_nulls_reads_short_runs_back_and_is_null_past_the_last_value() {
        let values: Vec<Option<i64>> = (0..2_000).map(|i| (i % 7 == 0).then_some(i)).collect();
        for after in [0, 1, 5] {
            let (out, ahead) = answers(Pick::ValidAt(after), &values, 64);
            assert_eq!(out, valid_at(&values, after as usize), "after {after}");
            assert!(ahead <= 64 * 2 + 7 * (after + 1), "read {ahead} rows ahead");
        }
        // Trailing NULLs: the count of the first pass says no value comes.
        let mut values = sparse(500, 50);
        values.extend(std::iter::repeat_n(None, 5_000));
        let (out, ahead) = answers(Pick::ValidAt(0), &values, 100);
        assert_eq!(out, valid_at(&values, 0));
        assert!(ahead <= 200, "read {ahead} rows ahead");
    }

    #[test]
    fn values_from_the_end_are_the_last_rows_or_the_last_values_that_are_not_null() {
        let values: Vec<Option<i64>> = (0..1_000).map(|i| (i % 4 != 0).then_some(i)).collect();
        for back in [1, 3, 999, 1_000, 1_001] {
            let (out, _) = answers(Pick::FromEnd(back), &values, 37);
            let want: Vec<ScalarValue> = (0..1_000_u64)
                .map(|start| match 1_000_u64.checked_sub(back) {
                    Some(row) if row >= start => values[row as usize].map_or(NULL, int),
                    _ => NULL,
                })
                .collect();
            assert_eq!(out, want, "back {back}");
            let (out, _) = answers(Pick::ValidFromEnd(back), &values, 37);
            let valid: Vec<(usize, i64)> =
                values.iter().enumerate().filter_map(|(i, v)| v.map(|v| (i, v))).collect();
            let want: Vec<ScalarValue> = (0..1_000)
                .map(|start| match valid.len().checked_sub(back as usize) {
                    Some(at) if valid[at].0 >= start => int(valid[at].1),
                    _ => NULL,
                })
                .collect();
            assert_eq!(out, want, "valid back {back}");
        }
        // What a picker keeps one by one grows with the values it must keep, and is charged by its operator.
        let bytes = |back: u64| {
            let mut picker = Picker::new(Pick::ValidFromEnd(back), NULL).expect("a picker");
            for chunk in values.chunks(100) {
                picker.first(&piece(chunk)).expect("first pass");
            }
            picker.scalar_bytes()
        };
        assert!(bytes(500) > 100 * bytes(2), "{} vs {}", bytes(500), bytes(2));
        let (out, _) = answers(Pick::Never, &values, 100);
        assert!(out.iter().all(|value| *value == NULL));
        assert!(
            Picker::new(Pick::At(1), NULL).is_none() && Picker::new(Pick::Last, NULL).is_none()
        );
    }
}
