//! The window functions (025 FR-012, FR-051): numbering, ranks over the peers of each row, shifts with their
//! defaults, the first, last and N-th value of a frame and the distributions, evaluated over a partition.

use std::ops::Range;
use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, AsArray, Int64Array};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Float64Type, Int64Type, UInt64Type};
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::{Column, Literal};
use teseladb_sqlfn::window;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::window_state::WindowAggState;
use teseladb_sqlplan::expr::{LimitEffect, PartitionEvaluator, WindowUDF};
use teseladb_sqlplan::function_args::window::expr::ExpressionArgs;
use teseladb_sqlplan::function_args::window::field::WindowUDFFieldArgs;
use teseladb_sqlplan::function_args::window::partition::PartitionEvaluatorArgs;

/// The evaluator of `function` over the column `c0` of `kind` and the literal arguments after it.
fn evaluator(
    function: &WindowUDF,
    kind: Option<DataType>,
    literals: &[ScalarValue],
) -> Result<Box<dyn PartitionEvaluator>> {
    let mut exprs: Vec<Rc<dyn PhysicalExpr>> = Vec::new();
    let mut fields: Vec<FieldRef> = Vec::new();
    if let Some(kind) = kind {
        exprs.push(Rc::new(Column::new("c0", 0)));
        fields.push(Rc::new(Field::new("c0", kind, true)));
    }
    for literal in literals {
        exprs.push(Rc::new(Literal::new(literal.clone())));
        fields.push(Rc::new(Field::new("l", literal.data_type(), true)));
    }
    function.partition_evaluator_factory(PartitionEvaluatorArgs::new(&exprs, &fields, false, false))
}

/// The ranges of the peers of a partition of `rows` rows whose sorted keys are `keys`.
fn peers(keys: &[i64]) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for at in 1..=keys.len() {
        if at == keys.len() || keys[at] != keys[start] {
            ranges.push(start..at);
            start = at;
        }
    }
    ranges
}

fn values() -> Vec<ArrayRef> {
    vec![Rc::new(Int64Array::from(vec![Some(10), None, Some(30), Some(40), Some(50)]))]
}

#[test]
fn rows_are_numbered_from_one() -> Result<()> {
    let mut numbering = evaluator(&window::row_number::row_number_udwf(), None, &[])?;
    let result = numbering.evaluate_all(&[], 4)?;
    assert_eq!(result.as_primitive::<UInt64Type>().values().to_vec(), vec![1, 2, 3, 4]);
    Ok(())
}

#[test]
fn peers_share_their_rank_and_the_distributions_count_them() -> Result<()> {
    let keys = [1, 1, 2, 3, 3, 3];
    let ranks = peers(&keys);
    let rank = |function: Rc<WindowUDF>| -> Result<ArrayRef> {
        let evaluator = evaluator(&function, None, &[])?;
        assert!(evaluator.include_rank(), "{}", function.name());
        evaluator.evaluate_all_with_rank(keys.len(), &ranks)
    };
    assert_eq!(
        rank(window::rank::rank_udwf())?.as_primitive::<UInt64Type>().values().to_vec(),
        vec![1, 1, 3, 4, 4, 4]
    );
    assert_eq!(
        rank(window::rank::dense_rank_udwf())?.as_primitive::<UInt64Type>().values().to_vec(),
        vec![1, 1, 2, 3, 3, 3]
    );
    assert_eq!(
        rank(window::rank::percent_rank_udwf())?.as_primitive::<Float64Type>().values().to_vec(),
        vec![0.0, 0.0, 0.4, 0.6, 0.6, 0.6]
    );
    assert_eq!(
        rank(window::cume_dist::cume_dist_udwf())?.as_primitive::<Float64Type>().values().to_vec(),
        vec![2.0 / 6.0, 2.0 / 6.0, 3.0 / 6.0, 1.0, 1.0, 1.0]
    );
    Ok(())
}

#[test]
fn ntile_spreads_the_rows_over_its_buckets() -> Result<()> {
    let mut ntile = evaluator(&window::ntile::ntile_udwf(), None, &[ScalarValue::Int64(Some(3))])?;
    let result = ntile.evaluate_all(&[], 7)?;
    assert_eq!(result.as_primitive::<UInt64Type>().values().to_vec(), vec![1, 1, 1, 2, 2, 3, 3]);
    Ok(())
}

#[test]
fn lag_and_lead_shift_the_rows_and_fill_with_their_default() -> Result<()> {
    let mut lag = evaluator(
        &window::lead_lag::lag_udwf(),
        Some(DataType::Int64),
        &[ScalarValue::Int64(Some(2)), ScalarValue::Int64(Some(-1))],
    )?;
    let result = lag.evaluate_all(&values(), 5)?;
    assert_eq!(
        result.as_primitive::<Int64Type>().iter().collect::<Vec<_>>(),
        vec![Some(-1), Some(-1), Some(10), None, Some(30)]
    );
    let mut lead = evaluator(
        &window::lead_lag::lead_udwf(),
        Some(DataType::Int64),
        &[ScalarValue::Int64(Some(1))],
    )?;
    let result = lead.evaluate_all(&values(), 5)?;
    assert_eq!(
        result.as_primitive::<Int64Type>().iter().collect::<Vec<_>>(),
        vec![None, Some(30), Some(40), Some(50), None]
    );
    Ok(())
}

#[test]
fn first_last_and_nth_values_read_the_frame_of_each_row() -> Result<()> {
    let frame = 1..4;
    let mut first = evaluator(&window::nth_value::first_value_udwf(), Some(DataType::Int64), &[])?;
    assert!(first.uses_window_frame());
    assert_eq!(first.evaluate(&values(), &frame)?, ScalarValue::Int64(None));
    let mut last = evaluator(&window::nth_value::last_value_udwf(), Some(DataType::Int64), &[])?;
    assert_eq!(last.evaluate(&values(), &frame)?, ScalarValue::Int64(Some(40)));
    let mut nth = evaluator(
        &window::nth_value::nth_value_udwf(),
        Some(DataType::Int64),
        &[ScalarValue::Int64(Some(2))],
    )?;
    assert_eq!(nth.evaluate(&values(), &frame)?, ScalarValue::Int64(Some(30)));
    // A frame shorter than N has no N-th value.
    assert_eq!(nth.evaluate(&values(), &(3..4))?, ScalarValue::Int64(None));
    Ok(())
}

/// The evaluator of `function` over `c0` of `kind` and `literals`, read in reverse or ignoring nulls.
fn evaluator_with(
    function: &WindowUDF,
    kind: DataType,
    literals: &[ScalarValue],
    reversed: bool,
    ignore_nulls: bool,
) -> Result<Box<dyn PartitionEvaluator>> {
    let mut exprs: Vec<Rc<dyn PhysicalExpr>> = vec![Rc::new(Column::new("c0", 0))];
    let mut fields: Vec<FieldRef> = vec![Rc::new(Field::new("c0", kind, true))];
    for literal in literals {
        exprs.push(Rc::new(Literal::new(literal.clone())));
        fields.push(Rc::new(Field::new("l", literal.data_type(), true)));
    }
    function.partition_evaluator_factory(PartitionEvaluatorArgs::new(
        &exprs,
        &fields,
        reversed,
        ignore_nulls,
    ))
}

fn sparse() -> Vec<ArrayRef> {
    vec![Rc::new(Int64Array::from(vec![Some(10), None, Some(30), None, Some(50), Some(60)]))]
}

fn ints(array: &ArrayRef) -> Vec<Option<i64>> {
    array.as_primitive::<Int64Type>().iter().collect()
}

/// The values of `evaluator` row by row, each over the range it asks for.
fn row_by_row(
    evaluator: &mut dyn PartitionEvaluator,
    values: &[ArrayRef],
) -> Result<Vec<Option<i64>>> {
    let rows = values[0].len();
    (0..rows)
        .map(|row| {
            let range = evaluator.get_range(row, rows)?;
            match evaluator.evaluate(values, &range)? {
                ScalarValue::Int64(value) => Ok(value),
                other => panic!("an integer, not {other:?}"),
            }
        })
        .collect()
}

#[test]
fn lag_and_lead_ignoring_nulls_give_the_same_values_row_by_row_and_all_at_once() -> Result<()> {
    let lag = window::lead_lag::lag_udwf();
    let lead = window::lead_lag::lead_udwf();
    let cases = [
        (&lag, 1, None, vec![None, Some(10), Some(10), Some(30), Some(30), Some(50)]),
        (&lead, 1, None, vec![Some(30), Some(30), Some(50), Some(50), Some(60), None]),
        (&lag, 2, Some(-1), vec![Some(-1), Some(-1), Some(-1), Some(10), Some(10), Some(30)]),
        (&lead, 2, Some(-1), vec![Some(50), Some(50), Some(60), Some(60), Some(-1), Some(-1)]),
    ];
    for (function, offset, default, expected) in cases {
        let literals = [ScalarValue::Int64(Some(offset)), ScalarValue::Int64(default)];
        let mut all = evaluator_with(function, DataType::Int64, &literals, false, true)?;
        assert_eq!(
            ints(&all.evaluate_all(&sparse(), 6)?),
            expected,
            "{} {offset}",
            function.name()
        );
        let mut one = evaluator_with(function, DataType::Int64, &literals, false, true)?;
        assert_eq!(row_by_row(one.as_mut(), &sparse())?, expected, "{} {offset}", function.name());
    }
    // An offset as long as the partition gives the default; no offset gives the rows themselves.
    let literals = [ScalarValue::Int64(Some(9)), ScalarValue::Int64(Some(-1))];
    let mut far = evaluator_with(&lag, DataType::Int64, &literals, false, true)?;
    assert_eq!(ints(&far.evaluate_all(&sparse(), 6)?), vec![Some(-1); 6]);
    let literals = [ScalarValue::Int64(Some(0))];
    let mut same = evaluator_with(&lag, DataType::Int64, &literals, false, true)?;
    assert_eq!(ints(&same.evaluate_all(&sparse(), 6)?), ints(&sparse()[0]));
    // Without nulls in the column the plain shift applies.
    let mut dense = evaluator_with(&lead, DataType::Int64, &[], false, true)?;
    let full: Vec<ArrayRef> = vec![Rc::new(Int64Array::from(vec![1, 2, 3]))];
    assert_eq!(ints(&dense.evaluate_all(&full, 3)?), vec![Some(2), Some(3), None]);
    Ok(())
}

#[test]
fn lag_and_lead_shift_by_their_offset_or_give_the_default() -> Result<()> {
    let lag = window::lead_lag::lag_udwf();
    let lead = window::lead_lag::lead_udwf();
    // Read in reverse, a lag looks forward.
    let mut reversed =
        evaluator_with(&lag, DataType::Int64, &[ScalarValue::Int64(Some(1))], true, false)?;
    assert_eq!(
        ints(&reversed.evaluate_all(&sparse(), 6)?),
        vec![None, Some(30), None, Some(50), Some(60), None]
    );
    for offset in [0, 10, i64::MIN] {
        let literals = [ScalarValue::Int64(Some(offset)), ScalarValue::Int64(Some(-1))];
        let mut shifted = evaluator_with(&lag, DataType::Int64, &literals, false, false)?;
        let expected = if offset == 0 { ints(&sparse()[0]) } else { vec![Some(-1); 6] };
        assert_eq!(ints(&shifted.evaluate_all(&sparse(), 6)?), expected, "{offset}");
    }
    // Row by row without ignoring nulls.
    let mut one =
        evaluator_with(&lead, DataType::Int64, &[ScalarValue::Int64(Some(2))], false, false)?;
    assert_eq!(
        row_by_row(one.as_mut(), &sparse())?,
        vec![Some(30), None, Some(50), Some(60), None, None]
    );
    // A null offset is no shift; an offset that is not an integer is refused.
    let mut null_offset =
        evaluator_with(&lag, DataType::Int64, &[ScalarValue::Int64(None)], false, false)?;
    assert_eq!(ints(&null_offset.evaluate_all(&sparse(), 6)?), ints(&sparse()[0]));
    let refused =
        evaluator_with(&lag, DataType::Int64, &[ScalarValue::Float64(Some(1.5))], false, false);
    assert!(refused.is_err());
    Ok(())
}

#[test]
fn lag_and_lead_tell_how_far_they_reach_past_a_limit() {
    let lag = window::lead_lag::lag_udwf();
    let lead = window::lead_lag::lead_udwf();
    let column: Rc<dyn PhysicalExpr> = Rc::new(Column::new("c0", 0));
    let two: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(ScalarValue::Int64(Some(2))));
    let small: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(ScalarValue::Int32(Some(2))));
    assert!(matches!(
        lag.inner().limit_effect(&[Rc::clone(&column), Rc::clone(&two)]),
        LimitEffect::None
    ));
    assert!(matches!(
        lead.inner().limit_effect(&[Rc::clone(&column), Rc::clone(&two)]),
        LimitEffect::Relative(2)
    ));
    assert!(matches!(lead.inner().limit_effect(&[Rc::clone(&column)]), LimitEffect::Relative(1)));
    assert!(matches!(
        lead.inner().limit_effect(&[Rc::clone(&column), Rc::clone(&column)]),
        LimitEffect::Unknown
    ));
    assert!(matches!(
        lead.inner().limit_effect(&[Rc::clone(&column), small]),
        LimitEffect::Unknown
    ));
    assert!(matches!(lead.inner().limit_effect(&[]), LimitEffect::Unknown));
    assert!(matches!(
        window::nth_value::first_value_udwf().inner().limit_effect(&[column]),
        LimitEffect::None
    ));
}

#[test]
fn a_shift_of_null_takes_the_type_of_its_default() -> Result<()> {
    let lag = window::lead_lag::lag_udwf();
    let exprs: Vec<Rc<dyn PhysicalExpr>> = vec![
        Rc::new(Literal::new(ScalarValue::Null)),
        Rc::new(Literal::new(ScalarValue::Int64(Some(1)))),
        Rc::new(Literal::new(ScalarValue::Boolean(Some(false)))),
    ];
    let fields: Vec<FieldRef> = vec![
        Rc::new(Field::new("v", DataType::Null, true)),
        Rc::new(Field::new("o", DataType::Int64, true)),
        Rc::new(Field::new("d", DataType::Boolean, true)),
    ];
    let refined = lag.expressions(ExpressionArgs::new(&exprs, &fields));
    let literal = refined[0].downcast_ref::<Literal>().expect("a literal");
    assert_eq!(literal.value(), &ScalarValue::Boolean(None));
    let field = lag.field(WindowUDFFieldArgs::new(&fields, "lag"))?;
    assert_eq!((field.name().as_str(), field.data_type()), ("lag", &DataType::Boolean));
    // Without a default the null stays as it is.
    let alone = lag.expressions(ExpressionArgs::new(&exprs[..1], &fields[..1]));
    let literal = alone[0].downcast_ref::<Literal>().expect("a literal");
    assert_eq!(literal.value(), &ScalarValue::Null);
    Ok(())
}

#[test]
fn ntile_refuses_a_bucket_count_that_is_not_positive() {
    let ntile = window::ntile::ntile_udwf();
    for literal in
        [ScalarValue::Int64(None), ScalarValue::Int64(Some(0)), ScalarValue::Int64(Some(-2))]
    {
        assert!(evaluator(&ntile, None, std::slice::from_ref(&literal)).is_err(), "{literal:?}");
    }
    assert!(evaluator(&ntile, None, &[]).is_err());
}

fn state(frame: Range<usize>, out: ArrayRef) -> WindowAggState {
    WindowAggState {
        window_frame_range: frame,
        window_frame_ctx: None,
        last_calculated_index: out.len(),
        offset_pruned_rows: 0,
        out_col: out,
        n_row_result_missing: 0,
        n_rows_received: 0,
        is_end: false,
    }
}

#[test]
fn first_and_nth_values_settle_once_their_frame_holds_the_row() -> Result<()> {
    // FIRST_VALUE settles on its first result and keeps one row of the frame.
    let mut first = evaluator(&window::nth_value::first_value_udwf(), Some(DataType::Int64), &[])?;
    let mut frame = state(0..3, Rc::new(Int64Array::from(vec![10])));
    first.memoize(&mut frame)?;
    assert_eq!(frame.window_frame_range, 2..3);
    assert_eq!(first.evaluate(&values(), &(3..5))?, ScalarValue::Int64(Some(10)));
    let settled = first.evaluate_ranges(&values(), &[3..4, 4..5])?;
    assert_eq!(ints(&settled), vec![Some(10), Some(10)]);

    // LAST_VALUE keeps only the last row.
    let mut last = evaluator(&window::nth_value::last_value_udwf(), Some(DataType::Int64), &[])?;
    let mut frame = state(0..3, Rc::new(Int64Array::from(vec![10, 30])));
    last.memoize(&mut frame)?;
    assert_eq!(frame.window_frame_range, 2..3);

    // NTH_VALUE(2) settles once the frame holds two rows; NTH_VALUE(-2) keeps the last two.
    let nth = window::nth_value::nth_value_udwf();
    let mut second = evaluator(&nth, Some(DataType::Int64), &[ScalarValue::Int64(Some(2))])?;
    let mut frame = state(0..3, Rc::new(Int64Array::from(vec![10, 20, 30])));
    second.memoize(&mut frame)?;
    assert_eq!(second.evaluate(&values(), &(0..1))?, ScalarValue::Int64(Some(30)));
    let mut from_end = evaluator(&nth, Some(DataType::Int64), &[ScalarValue::Int64(Some(-2))])?;
    let mut frame = state(0..3, Rc::new(Int64Array::from(vec![10, 20, 30])));
    from_end.memoize(&mut frame)?;
    assert_eq!(frame.window_frame_range, 1..3);

    // Read in reverse, the second value is the second from the end.
    let mut reversed =
        evaluator_with(&nth, DataType::Int64, &[ScalarValue::Int64(Some(2))], true, false)?;
    assert_eq!(reversed.evaluate(&values(), &(0..5))?, ScalarValue::Int64(Some(40)));
    Ok(())
}

#[test]
fn values_of_a_frame_ignoring_nulls_skip_the_null_rows() -> Result<()> {
    let first = window::nth_value::first_value_udwf();
    let last = window::nth_value::last_value_udwf();
    let ranges = [0..2, 1..2, 1..3];
    let mut skipping = evaluator_with(&first, DataType::Int64, &[], false, true)?;
    assert_eq!(
        ints(&skipping.evaluate_ranges(&values(), &ranges)?),
        vec![Some(10), None, Some(30)]
    );
    // After the last frame selected a row, FIRST_VALUE keeps that row.
    let mut frame = state(1..3, Rc::new(Int64Array::from(vec![Some(10), Some(30)])));
    skipping.memoize(&mut frame)?;
    assert_eq!(skipping.evaluate(&values(), &(3..4))?, ScalarValue::Int64(Some(30)));
    // A last frame without a valid row keeps the frame from its first valid row on.
    let mut waiting = evaluator_with(&first, DataType::Int64, &[], false, true)?;
    assert_eq!(
        ints(&waiting.evaluate_ranges(&values(), std::slice::from_ref(&(1..2)))?),
        vec![None]
    );
    let mut frame = state(1..2, Rc::new(Int64Array::from(vec![None::<i64>])));
    waiting.memoize(&mut frame)?;
    assert_eq!(frame.window_frame_range, 2..2);

    // LAST_VALUE gives its last valid value to frames without one.
    let mut skipping = evaluator_with(&last, DataType::Int64, &[], false, true)?;
    let mut frame = state(0..1, Rc::new(Int64Array::from(vec![Some(10)])));
    skipping.memoize(&mut frame)?;
    assert_eq!(frame.window_frame_range, 1..1);
    assert_eq!(skipping.evaluate(&values(), &(1..2))?, ScalarValue::Int64(Some(10)));
    assert_eq!(
        ints(&skipping.evaluate_ranges(&values(), &[1..2, 2..4])?),
        vec![Some(10), Some(40)]
    );
    Ok(())
}

#[test]
fn every_window_function_is_documented_and_registered_once() {
    let functions = window::all_default_window_functions();
    let mut names: Vec<_> = functions.iter().map(|function| function.name().to_string()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), functions.len());
    for function in &functions {
        assert!(function.documentation().is_some(), "{}", function.name());
    }
}
