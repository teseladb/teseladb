//! Regions of one output that the tasks of a split write in place (026 FR-124, T280), as the original's tasks write
//! their share of `C` or of a convolution's output through the same pointer with its leading dimension.
//!
//! A region is a matrix of `rows × cols` elements whose rows lie `ld` apart from `offset` on. A share of columns of a
//! product is such a region and is not contiguous in the output, so it cannot be a slice of its own: two slices
//! spanning each other's rows would alias. [`split_regions`] checks that the regions lie inside the output and that no
//! element belongs to two of them, and hands each task a [`StridedMut`], which only ever lends one of its rows at a
//! time, or the raw pointer to a kernel that writes inside its rows and columns.
//!
//! `unsafe` here (D-151): the rows a [`StridedMut`] lends are built from its pointer. Every view comes from
//! [`StridedMut::new`] or [`split_regions`], which check its bounds against the slice it borrows, or from
//! [`StridedMut::sub`], which checks the part against the view; the regions of a split are disjoint element by element,
//! so the rows lent by two views never overlap.
#![allow(unsafe_code)]

use std::fmt;
use std::marker::PhantomData;
use std::ops::Range;

/// A region of an output: `rows` rows of `cols` elements, the first at `offset`, each `ld` after the one before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    /// The first element of the first row.
    pub offset: usize,
    /// The rows of the region.
    pub rows: usize,
    /// The elements of each row.
    pub cols: usize,
    /// The distance between two rows.
    pub ld: usize,
}

impl Region {
    /// Whether the region holds no element.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows == 0 || self.cols == 0
    }

    /// One past its last element, or `None` past the address space, of a region holding an element ([`check`] asks
    /// only for those).
    fn end(&self) -> Option<usize> {
        (self.rows - 1).checked_mul(self.ld)?.checked_add(self.offset)?.checked_add(self.cols)
    }
}

/// Why a region was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionError {
    /// The region ends past the output.
    OutOfBounds,
    /// A region of more than one row is wider than its leading dimension: its own rows overlap.
    RowsOverlap,
    /// Two regions share an element.
    Overlap,
}

impl fmt::Display for RegionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RegionError::OutOfBounds => "a region ends past its output",
            RegionError::RowsOverlap => "a region is wider than the distance between its rows",
            RegionError::Overlap => "two regions of one output share an element",
        })
    }
}

impl std::error::Error for RegionError {}

/// Checks one region against an output of `len` elements.
fn check(region: &Region, len: usize) -> Result<(), RegionError> {
    if region.is_empty() {
        return Ok(());
    }
    if region.rows > 1 && region.ld < region.cols {
        return Err(RegionError::RowsOverlap);
    }
    match region.end() {
        Some(end) if end <= len => Ok(()),
        _ => Err(RegionError::OutOfBounds),
    }
}

/// The rows and columns of a region in the grid of its leading dimension, when none of its rows crosses the end of a
/// row of that grid.
fn rectangle(region: &Region) -> Option<(Range<usize>, Range<usize>)> {
    if region.ld == 0 {
        return None;
    }
    let (row, col) = (region.offset / region.ld, region.offset % region.ld);
    (col + region.cols <= region.ld).then(|| (row..row + region.rows, col..col + region.cols))
}

/// Whether two ranges share a value.
fn meet(x: &Range<usize>, y: &Range<usize>) -> bool {
    x.start < y.end && y.start < x.end
}

/// Whether two checked, non-empty regions share an element.
fn overlap(x: &Region, y: &Region) -> bool {
    if x.ld == y.ld
        && let (Some((xr, xc)), Some((yr, yc))) = (rectangle(x), rectangle(y))
    {
        return meet(&xr, &yr) && meet(&xc, &yc);
    }
    let rows =
        |r: Region| (0..r.rows).map(move |i| r.offset + i * r.ld..r.offset + i * r.ld + r.cols);
    // Both lists of rows ascend, so one walk of the two finds any element they share.
    let (mut a, mut b) = (rows(*x).peekable(), rows(*y).peekable());
    while let (Some(p), Some(q)) = (a.peek(), b.peek()) {
        if meet(p, q) {
            return true;
        }
        if p.end <= q.start {
            a.next();
        } else {
            b.next();
        }
    }
    false
}

/// A region of an output lent to one task: it writes its elements in place and none outside them.
pub struct StridedMut<'a, T> {
    /// The first element; when the view holds an element, `(rows - 1) · ld + cols` elements from here lie in the
    /// borrowed output.
    ptr: *mut T,
    rows: usize,
    cols: usize,
    ld: usize,
    marker: PhantomData<&'a mut [T]>,
}

// SAFETY: a view is the only way to its elements while it lives (it borrows the output mutably, and the views of one
// split share no element), so moving it to another thread moves a unique borrow of `T`s, as for `&mut [T]`.
unsafe impl<T: Send> Send for StridedMut<'_, T> {}

impl<T> fmt::Debug for StridedMut<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StridedMut")
            .field("rows", &self.rows)
            .field("cols", &self.cols)
            .field("ld", &self.ld)
            .finish()
    }
}

impl<'a, T> StridedMut<'a, T> {
    /// The region of `rows × cols` with leading dimension `ld` at the start of `output`.
    ///
    /// # Errors
    ///
    /// [`RegionError`] when the region does not fit in `output` or its rows overlap.
    pub fn new(
        output: &'a mut [T],
        rows: usize,
        cols: usize,
        ld: usize,
    ) -> Result<StridedMut<'a, T>, RegionError> {
        let region = Region { offset: 0, rows, cols, ld };
        check(&region, output.len())?;
        Ok(StridedMut { ptr: output.as_mut_ptr(), rows, cols, ld, marker: PhantomData })
    }

    /// The rows of the region.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The elements of each row.
    #[must_use]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// The distance between two rows in the output.
    #[must_use]
    pub fn ld(&self) -> usize {
        self.ld
    }

    /// Whether the view holds no element.
    fn is_empty(&self) -> bool {
        self.rows == 0 || self.cols == 0
    }

    /// Row `row`, its `cols` elements.
    ///
    /// # Panics
    ///
    /// If `row` is not below `rows`.
    pub fn row_mut(&mut self, row: usize) -> &mut [T] {
        assert!(row < self.rows, "row {row} of a region of {} rows", self.rows);
        if self.cols == 0 {
            return &mut [];
        }
        // SAFETY: the view holds an element, so `row · ld + cols ≤ (rows - 1) · ld + cols` elements from `ptr` lie in
        // the borrowed output (the view's invariant); the row belongs to this view alone and `&mut self` keeps it
        // from being lent twice.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.add(row * self.ld), self.cols) }
    }

    /// Row `row`, its `cols` elements, to read.
    ///
    /// # Panics
    ///
    /// If `row` is not below `rows`.
    #[must_use]
    pub fn row(&self, row: usize) -> &[T] {
        assert!(row < self.rows, "row {row} of a region of {} rows", self.rows);
        if self.cols == 0 {
            return &[];
        }
        // SAFETY: as in `row_mut`; `&self` lends no row mutably while this one lives.
        unsafe { std::slice::from_raw_parts(self.ptr.add(row * self.ld), self.cols) }
    }

    /// The whole region as one slice when its rows follow one another (one row, or `ld == cols`).
    pub fn contiguous_mut(&mut self) -> Option<&mut [T]> {
        if self.is_empty() {
            return Some(&mut []);
        }
        if self.rows > 1 && self.ld != self.cols {
            return None;
        }
        // SAFETY: with one row, or rows `cols` apart, the region is the `rows · cols` elements from `ptr`, all inside
        // the borrowed output and all of this view's own.
        Some(unsafe { std::slice::from_raw_parts_mut(self.ptr, self.rows * self.cols) })
    }

    /// The part of rows `rows` and columns `cols` of the view, borrowed from it.
    ///
    /// # Panics
    ///
    /// If a range ends past the view or starts after its end.
    pub fn sub(&mut self, rows: Range<usize>, cols: Range<usize>) -> StridedMut<'_, T> {
        assert!(
            rows.start <= rows.end && rows.end <= self.rows,
            "rows {rows:?} of a region of {} rows",
            self.rows
        );
        assert!(
            cols.start <= cols.end && cols.end <= self.cols,
            "columns {cols:?} of a region of {} columns",
            self.cols
        );
        let (count_rows, count_cols) = (rows.len(), cols.len());
        let ptr = if count_rows == 0 || count_cols == 0 {
            self.ptr
        } else {
            // SAFETY: the part holds an element, so its first one, row `rows.start < self.rows` and column
            // `cols.start < self.cols`, lies inside this view and so inside the borrowed output.
            unsafe { self.ptr.add(rows.start * self.ld + cols.start) }
        };
        StridedMut { ptr, rows: count_rows, cols: count_cols, ld: self.ld, marker: PhantomData }
    }

    /// The whole view, borrowed from it.
    pub fn reborrow(&mut self) -> StridedMut<'_, T> {
        StridedMut {
            ptr: self.ptr,
            rows: self.rows,
            cols: self.cols,
            ld: self.ld,
            marker: PhantomData,
        }
    }

    /// The first element, for a kernel that writes rows below `rows` and columns below `cols` with stride `ld`.
    pub(crate) fn as_mut_ptr(&mut self) -> *mut T {
        self.ptr
    }
}

impl<T: Copy> StridedMut<'_, T> {
    /// Sets every element of the region to `value`.
    pub fn fill(&mut self, value: T) {
        for row in 0..self.rows {
            self.row_mut(row).fill(value);
        }
    }
}

/// Lends each region of `regions` of `output` to a task of its own, in the order given.
///
/// # Errors
///
/// [`RegionError`] when a region does not fit in `output`, its rows overlap, or two regions share an element.
pub fn split_regions<'a, T>(
    output: &'a mut [T],
    regions: &[Region],
) -> Result<Vec<StridedMut<'a, T>>, RegionError> {
    for region in regions {
        check(region, output.len())?;
    }
    let full: Vec<&Region> = regions.iter().filter(|r| !r.is_empty()).collect();
    for (i, x) in full.iter().enumerate() {
        if full[i + 1..].iter().any(|y| overlap(x, y)) {
            return Err(RegionError::Overlap);
        }
    }
    let base = output.as_mut_ptr();
    Ok(regions
        .iter()
        .map(|r| {
            let ptr = if r.is_empty() {
                base
            } else {
                // SAFETY: the region was checked to end inside `output`, so its first element is inside too.
                unsafe { base.add(r.offset) }
            };
            StridedMut { ptr, rows: r.rows, cols: r.cols, ld: r.ld, marker: PhantomData }
        })
        .collect())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "inplace_tests.rs"]
mod tests;
