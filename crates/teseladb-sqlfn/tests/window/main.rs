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
use teseladb_sqlplan::expr::{PartitionEvaluator, WindowUDF};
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
