//! The accumulators of the aggregate functions (025 FR-012, FR-032): each one's partial state, taken as arrays as
//! the exchange carries it, merges into another accumulator and gives what one accumulator over all the rows gives.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, BooleanArray, Float64Array, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlfn::aggregate;
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::{Column, Literal};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{Accumulator, AggregateUDF, EmitTo};
use teseladb_sqlplan::function_args::aggregate::accumulator::AccumulatorArgs;

/// The arguments of `function` over the columns of `input`, the extra ones literals.
struct Call {
    schema: Schema,
    fields: Vec<teseladb_columns::datatypes::FieldRef>,
    exprs: Vec<Rc<dyn PhysicalExpr>>,
    distinct: bool,
}

impl Call {
    fn new(types: &[DataType], literals: &[ScalarValue], distinct: bool) -> Self {
        let mut fields: Vec<_> = types
            .iter()
            .enumerate()
            .map(|(index, kind)| Rc::new(Field::new(format!("c{index}"), kind.clone(), true)))
            .collect();
        let mut exprs: Vec<Rc<dyn PhysicalExpr>> = fields
            .iter()
            .enumerate()
            .map(|(index, field)| Rc::new(Column::new(field.name(), index)) as Rc<dyn PhysicalExpr>)
            .collect();
        for (index, literal) in literals.iter().enumerate() {
            fields.push(Rc::new(Field::new(format!("l{index}"), literal.data_type(), true)));
            exprs.push(Rc::new(Literal::new(literal.clone())));
        }
        let schema = Schema::new(
            fields.iter().take(types.len()).map(|f| f.as_ref().clone()).collect::<Vec<_>>(),
        );
        Self { schema, fields, exprs, distinct }
    }

    fn args<'a>(&'a self, function: &'a AggregateUDF) -> Result<AccumulatorArgs<'a>> {
        Ok(AccumulatorArgs {
            return_field: function.return_field(&self.fields)?,
            schema: &self.schema,
            ignore_nulls: false,
            order_bys: &[],
            is_reversed: false,
            name: function.name(),
            is_distinct: self.distinct,
            exprs: &self.exprs,
            expr_fields: &self.fields,
        })
    }

    fn accumulator(&self, function: &AggregateUDF) -> Result<Box<dyn Accumulator>> {
        function.accumulator(self.args(function)?)
    }
}

/// The partial state of an accumulator as the arrays the exchange carries.
fn state(accumulator: &mut dyn Accumulator) -> Result<Vec<ArrayRef>> {
    accumulator.state()?.iter().map(ScalarValue::to_array).collect()
}

/// What `function` gives over `parts` in one accumulator, and what it gives merging the states of one accumulator
/// for each part.
fn whole_and_merged(
    function: &AggregateUDF,
    call: &Call,
    parts: &[Vec<ArrayRef>],
) -> Result<(ScalarValue, ScalarValue)> {
    let mut whole = call.accumulator(function)?;
    let mut merged = call.accumulator(function)?;
    for part in parts {
        whole.update_batch(part)?;
        let mut partial = call.accumulator(function)?;
        partial.update_batch(part)?;
        merged.merge_batch(&state(partial.as_mut())?)?;
    }
    Ok((whole.evaluate()?, merged.evaluate()?))
}

fn ints(values: &[Option<i64>]) -> Vec<ArrayRef> {
    vec![Rc::new(Int64Array::from(values.to_vec()))]
}

fn floats(values: &[Option<f64>]) -> Vec<ArrayRef> {
    vec![Rc::new(Float64Array::from(values.to_vec()))]
}

fn number_parts() -> Vec<Vec<ArrayRef>> {
    vec![
        floats(&[Some(1.0), Some(4.0), None, Some(9.5)]),
        floats(&[Some(-2.0), Some(4.0)]),
        floats(&[None, Some(16.25), Some(0.0), Some(7.0), Some(3.5)]),
    ]
}

fn assert_close(left: &ScalarValue, right: &ScalarValue, what: &str) {
    match (left, right) {
        (ScalarValue::Float64(Some(a)), ScalarValue::Float64(Some(b))) => {
            assert!((a - b).abs() <= 1e-9 * a.abs().max(1.0), "{what}: {a} and {b}");
        }
        _ => assert_eq!(left, right, "{what}"),
    }
}

#[test]
fn a_merged_partial_state_gives_what_one_accumulator_gives() -> Result<()> {
    let functions = [
        aggregate::count::count_udaf(),
        aggregate::sum::sum_udaf(),
        aggregate::average::avg_udaf(),
        aggregate::min_max::min_udaf(),
        aggregate::min_max::max_udaf(),
        aggregate::variance::var_samp_udaf(),
        aggregate::variance::var_pop_udaf(),
        aggregate::stddev::stddev_udaf(),
        aggregate::stddev::stddev_pop_udaf(),
        aggregate::median::median_udaf(),
    ];
    let call = Call::new(&[DataType::Float64], &[], false);
    for function in functions {
        let (whole, merged) = whole_and_merged(&function, &call, &number_parts())?;
        assert_close(&whole, &merged, function.name());
    }
    Ok(())
}

#[test]
fn the_values_of_the_accumulators_are_those_of_the_rows() -> Result<()> {
    let call = Call::new(&[DataType::Float64], &[], false);
    let value = |function: Rc<AggregateUDF>| -> Result<ScalarValue> {
        Ok(whole_and_merged(&function, &call, &number_parts())?.1)
    };
    // 1, 4, 9.5, -2, 4, 16.25, 0, 7, 3.5: nine values, sum 43.25.
    assert_eq!(value(aggregate::count::count_udaf())?, ScalarValue::Int64(Some(9)));
    assert_eq!(value(aggregate::sum::sum_udaf())?, ScalarValue::Float64(Some(43.25)));
    assert_close(
        &value(aggregate::average::avg_udaf())?,
        &ScalarValue::Float64(Some(43.25 / 9.0)),
        "avg",
    );
    assert_eq!(value(aggregate::min_max::min_udaf())?, ScalarValue::Float64(Some(-2.0)));
    assert_eq!(value(aggregate::min_max::max_udaf())?, ScalarValue::Float64(Some(16.25)));
    assert_eq!(value(aggregate::median::median_udaf())?, ScalarValue::Float64(Some(4.0)));
    Ok(())
}

#[test]
fn correlation_and_covariance_merge_their_moments() -> Result<()> {
    let call = Call::new(&[DataType::Float64, DataType::Float64], &[], false);
    let pair = |x: &[f64], y: &[f64]| -> Vec<ArrayRef> {
        vec![Rc::new(Float64Array::from(x.to_vec())), Rc::new(Float64Array::from(y.to_vec()))]
    };
    let parts = vec![pair(&[1.0, 2.0, 3.0], &[2.0, 4.1, 6.2]), pair(&[4.0, 5.0], &[7.9, 10.0])];
    for function in [
        aggregate::correlation::corr_udaf(),
        aggregate::covariance::covar_samp_udaf(),
        aggregate::covariance::covar_pop_udaf(),
    ] {
        let (whole, merged) = whole_and_merged(&function, &call, &parts)?;
        assert_close(&whole, &merged, function.name());
    }
    let (corr, _) = whole_and_merged(&aggregate::correlation::corr_udaf(), &call, &parts)?;
    let ScalarValue::Float64(Some(corr)) = corr else { panic!("corr is a double") };
    assert!(corr > 0.99 && corr <= 1.0, "{corr}");
    Ok(())
}

#[test]
fn distinct_counts_and_sums_merge_their_sets() -> Result<()> {
    let call = Call::new(&[DataType::Int64], &[], true);
    let parts = vec![
        ints(&[Some(1), Some(2), Some(2)]),
        ints(&[Some(2), Some(3), None]),
        ints(&[Some(1), Some(4)]),
    ];
    let (whole, merged) = whole_and_merged(&aggregate::count::count_udaf(), &call, &parts)?;
    assert_eq!(whole, ScalarValue::Int64(Some(4)));
    assert_eq!(merged, whole);
    let (whole, merged) = whole_and_merged(&aggregate::sum::sum_udaf(), &call, &parts)?;
    assert_eq!(whole, ScalarValue::Int64(Some(10)));
    assert_eq!(merged, whole);
    Ok(())
}

#[test]
fn distinct_counts_of_texts_floats_and_booleans_merge_their_sets() -> Result<()> {
    let count = aggregate::count::count_udaf();
    let texts = |values: &[Option<&str>]| -> Vec<ArrayRef> {
        vec![Rc::new(StringArray::from(values.to_vec()))]
    };
    let parts = vec![
        texts(&[Some("a"), Some("b"), None]),
        texts(&[Some("b"), Some("c")]),
        texts(&[Some("a"), Some("")]),
    ];
    let (whole, merged) =
        whole_and_merged(&count, &Call::new(&[DataType::Utf8], &[], true), &parts)?;
    assert_eq!(
        (whole.clone(), merged),
        (ScalarValue::Int64(Some(4)), whole),
        "a, b, c and the empty text"
    );

    let parts = vec![
        floats(&[Some(1.5), Some(2.0), None]),
        floats(&[Some(2.0), Some(f64::NAN)]),
        floats(&[Some(1.5), Some(f64::NAN)]),
    ];
    let (whole, merged) =
        whole_and_merged(&count, &Call::new(&[DataType::Float64], &[], true), &parts)?;
    assert_eq!((whole.clone(), merged), (ScalarValue::Int64(Some(3)), whole), "NaN counts once");

    // Booleans take the accumulator of any kind of value, a set of the values themselves.
    let booleans = |values: &[Option<bool>]| -> Vec<ArrayRef> {
        vec![Rc::new(BooleanArray::from(values.to_vec()))]
    };
    let parts =
        vec![booleans(&[Some(true), None]), booleans(&[Some(true)]), booleans(&[Some(false)])];
    let (whole, merged) =
        whole_and_merged(&count, &Call::new(&[DataType::Boolean], &[], true), &parts)?;
    assert_eq!((whole.clone(), merged), (ScalarValue::Int64(Some(2)), whole));
    Ok(())
}

#[test]
fn an_approximate_count_of_distinct_values_merges_its_sketches() -> Result<()> {
    let call = Call::new(&[DataType::Int64], &[], false);
    let parts: Vec<Vec<ArrayRef>> = (0..4)
        .map(|part| ints(&(part * 5_000..part * 5_000 + 7_500).map(Some).collect::<Vec<_>>()))
        .collect();
    let (whole, merged) =
        whole_and_merged(&aggregate::approx_distinct::approx_distinct_udaf(), &call, &parts)?;
    assert_eq!(whole, merged);
    let ScalarValue::UInt64(Some(estimate)) = merged else { panic!("an unsigned count") };
    // 22,500 distinct values; the sketch of 16,384 registers is within a few percent.
    assert!((21_400..=23_600).contains(&estimate), "{estimate}");
    Ok(())
}

#[test]
fn percentiles_merge_their_digests() -> Result<()> {
    let call = Call::new(&[DataType::Float64], &[ScalarValue::Float64(Some(0.5))], false);
    let parts: Vec<Vec<ArrayRef>> = (0..3)
        .map(|part| floats(&(0..100).map(|i| Some(f64::from(part * 100 + i))).collect::<Vec<_>>()))
        .collect();
    let (whole, merged) = whole_and_merged(
        &aggregate::approx_percentile_cont::approx_percentile_cont_udaf(),
        &call,
        &parts,
    )?;
    // A digest is approximate: merged or not, the median of 0..300 is within a few values of 149.5.
    for estimate in [whole, merged] {
        let ScalarValue::Float64(Some(median)) = estimate else { panic!("a double") };
        assert!((145.0..=155.0).contains(&median), "{median}");
    }
    Ok(())
}

#[test]
fn lists_and_texts_gather_the_values_of_every_part() -> Result<()> {
    let call = Call::new(&[DataType::Utf8], &[ScalarValue::Utf8(Some(",".to_string()))], false);
    let text =
        |values: &[&str]| -> Vec<ArrayRef> { vec![Rc::new(StringArray::from(values.to_vec()))] };
    let parts = vec![text(&["a", "b"]), text(&["c"])];
    let (whole, merged) =
        whole_and_merged(&aggregate::string_agg::string_agg_udaf(), &call, &parts)?;
    assert_eq!(whole, ScalarValue::LargeUtf8(Some("a,b,c".to_string())));
    assert_eq!(merged, whole);

    let call = Call::new(&[DataType::Utf8], &[], false);
    let (whole, merged) = whole_and_merged(&aggregate::array_agg::array_agg_udaf(), &call, &parts)?;
    assert_eq!(merged, whole);
    assert_eq!(format!("{whole}"), "[a, b, c]");
    Ok(())
}

#[test]
fn logical_accumulators_merge() -> Result<()> {
    let call = Call::new(&[DataType::Boolean], &[], false);
    let bools =
        |values: &[bool]| -> Vec<ArrayRef> { vec![Rc::new(BooleanArray::from(values.to_vec()))] };
    let parts = vec![bools(&[true, true]), bools(&[false, true])];
    let (whole, merged) =
        whole_and_merged(&aggregate::bool_and_or::bool_and_udaf(), &call, &parts)?;
    assert_eq!((whole.clone(), merged), (ScalarValue::Boolean(Some(false)), whole));
    let (whole, merged) = whole_and_merged(&aggregate::bool_and_or::bool_or_udaf(), &call, &parts)?;
    assert_eq!((whole.clone(), merged), (ScalarValue::Boolean(Some(true)), whole));
    Ok(())
}

#[test]
fn a_groups_accumulator_keeps_one_state_per_group_and_merges_them() -> Result<()> {
    // The planner gives an average its input as doubles.
    let call = Call::new(&[DataType::Float64], &[], false);
    for function in
        [aggregate::sum::sum_udaf(), aggregate::average::avg_udaf(), aggregate::count::count_udaf()]
    {
        assert!(
            function.groups_accumulator_supported(call.args(&function)?),
            "{}",
            function.name()
        );
        let values: ArrayRef = Rc::new(Float64Array::from(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.5]));
        let groups = [0, 1, 0, 1, 2, 2];
        // Two partial accumulators, each over half of the rows, merged into a final one.
        let mut final_accumulator = function.create_groups_accumulator(call.args(&function)?)?;
        let mut whole = function.create_groups_accumulator(call.args(&function)?)?;
        whole.update_batch(&[Rc::clone(&values)], &groups, None, 3)?;
        for half in [0..3, 3..6] {
            let mut partial = function.create_groups_accumulator(call.args(&function)?)?;
            partial.update_batch(
                &[values.slice(half.start, half.len())],
                &groups[half.clone()],
                None,
                3,
            )?;
            let state = partial.state(EmitTo::All)?;
            final_accumulator.merge_batch(&state, &[0, 1, 2], 3)?;
        }
        let expected = whole.evaluate(EmitTo::All)?;
        let got = final_accumulator.evaluate(EmitTo::All)?;
        assert_eq!(got.as_ref(), expected.as_ref(), "{}", function.name());
    }
    Ok(())
}
