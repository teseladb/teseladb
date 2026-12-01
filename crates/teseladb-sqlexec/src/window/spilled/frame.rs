//! Where the frame of a row of a spilled partition starts in the second pass: by rows, by peer groups or within a
//! `RANGE` offset, found by pointers that only move forward, and where the current peer group ends.

use super::*;

impl Plan {
    /// The start of the frame of the `row`-th row, whose peer group starts at `group`; `None` while it depends on
    /// rows not read back yet.
    pub(super) fn frame_start(
        &mut self,
        start: &Start,
        row: u64,
        group: Option<u64>,
        arrived: u64,
        rows: u64,
    ) -> Result<Option<u64>> {
        let group = || group.ok_or_else(|| SqlError::Internal("a window row without peers".into()));
        Ok(match start {
            Start::First => Some(0),
            Start::Back(back) => Some(row.saturating_sub(*back)),
            Start::Ahead(ahead) => Some(row.saturating_add(*ahead).min(rows)),
            Start::Peers => Some(group()?),
            Start::GroupsBack(back) => {
                let group = group()?;
                if self.behind.back() != Some(&group) {
                    self.behind.push_back(group);
                    let keep = usize::try_from(*back).unwrap_or(usize::MAX).saturating_add(1);
                    while self.behind.len() > keep {
                        self.behind.pop_front();
                    }
                }
                self.behind.front().copied()
            }
            Start::GroupsAhead(ahead) => {
                // `known` starts with the current row's group; it ends with `rows` once the last group is read.
                match self.known.get(usize::try_from(*ahead).unwrap_or(usize::MAX)) {
                    Some(&start) => Some(start),
                    None if arrived >= rows || self.known.back() == Some(&rows) => Some(rows),
                    None => None,
                }
            }
            Start::RangeBack(offset) => self.range_start(offset, true, row, arrived, rows)?,
            Start::RangeAhead(offset) => self.range_start(offset, false, row, arrived, rows)?,
        })
    }

    /// The first row whose order value is not before the `row`-th's moved by `offset` (back when `preceding`), as the
    /// original's search: the pointer only moves forward. `None` while the rows read back are all before it.
    fn range_start(
        &mut self,
        offset: &ScalarValue,
        preceding: bool,
        row: u64,
        arrived: u64,
        rows: u64,
    ) -> Result<Option<u64>> {
        let options = self.options;
        let order = self
            .order
            .as_ref()
            .ok_or_else(|| SqlError::Internal("a RANGE frame without its order".into()))?;
        let value = order.value(row)?;
        let target = if value.is_null() {
            Some(value)
        } else if preceding == options.descending {
            value.add_checked(offset).ok()
        } else if value.is_unsigned() && value < *offset {
            Some(value.sub(&value)?)
        } else {
            value.sub_checked(offset).ok()
        };
        // Past the range of the type the bound is beyond the edge of the partition.
        let Some(target) = target else {
            return Ok(Some(if preceding { self.lo } else { rows }));
        };
        let target = [target];
        while self.lo < arrived
            && compare_rows(&[order.value(self.lo)?], &target, &[options])?.is_lt()
        {
            self.lo += 1;
        }
        Ok((self.lo < arrived || arrived >= rows).then_some(self.lo))
    }

    /// Where the current row's peer group (the first of `known`) ends; `None` while it is not known.
    pub(super) fn group_end(&self, arrived: u64, rows: u64) -> Option<u64> {
        // `known` starts with the current row's group.
        match self.known.get(1) {
            Some(&end) => Some(end),
            None if arrived >= rows => Some(rows),
            None => None,
        }
    }
}
