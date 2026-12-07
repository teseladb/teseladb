// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership

//! Frames of ROWS, RANGE and GROUPS computed row by row: offsets, overflows, nulls, appended rows and
//! pruning.

use super::*;

use teseladb_columns::array::{Float64Array, Int64Array, ListArray, UInt64Array};
use teseladb_columns::datatypes::{Field, Int64Type, Schema};

const ASC: SortOptions = SortOptions { descending: false, nulls_first: false };

fn frame(
    units: WindowFrameUnits,
    start: WindowFrameBound,
    end: WindowFrameBound,
) -> Rc<WindowFrame> {
    Rc::new(WindowFrame::new_bounds(units, start, end))
}

fn preceding(v: ScalarValue) -> WindowFrameBound {
    WindowFrameBound::Preceding(v)
}

fn following(v: ScalarValue) -> WindowFrameBound {
    WindowFrameBound::Following(v)
}

/// The frame of each row, each search starting where the previous one ended.
fn ranges(
    frame: &Rc<WindowFrame>,
    columns: &[ArrayRef],
    sort: Vec<SortOptions>,
) -> Result<Vec<Range<usize>>> {
    let mut context = WindowFrameContext::new(Rc::clone(frame), sort);
    let length = columns[0].len();
    let mut last = 0..0;
    let mut out = Vec::new();
    for idx in 0..length {
        last = context.calculate_range(columns, &last, length, idx)?;
        out.push(last.clone());
    }
    Ok(out)
}

#[test]
fn range_offsets_on_ascending_values_reach_the_values_within_the_offset() -> Result<()> {
    let columns: [ArrayRef; 1] =
        [Rc::new(Float64Array::from(vec![5.0, 7.0, 8.0, 8.0, 9., 10., 10., 10., 11.]))];
    let one = ScalarValue::Float64(Some(1.0));
    let f = frame(WindowFrameUnits::Range, preceding(one.clone()), following(one));
    assert_eq!(
        ranges(&f, &columns, vec![ASC])?,
        vec![0..1, 1..4, 1..5, 1..5, 2..8, 4..9, 4..9, 4..9, 5..9]
    );
    Ok(())
}

#[test]
fn range_offsets_on_descending_values_mirror_the_ascending_ones() -> Result<()> {
    let columns: [ArrayRef; 1] =
        [Rc::new(Float64Array::from(vec![11.0, 10., 10., 10., 9., 8., 8., 7., 5.]))];
    let one = ScalarValue::Float64(Some(1.0));
    let f = frame(WindowFrameUnits::Range, preceding(one.clone()), following(one));
    let desc = SortOptions { descending: true, nulls_first: false };
    assert_eq!(
        ranges(&f, &columns, vec![desc])?,
        vec![0..4, 0..5, 0..5, 0..5, 1..7, 4..8, 4..8, 5..8, 8..9]
    );
    Ok(())
}

#[test]
fn range_offset_past_the_type_reaches_the_partition_edge() -> Result<()> {
    let columns: [ArrayRef; 1] = [Rc::new(Int64Array::from(vec![i64::MIN, 0, i64::MAX]))];
    let one = ScalarValue::Int64(Some(1));
    let f = frame(WindowFrameUnits::Range, preceding(one.clone()), following(one));
    // MIN - 1 starts at the edge of the search; MAX + 1 ends at the partition's end.
    assert_eq!(ranges(&f, &columns, vec![ASC])?, vec![0..1, 1..2, 2..3]);
    Ok(())
}

#[test]
fn range_offset_below_an_unsigned_value_starts_at_zero() -> Result<()> {
    let columns: [ArrayRef; 1] = [Rc::new(UInt64Array::from(vec![1, 2, 10]))];
    let f = frame(
        WindowFrameUnits::Range,
        preceding(ScalarValue::UInt64(Some(5))),
        WindowFrameBound::CurrentRow,
    );
    assert_eq!(ranges(&f, &columns, vec![ASC])?, vec![0..1, 0..2, 2..3]);
    Ok(())
}

#[test]
fn range_offset_of_a_null_row_frames_the_null_peers() -> Result<()> {
    let columns: [ArrayRef; 1] = [Rc::new(Float64Array::from(vec![None, Some(1.0), Some(2.0)]))];
    let one = ScalarValue::Float64(Some(1.0));
    let f = frame(WindowFrameUnits::Range, preceding(one.clone()), following(one));
    let nulls_first = SortOptions { descending: false, nulls_first: true };
    assert_eq!(ranges(&f, &columns, vec![nulls_first])?, vec![0..1, 1..3, 1..3]);
    Ok(())
}

#[test]
fn range_unbounded_ends_take_the_whole_partition() -> Result<()> {
    let columns: [ArrayRef; 1] = [Rc::new(Float64Array::from(vec![1.0, 2.0, 2.0]))];
    let f = frame(
        WindowFrameUnits::Range,
        WindowFrameBound::CurrentRow,
        following(ScalarValue::Float64(None)),
    );
    assert_eq!(ranges(&f, &columns, vec![ASC])?, vec![0..3, 1..3, 1..3]);
    let f = frame(
        WindowFrameUnits::Range,
        preceding(ScalarValue::Float64(Some(1.0))),
        preceding(ScalarValue::Float64(Some(0.5))),
    );
    // Each frame ends with the rows at least half a unit before the current one.
    assert_eq!(ranges(&f, &columns, vec![ASC])?, vec![0..0, 0..1, 0..1]);
    Ok(())
}

#[test]
fn range_offset_without_an_order_is_an_error() {
    let columns: [ArrayRef; 1] = [Rc::new(Float64Array::from(vec![1.0]))];
    let f = frame(
        WindowFrameUnits::Range,
        preceding(ScalarValue::Float64(Some(1.0))),
        WindowFrameBound::CurrentRow,
    );
    let err = ranges(&f, &columns, vec![]).unwrap_err();
    assert!(err.to_string().contains("Sort options unexpectedly absent"), "{err}");
}

#[test]
fn nested_peer_cache_is_rebuilt_for_other_columns_and_shows_its_width() -> Result<()> {
    let list = |values: [i64; 2]| -> ArrayRef {
        Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(
            values.into_iter().map(|v| Some(vec![Some(v)])),
        ))
    };
    let f =
        frame(WindowFrameUnits::Range, WindowFrameBound::CurrentRow, WindowFrameBound::CurrentRow);
    let mut state = WindowFrameStateRange::new(vec![ASC, ASC]);
    let one = [list([1, 1])];
    assert_eq!(state.calculate_range(&f, &(0..0), &one, 2, 0)?, 0..2);
    assert!(format!("{state:?}").contains("RangePeerComparator { num_columns: 1, .. }"));
    // Two key columns: the cached comparator of one column does not serve them.
    let two = [list([1, 1]), list([1, 2])];
    assert_eq!(state.calculate_range(&f, &(0..0), &two, 2, 0)?, 0..1);
    assert!(format!("{state:?}").contains("num_columns: 2"));
    Ok(())
}

#[test]
fn rows_offsets_clamp_to_the_partition() -> Result<()> {
    let columns: [ArrayRef; 1] = [Rc::new(Float64Array::from(vec![0.0; 5]))];
    let f = frame(
        WindowFrameUnits::Rows,
        preceding(ScalarValue::UInt64(Some(3))),
        preceding(ScalarValue::UInt64(Some(1))),
    );
    assert_eq!(ranges(&f, &columns, vec![])?, vec![0..0, 0..1, 0..2, 0..3, 1..4]);
    let f = frame(
        WindowFrameUnits::Rows,
        following(ScalarValue::UInt64(Some(u64::MAX))),
        following(ScalarValue::UInt64(None)),
    );
    assert_eq!(ranges(&f, &columns, vec![])?, vec![5..5; 5]);
    Ok(())
}

#[test]
fn rows_frames_the_planner_never_builds_are_errors() {
    let columns: [ArrayRef; 1] = [Rc::new(Float64Array::from(vec![0.0]))];
    let cases = [
        (following(ScalarValue::UInt64(None)), WindowFrameBound::CurrentRow, "UNBOUNDED FOLLOWING"),
        (WindowFrameBound::CurrentRow, preceding(ScalarValue::UInt64(None)), "UNBOUNDED PRECEDING"),
        (preceding(ScalarValue::Int64(Some(1))), WindowFrameBound::CurrentRow, "UInt64"),
        (WindowFrameBound::CurrentRow, following(ScalarValue::Int64(Some(1))), "UInt64"),
    ];
    for (start, end, message) in cases {
        let f = frame(WindowFrameUnits::Rows, start, end);
        let err = ranges(&f, &columns, vec![]).unwrap_err();
        assert!(err.to_string().contains(message), "{err}");
    }
}

#[test]
fn groups_offset_of_another_type_is_an_error() {
    let columns: [ArrayRef; 1] = [Rc::new(Float64Array::from(vec![0.0]))];
    let f = frame(
        WindowFrameUnits::Groups,
        preceding(ScalarValue::Int64(Some(1))),
        WindowFrameBound::CurrentRow,
    );
    let err = ranges(&f, &columns, vec![ASC]).unwrap_err();
    assert!(err.to_string().contains("non-UInt64 value in a GROUPS"), "{err}");
}

#[test]
fn groups_last_group_grows_with_appended_peers() -> Result<()> {
    let columns: [ArrayRef; 1] = [Rc::new(Float64Array::from(vec![1.0, 1.0, 1.0, 2.0]))];
    let f =
        frame(WindowFrameUnits::Groups, WindowFrameBound::CurrentRow, WindowFrameBound::CurrentRow);
    let mut context = WindowFrameContext::new(f, vec![ASC]);
    // Only two rows have arrived: the group of 1 ends at the second.
    assert_eq!(context.calculate_range(&columns, &(0..0), 2, 0)?, 0..2);
    // The third row is another 1: the same group now ends after it.
    assert_eq!(context.calculate_range(&columns, &(0..2), 4, 1)?, 0..3);
    assert_eq!(context.calculate_range(&columns, &(0..3), 4, 3)?, 3..4);
    Ok(())
}

#[test]
fn pruning_drops_the_groups_before_the_kept_rows() -> Result<()> {
    let f =
        frame(WindowFrameUnits::Groups, WindowFrameBound::CurrentRow, WindowFrameBound::CurrentRow);
    let one = ScalarValue::Float64(Some(1.0));
    let two = ScalarValue::Float64(Some(2.0));
    let groups = WindowFrameStateGroups {
        group_end_indices: VecDeque::from([(vec![one], 2), (vec![two.clone()], 5)]),
        current_group_idx: 1,
    };
    let mut state = WindowAggState::new(&DataType::Float64)?;
    state.window_frame_range = 2..5;
    state.last_calculated_index = 3;
    state.window_frame_ctx = Some(WindowFrameContext::Groups { window_frame: f, state: groups });
    state.prune_state(2);
    assert_eq!(state.window_frame_range, 0..3);
    assert_eq!(state.last_calculated_index, 1);
    assert_eq!(state.offset_pruned_rows, 2);
    let Some(WindowFrameContext::Groups { state: groups, .. }) = &state.window_frame_ctx else {
        panic!("groups context expected");
    };
    assert_eq!(groups.group_end_indices, VecDeque::from([(vec![two], 3)]));
    assert_eq!(groups.current_group_idx, 0);
    // A state without a frame context prunes its indices only.
    let mut bare = WindowAggState::new(&DataType::Float64)?;
    bare.window_frame_range = 1..1;
    bare.last_calculated_index = 1;
    bare.prune_state(1);
    assert_eq!((bare.window_frame_range, bare.last_calculated_index), (0..0, 0));
    Ok(())
}

#[test]
fn up_to_date_until_new_rows_or_the_partition_end() -> Result<()> {
    let schema = Rc::new(Schema::new(vec![Field::new("v", DataType::UInt64, false)]));
    let mut partition = PartitionBatchState::new(Rc::clone(&schema));
    assert_eq!((partition.n_rows_received, partition.is_end), (0, false));
    let mut state = WindowAggState::new(&DataType::UInt64)?;
    assert!(state.is_up_to_date_with(&partition));

    let batch =
        RecordBatch::try_new(Rc::clone(&schema), vec![Rc::new(UInt64Array::from(vec![1, 2]))])?;
    partition.extend(&batch)?;
    assert!(!state.is_up_to_date_with(&partition));
    state.update(&ScalarValue::UInt64(Some(0)).to_array_of_size(2)?, &partition)?;
    assert!(state.is_up_to_date_with(&partition));

    // The end of the partition asks for one last pass, after which the state is current.
    partition.is_end = true;
    assert!(!state.is_up_to_date_with(&partition));
    state.update(&ScalarValue::UInt64(Some(0)).to_array_of_size(0)?, &partition)?;
    assert!(state.is_up_to_date_with(&partition));
    Ok(())
}
