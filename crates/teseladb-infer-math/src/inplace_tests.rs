//! Small enough for Miri: the regions of a split, their refusals and their writes in place.

use super::{Region, RegionError, StridedMut, split_regions};

fn region(offset: usize, rows: usize, cols: usize, ld: usize) -> Region {
    Region { offset, rows, cols, ld }
}

/// The shares of columns `[0, 3)`, `[3, 5)` of a 3 × 5 matrix, the split of a product along `N`.
fn column_shares() -> [Region; 2] {
    [region(0, 3, 3, 5), region(3, 3, 2, 5)]
}

#[test]
fn shares_of_columns_write_their_columns_in_place() {
    let mut c = vec![0u32; 15];
    let mut views = split_regions(&mut c, &column_shares()).expect("disjoint shares");
    for (share, view) in views.iter_mut().enumerate() {
        for row in 0..view.rows() {
            for (col, x) in view.row_mut(row).iter_mut().enumerate() {
                *x = (share as u32 + 1) * 100 + row as u32 * 10 + col as u32;
            }
        }
    }
    drop(views);
    assert_eq!(c, [100, 101, 102, 200, 201, 110, 111, 112, 210, 211, 120, 121, 122, 220, 221]);
}

#[test]
fn overlapping_regions_are_refused() {
    let mut c = vec![0u8; 15];
    // One column shared by two shares of columns.
    let shared_column = [region(0, 3, 3, 5), region(2, 3, 2, 5)];
    assert_eq!(split_regions(&mut c, &shared_column).err(), Some(RegionError::Overlap));
    // One row shared by two shares of rows.
    let shared_row = [region(0, 2, 5, 5), region(5, 2, 5, 5)];
    assert_eq!(split_regions(&mut c, &shared_row).err(), Some(RegionError::Overlap));
    // Different leading dimensions: row 1 of the first (5..7) meets the second (6..7).
    let mixed = [region(0, 2, 2, 5), region(6, 1, 1, 3)];
    assert_eq!(split_regions(&mut c, &mixed).err(), Some(RegionError::Overlap));
    // A share whose rows wrap past the grid's row meets the next row's first columns.
    let wrapping = [region(4, 2, 2, 5), region(5, 1, 1, 5)];
    assert_eq!(split_regions(&mut c, &wrapping).err(), Some(RegionError::Overlap));
}

#[test]
fn disjoint_regions_of_other_shapes_are_lent() {
    let mut c = vec![0u8; 15];
    // Different leading dimensions that interleave without meeting, and an empty region anywhere.
    let mixed = [region(0, 2, 2, 5), region(2, 2, 3, 5), region(10, 1, 5, 0), region(99, 0, 4, 1)];
    assert_eq!(split_regions(&mut c, &mixed).map(|v| v.len()), Ok(4));
    let wrapping = [region(4, 2, 2, 5), region(6, 1, 3, 5)];
    assert_eq!(split_regions(&mut c, &wrapping).map(|v| v.len()), Ok(2));
}

#[test]
fn regions_out_of_their_output_or_wider_than_their_rows_are_refused() {
    let mut c = vec![0u8; 15];
    assert_eq!(split_regions(&mut c, &[region(3, 3, 3, 5)]).err(), Some(RegionError::OutOfBounds));
    assert_eq!(split_regions(&mut c, &[region(0, 2, 6, 5)]).err(), Some(RegionError::RowsOverlap));
    assert_eq!(
        split_regions(&mut c, &[region(usize::MAX, 2, 1, usize::MAX)]).err(),
        Some(RegionError::OutOfBounds)
    );
    assert_eq!(StridedMut::new(&mut c, 4, 5, 5).err(), Some(RegionError::OutOfBounds));
    assert_eq!(StridedMut::new(&mut c, 3, 5, 5).map(|v| v.rows()), Ok(3));
}

#[test]
fn a_part_of_a_view_writes_inside_its_rows_and_columns() {
    let mut c = vec![0i32; 12];
    let mut view = StridedMut::new(&mut c, 3, 4, 4).expect("fits");
    let mut part = view.sub(1..3, 1..3);
    assert_eq!((part.rows(), part.cols(), part.ld()), (2, 2, 4));
    part.fill(7);
    assert!(part.contiguous_mut().is_none());
    assert_eq!(view.sub(0..0, 0..4).rows(), 0);
    assert_eq!(view.row(1), [0, 7, 7, 0]);
    assert_eq!(view.reborrow().contiguous_mut().map(|s| s.len()), Some(12));
    assert_eq!(c, [0, 0, 0, 0, 0, 7, 7, 0, 0, 7, 7, 0]);
}

#[test]
fn one_row_regions_with_no_leading_dimension_meet_only_where_their_columns_do() {
    let mut c = vec![0u8; 15];
    let apart = [region(0, 1, 3, 0), region(3, 1, 2, 0)];
    assert_eq!(split_regions(&mut c, &apart).map(|v| v.len()), Ok(2));
    let meeting = [region(0, 1, 3, 0), region(2, 1, 2, 0)];
    assert_eq!(split_regions(&mut c, &meeting).err(), Some(RegionError::Overlap));
}

#[test]
fn a_view_of_rows_without_columns_lends_empty_rows_and_an_empty_slice() {
    let mut c = vec![0u8; 4];
    let mut view = StridedMut::new(&mut c, 2, 0, 2).expect("an empty region fits");
    assert!(view.row_mut(1).is_empty());
    assert!(view.row(0).is_empty());
    assert_eq!(view.contiguous_mut().map(|s| s.len()), Some(0));
    assert_eq!(view.sub(0..2, 0..0).cols(), 0);
}

#[test]
fn a_view_of_one_row_is_contiguous_whatever_its_leading_dimension() {
    let mut c = vec![1u8; 10];
    let mut view = StridedMut::new(&mut c, 1, 3, 7).expect("fits");
    assert_eq!(view.contiguous_mut().map(|s| s.len()), Some(3));
}

#[test]
fn views_and_refusals_describe_themselves() {
    let mut c = vec![0u8; 6];
    let view = StridedMut::new(&mut c, 2, 3, 3).expect("fits");
    assert_eq!(format!("{view:?}"), "StridedMut { rows: 2, cols: 3, ld: 3 }");
    let messages = [RegionError::OutOfBounds, RegionError::RowsOverlap, RegionError::Overlap]
        .map(|e| e.to_string());
    assert_eq!(
        messages,
        [
            "a region ends past its output",
            "a region is wider than the distance between its rows",
            "two regions of one output share an element",
        ]
    );
}

#[test]
#[should_panic(expected = "rows 2..1 of a region of 3 rows")]
fn a_part_whose_rows_start_after_their_end_panics() {
    let mut c = vec![0i32; 12];
    let mut view = StridedMut::new(&mut c, 3, 4, 4).expect("fits");
    #[allow(clippy::reversed_empty_ranges)]
    let _ = view.sub(2..1, 0..1);
}

#[test]
#[should_panic(expected = "rows 0..4 of a region of 3 rows")]
fn a_part_with_rows_past_its_view_panics() {
    let mut c = vec![0i32; 12];
    let mut view = StridedMut::new(&mut c, 3, 4, 4).expect("fits");
    let _ = view.sub(0..4, 0..1);
}

#[test]
#[should_panic(expected = "columns 3..2 of a region of 4 columns")]
fn a_part_whose_columns_start_after_their_end_panics() {
    let mut c = vec![0i32; 12];
    let mut view = StridedMut::new(&mut c, 3, 4, 4).expect("fits");
    #[allow(clippy::reversed_empty_ranges)]
    let _ = view.sub(0..1, 3..2);
}

#[test]
#[should_panic(expected = "columns")]
fn a_part_past_its_view_panics() {
    let mut c = vec![0i32; 12];
    let mut view = StridedMut::new(&mut c, 3, 4, 4).expect("fits");
    let _ = view.sub(0..1, 2..5);
}

// The threads below belong to the tests (`scripts/check-deps.sh` reads each file alone).
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod threads {
    use super::{column_shares, split_regions};

    #[test]
    fn shares_write_in_place_from_threads_of_their_own() {
        let mut c = vec![0u64; 15];
        let views = split_regions(&mut c, &column_shares()).expect("disjoint shares");
        std::thread::scope(|scope| {
            for (share, mut view) in views.into_iter().enumerate() {
                scope.spawn(move || {
                    for row in 0..view.rows() {
                        view.row_mut(row).fill(share as u64 + 1);
                    }
                });
            }
        });
        assert_eq!(c, [1, 1, 1, 2, 2, 1, 1, 1, 2, 2, 1, 1, 1, 2, 2]);
    }
}
