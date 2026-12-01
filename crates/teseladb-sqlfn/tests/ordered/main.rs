//! The aggregates that read their rows in an order and the exact percentile (025 FR-012, FR-032): NTH_VALUE with an
//! ORDER BY merges the partial states of sorted parts into what one accumulator over the sorted rows gives, and
//! PERCENTILE_CONT takes every kind of number, retracts rows and refuses to retract rows it never saw.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array};
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema};
use teseladb_sqlfn::aggregate;
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::{Column, Literal};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{Accumulator, AggregateUDF, col};
use teseladb_sqlplan::function_args::aggregate::accumulator::{AccumulatorArgs, StateFieldsArgs};
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

/// A call over the column `c0` of `kind` and the literal `extra`, ordered by `c0` when `ordered`.
struct Call {
    function: Rc<AggregateUDF>,
    schema: Schema,
    fields: Vec<FieldRef>,
    exprs: Vec<Rc<dyn PhysicalExpr>>,
    order: Vec<PhysicalSortExpr>,
    reversed: bool,
}

impl Call {
    fn new(
        function: Rc<AggregateUDF>,
        kind: DataType,
        extra: Rc<dyn PhysicalExpr>,
        extra_kind: DataType,
    ) -> Self {
        let field = Rc::new(Field::new("c0", kind, true));
        Self {
            function,
            schema: Schema::new(vec![field.as_ref().clone()]),
            fields: vec![field, Rc::new(Field::new("n", extra_kind, true))],
            exprs: vec![Rc::new(Column::new("c0", 0)), extra],
            order: vec![],
            reversed: false,
        }
    }

    fn ordered(self) -> Self {
        let order = vec![PhysicalSortExpr {
            expr: Rc::new(Column::new("c0", 0)),
            options: SortOptions::default(),
        }];
        Self { order, ..self }
    }

    fn reversed(self) -> Self {
        Self { reversed: true, ..self }
    }

    fn args(&self) -> Result<AccumulatorArgs<'_>> {
        Ok(AccumulatorArgs {
            return_field: self.function.return_field(&self.fields)?,
            schema: &self.schema,
            ignore_nulls: false,
            order_bys: &self.order,
            is_reversed: self.reversed,
            name: self.function.name(),
            is_distinct: false,
            exprs: &self.exprs,
            expr_fields: &self.fields,
        })
    }

    fn accumulator(&self) -> Result<Box<dyn Accumulator>> {
        self.function.accumulator(self.args()?)
    }
}

fn literal(value: ScalarValue) -> Rc<dyn PhysicalExpr> {
    Rc::new(Literal::new(value))
}

fn nth(n: i64) -> Call {
    Call::new(
        aggregate::nth_value::nth_value_udaf(),
        DataType::Int64,
        literal(ScalarValue::Int64(Some(n))),
        DataType::Int64,
    )
}

/// The arguments the executor gives an ordered NTH_VALUE: the value, the position and the ordering column.
fn ordered_rows(values: &[i64]) -> Vec<ArrayRef> {
    let column: ArrayRef = Rc::new(Int64Array::from(values.to_vec()));
    vec![Rc::clone(&column), Rc::new(Int64Array::from(vec![0; values.len()])), column]
}

fn arrays(state: &[ScalarValue]) -> Result<Vec<ArrayRef>> {
    state.iter().map(ScalarValue::to_array).collect()
}

#[test]
fn an_ordered_nth_value_merges_sorted_parts_into_the_value_of_all_the_rows() -> Result<()> {
    for (n, expected) in [(2, 2), (-1, 5), (-2, 4), (9, 0)] {
        let call = nth(n).ordered();
        let mut whole = call.accumulator()?;
        whole.update_batch(&[])?;
        whole.update_batch(&ordered_rows(&[1, 2]))?;
        whole.update_batch(&ordered_rows(&[3, 4, 5]))?;
        let mut merged = call.accumulator()?;
        merged.merge_batch(&[])?;
        for part in [[1, 3, 5].as_slice(), [2, 4].as_slice()] {
            let mut partial = call.accumulator()?;
            partial.update_batch(&ordered_rows(part))?;
            assert!(partial.size() > 0);
            merged.merge_batch(&arrays(&partial.state()?)?)?;
        }
        let expected = if expected == 0 {
            ScalarValue::Int64(None)
        } else {
            ScalarValue::Int64(Some(expected))
        };
        assert_eq!(whole.evaluate()?, expected, "{n}");
        assert_eq!(merged.evaluate()?, expected, "{n}");
    }
    // An empty partial state merges to nothing.
    let call = nth(1).ordered();
    let mut empty = call.accumulator()?;
    let mut merged = call.accumulator()?;
    merged.merge_batch(&arrays(&empty.state()?)?)?;
    assert_eq!(merged.evaluate()?, ScalarValue::Int64(None));
    Ok(())
}

#[test]
fn nth_value_reads_its_position_from_the_end_when_reversed_and_refuses_others() -> Result<()> {
    let mut reversed = nth(1).reversed().accumulator()?;
    reversed.update_batch(&[Rc::new(Int64Array::from(vec![7, 8, 9]))])?;
    assert_eq!(reversed.evaluate()?, ScalarValue::Int64(Some(9)));
    assert!(nth(0).accumulator().is_err(), "positions start at one");
    assert!(nth(0).ordered().accumulator().is_err(), "positions start at one");
    let by_column = Call::new(
        aggregate::nth_value::nth_value_udaf(),
        DataType::Int64,
        Rc::new(Column::new("c0", 0)),
        DataType::Int64,
    );
    assert!(by_column.accumulator().is_err(), "the position is a literal");

    // The state of an ordered NTH_VALUE carries its orderings.
    let call = nth(1);
    let ordering: Vec<FieldRef> = vec![Rc::new(Field::new("c0", DataType::Int64, true))];
    let state = call.function.state_fields(StateFieldsArgs {
        name: "nth_value",
        input_fields: &call.fields,
        return_field: call.function.return_field(&call.fields)?,
        ordering_fields: &ordering,
        is_distinct: false,
    })?;
    assert_eq!(state.len(), 2);

    let with_order = aggregate::nth_value::nth_value(col("a"), 2, vec![col("a").sort(true, false)]);
    assert!(with_order.to_string().starts_with("nth_value("), "{with_order}");
    let without = aggregate::nth_value::nth_value(col("a"), 2, vec![]);
    assert!(without.to_string().starts_with("nth_value("), "{without}");
    Ok(())
}

fn percentile(kind: DataType, fraction: f64) -> Call {
    Call::new(
        aggregate::percentile_cont::percentile_cont_udaf(),
        kind,
        literal(ScalarValue::Float64(Some(fraction))),
        DataType::Float64,
    )
}

#[test]
fn percentile_cont_interpolates_floats_and_decimals() -> Result<()> {
    let values: ArrayRef = Rc::new(Float64Array::from(vec![Some(1.0), None, Some(4.0), Some(2.0)]));
    for (kind, expected) in [
        (DataType::Float32, ScalarValue::Float32(Some(1.5))),
        (DataType::Float64, ScalarValue::Float64(Some(1.5))),
        (DataType::Decimal128(10, 2), ScalarValue::Decimal128(Some(150), 10, 2)),
        (DataType::Decimal64(10, 2), ScalarValue::Decimal64(Some(150), 10, 2)),
    ] {
        let column =
            teseladb_columns::compute::cast(values.as_ref(), &kind).expect("a cast of numbers");
        let mut accumulator = percentile(kind.clone(), 0.25).accumulator()?;
        accumulator.update_batch(&[column])?;
        assert_eq!(accumulator.evaluate()?, expected, "{kind}");
    }
    Ok(())
}

#[test]
fn percentile_cont_retracts_the_rows_it_saw_and_refuses_the_rest() -> Result<()> {
    let call = percentile(DataType::Float64, 0.5);
    let mut sliding = call.function.create_sliding_accumulator(call.args()?)?;
    assert!(sliding.supports_retract_batch());
    sliding.update_batch(&[Rc::new(Float64Array::from(vec![1.0, 2.0, 3.0, 3.0]))])?;
    sliding.retract_batch(&[Rc::new(Float64Array::from(vec![Some(1.0), None, Some(3.0)]))])?;
    assert_eq!(sliding.evaluate()?, ScalarValue::Float64(Some(2.5)));
    let error = sliding
        .retract_batch(&[Rc::new(Float64Array::from(vec![9.0]))])
        .expect_err("a row it never saw");
    assert!(error.to_string().contains("not present in the window"), "{error}");
    Ok(())
}

#[test]
fn percentile_cont_of_untyped_nulls_is_null() -> Result<()> {
    let call = percentile(DataType::Null, 0.5);
    let mut accumulator = call.accumulator()?;
    assert_eq!(accumulator.evaluate()?, ScalarValue::Null);
    let state = call.function.state_fields(StateFieldsArgs {
        name: "percentile_cont",
        input_fields: &call.fields,
        return_field: call.function.return_field(&call.fields)?,
        ordering_fields: &[],
        is_distinct: false,
    })?;
    assert_eq!(state.len(), 1);
    assert_eq!(state[0].data_type(), &DataType::Null);
    assert!(!call.function.groups_accumulator_supported(call.args()?));
    Ok(())
}

/// The first or last value of `values` in each of two groups (rows alternate between them), ordered by the
/// integers 5, 3, 9, 1, or in the order of the rows when the input comes ordered.
fn first_last_by_group(
    function: &AggregateUDF,
    values: ArrayRef,
    pre_ordered: bool,
) -> Result<Vec<ScalarValue>> {
    let function = if pre_ordered {
        let ordered = Rc::clone(function.inner()).with_beneficial_ordering(true)?;
        AggregateUDF::new_from_shared_impl(ordered.expect("an ordered form"))
    } else {
        AggregateUDF::new_from_shared_impl(Rc::clone(function.inner()))
    };
    let kind = values.data_type().clone();
    let schema = Schema::new(vec![
        Field::new("c0", kind.clone(), true),
        Field::new("c1", DataType::Int64, true),
    ]);
    let fields: Vec<FieldRef> = vec![Rc::new(Field::new("c0", kind, true))];
    let exprs: Vec<Rc<dyn PhysicalExpr>> = vec![Rc::new(Column::new("c0", 0))];
    let order = vec![PhysicalSortExpr {
        expr: Rc::new(Column::new("c1", 1)),
        options: SortOptions::default(),
    }];
    fn args<'a>(
        function: &'a AggregateUDF,
        schema: &'a Schema,
        fields: &'a [FieldRef],
        exprs: &'a [Rc<dyn PhysicalExpr>],
        order: &'a [PhysicalSortExpr],
    ) -> Result<AccumulatorArgs<'a>> {
        Ok(AccumulatorArgs {
            return_field: function.return_field(fields)?,
            schema,
            ignore_nulls: false,
            order_bys: order,
            is_reversed: false,
            name: function.name(),
            is_distinct: false,
            exprs,
            expr_fields: fields,
        })
    }
    assert!(
        function.groups_accumulator_supported(args(&function, &schema, &fields, &exprs, &order)?)
    );
    let mut groups =
        function.create_groups_accumulator(args(&function, &schema, &fields, &exprs, &order)?)?;
    let ordering: ArrayRef = Rc::new(Int64Array::from(vec![5, 3, 9, 1]));
    groups.update_batch(&[values, ordering], &[0, 1, 0, 1], None, 2)?;
    assert!(groups.size() > 0);
    let result = groups.evaluate(teseladb_sqlplan::expr::EmitTo::All)?;
    (0..2).map(|row| ScalarValue::try_from_array(result.as_ref(), row)).collect()
}

#[test]
fn first_and_last_values_of_groups_follow_their_ordering_or_the_rows() -> Result<()> {
    let first = aggregate::first_last::first_value_udaf();
    let last = aggregate::first_last::last_value_udaf();
    let ints = || -> ArrayRef { Rc::new(Int64Array::from(vec![5, 3, 9, 1])) };
    let texts = || -> ArrayRef {
        Rc::new(teseladb_columns::array::StringArray::from(vec!["e", "c", "i", "a"]))
    };
    let int = |v: i64| ScalarValue::Int64(Some(v));
    let text = |v: &str| ScalarValue::Utf8(Some(v.to_string()));
    assert_eq!(first_last_by_group(&first, ints(), false)?, vec![int(5), int(1)]);
    assert_eq!(first_last_by_group(&last, ints(), false)?, vec![int(9), int(3)]);
    assert_eq!(first_last_by_group(&first, texts(), false)?, vec![text("e"), text("a")]);
    assert_eq!(first_last_by_group(&last, texts(), false)?, vec![text("i"), text("c")]);
    assert_eq!(first_last_by_group(&first, ints(), true)?, vec![int(5), int(3)]);
    assert_eq!(first_last_by_group(&last, texts(), true)?, vec![text("i"), text("a")]);
    let shown = aggregate::first_last::first_value(col("a"), vec![]).to_string();
    assert!(shown.starts_with("first_value("), "{shown}");
    let shown =
        aggregate::first_last::last_value(col("a"), vec![col("b").sort(true, false)]).to_string();
    assert!(shown.starts_with("last_value("), "{shown}");
    Ok(())
}
