//! A function given more names answers every question as the function it wraps (025 T043): a scalar, an aggregate
//! and a window function of the node, each asked through the wrapper and directly; and the defaults a window
//! function's evaluator has when it overrides nothing, only its value at a row, or uses a frame.

use std::ops::Range;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, Int64Array};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Int64Type, Schema, UInt64Type};
use teseladb_sqlexec::physical_expr::expressions::col as physical_col;
use teseladb_sqlfn::aggregate::sum::Sum;
use teseladb_sqlfn::scalar::math::abs::AbsFunc;
use teseladb_sqlfn::window::row_number::RowNumber;
use teseladb_sqlfn::{aggregate, scalar, window};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::stats::Precision;
use teseladb_sqlplan::common::{Result, ScalarValue, Statistics};
use teseladb_sqlplan::expr::expr::AggregateFunctionParams;
use teseladb_sqlplan::expr::expr::WindowFunctionParams;
use teseladb_sqlplan::expr::function::{
    AccumulatorArgs, ExpressionArgs, PartitionEvaluatorArgs, StateFieldsArgs, WindowUDFFieldArgs,
};
use teseladb_sqlplan::expr::interval_arithmetic::Interval;
use teseladb_sqlplan::expr::preimage::PreimageResult;
use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::sort_properties::ExprProperties;
use teseladb_sqlplan::expr::{
    AggregateUDF, ColumnarValue, ExpressionPlacement, PartitionEvaluator, ReturnFieldArgs,
    ScalarFunctionArgs, ScalarUDF, StatisticsArgs, WindowFrame, WindowUDF, col, lit,
};

fn scalar_named(name: &str) -> Rc<ScalarUDF> {
    scalar::all_default_functions()
        .into_iter()
        .find(|f| f.name() == name)
        .expect("a function of the node")
}

fn aggregate_named(name: &str) -> Rc<AggregateUDF> {
    aggregate::all_default_aggregate_functions()
        .into_iter()
        .find(|f| f.name() == name)
        .expect("an aggregate of the node")
}

fn window_named(name: &str) -> Rc<WindowUDF> {
    window::all_default_window_functions()
        .into_iter()
        .find(|f| f.name() == name)
        .expect("a window function of the node")
}

fn int_field(name: &str) -> FieldRef {
    Rc::new(Field::new(name, DataType::Int64, true))
}

#[test]
fn an_aliased_scalar_function_answers_as_its_function() -> Result<()> {
    let abs = scalar_named("abs");
    let aliased = abs.as_ref().clone().with_aliases(["absolute"]);
    assert_eq!(aliased.name(), "abs");
    assert!(aliased.aliases().iter().any(|a| a == "absolute"));
    assert!(abs.inner().downcast_ref::<AbsFunc>().is_some());
    assert!(aliased.inner().downcast_ref::<AbsFunc>().is_none(), "the wrapper is not the function");

    let args = [col("x")];
    assert_eq!(aliased.schema_name(&args)?, abs.schema_name(&args)?);
    assert_eq!(aliased.is_strict(), abs.is_strict());
    assert_eq!(aliased.short_circuits(), abs.short_circuits());
    assert_eq!(aliased.signature(), abs.signature());
    assert_eq!(aliased.return_type(&[DataType::Int64])?, DataType::Int64);
    assert_eq!(
        aliased.coerce_types(&[DataType::Int64]).is_ok(),
        abs.coerce_types(&[DataType::Int64]).is_ok()
    );
    assert_eq!(aliased.documentation().is_some(), abs.documentation().is_some());
    let placements = [ExpressionPlacement::Column];
    assert_eq!(aliased.placement(&placements), abs.placement(&placements));
    let constant = ScalarValue::Int64(Some(-1));
    assert_eq!(
        aliased.should_evaluate_const(&[&constant]),
        abs.should_evaluate_const(&[&constant])
    );
    assert_eq!(
        aliased.conditional_arguments(&args).is_none(),
        abs.conditional_arguments(&args).is_none()
    );
    assert_eq!(
        aliased.struct_field_mapping(&[None]).is_none(),
        abs.struct_field_mapping(&[None]).is_none()
    );
    assert_eq!(
        aliased.supports_range_key_locality_analysis(&[DataType::Int64], &[None]),
        abs.supports_range_key_locality_analysis(&[DataType::Int64], &[None])
    );
    assert!(aliased.inner().with_updated_config(&ConfigOptions::default()).is_none());

    let field = int_field("x");
    let returned = aliased.return_field_from_args(ReturnFieldArgs {
        arg_fields: &[Rc::clone(&field)],
        scalar_arguments: &[None],
    })?;
    assert_eq!(returned.data_type(), &DataType::Int64);

    let interval = Interval::make(Some(-3_i64), Some(2))?;
    assert_eq!(aliased.evaluate_bounds(&[&interval])?, abs.evaluate_bounds(&[&interval])?);
    assert_eq!(
        aliased.propagate_constraints(&interval, &[&interval])?,
        abs.propagate_constraints(&interval, &[&interval])?
    );
    // A column of the function's type whose order and values are unknown: abs compares its range with zero.
    let unknown = [ExprProperties::new_unknown().with_range(interval.clone())];
    assert_eq!(aliased.output_ordering(&unknown)?, abs.output_ordering(&unknown)?);
    assert_eq!(aliased.preserves_lex_ordering(&unknown)?, abs.preserves_lex_ordering(&unknown)?);
    assert_eq!(
        aliased.strictly_order_preserving(&unknown)?,
        abs.strictly_order_preserving(&unknown)?
    );

    let context = SimplifyContext::default();
    assert!(matches!(aliased.simplify(vec![col("x")], &context)?, ExprSimplifyResult::Original(_)));
    assert!(matches!(aliased.preimage(&args, &lit(1_i64), &context)?, PreimageResult::None));

    let values: ArrayRef = Rc::new(Int64Array::from(vec![-1, 2, -3]));
    let result = aliased.invoke_with_args(ScalarFunctionArgs {
        args: vec![ColumnarValue::Array(values)],
        arg_fields: vec![field],
        number_rows: 3,
        return_field: int_field("abs"),
        config_options: Rc::new(ConfigOptions::default()),
    })?;
    let ColumnarValue::Array(array) = result else { panic!("a column in, a column out") };
    assert_eq!(array.as_primitive::<Int64Type>().values(), &[1, 2, 3]);
    Ok(())
}

#[test]
fn an_aliased_aggregate_answers_as_its_function() -> Result<()> {
    let sum = aggregate_named("sum");
    let aliased = sum.as_ref().clone().with_aliases(["total"]);
    assert_eq!(aliased.to_string(), "sum");
    assert!(sum.inner().is::<Sum>() && sum.inner().downcast_ref::<Sum>().is_some());
    assert!(!aliased.inner().is::<Sum>() && aliased.inner().downcast_ref::<Sum>().is_none());

    let params = AggregateFunctionParams {
        args: vec![col("a")],
        distinct: false,
        filter: None,
        order_by: vec![],
        null_treatment: None,
    };
    assert_eq!(aliased.schema_name(&params)?, sum.schema_name(&params)?);
    assert_eq!(aliased.human_display(&params)?, sum.human_display(&params)?);
    assert_eq!(aliased.display_name(&params)?, sum.display_name(&params)?);
    let window_params = WindowFunctionParams {
        args: vec![col("a")],
        partition_by: vec![col("b")],
        order_by: vec![],
        window_frame: WindowFrame::new(None),
        filter: None,
        null_treatment: None,
        distinct: false,
    };
    assert_eq!(
        aliased.window_function_schema_name(&window_params)?,
        sum.window_function_schema_name(&window_params)?
    );
    assert_eq!(
        aliased.window_function_display_name(&window_params)?,
        sum.window_function_display_name(&window_params)?
    );

    let schema = Schema::new(vec![Field::new("a", DataType::Int64, true)]);
    let exprs = [physical_col("a", &schema)?];
    let fields = [int_field("a")];
    let returned = int_field("sum(a)");
    let args = || AccumulatorArgs {
        return_field: Rc::clone(&returned),
        schema: &schema,
        ignore_nulls: false,
        order_bys: &[],
        is_reversed: false,
        name: "sum(a)",
        is_distinct: false,
        exprs: &exprs,
        expr_fields: &fields,
    };
    assert_eq!(
        aliased.groups_accumulator_supported(args()),
        sum.groups_accumulator_supported(args())
    );
    assert!(aliased.create_groups_accumulator(args()).is_ok());
    assert!(aliased.create_sliding_accumulator(args()).is_ok());
    let mut accumulator = aliased.accumulator(args())?;
    accumulator.update_batch(&[Rc::new(Int64Array::from(vec![1, 2, 3])) as ArrayRef])?;
    assert_eq!(accumulator.evaluate()?, ScalarValue::Int64(Some(6)));

    let state_args = || StateFieldsArgs {
        name: "sum(a)",
        input_fields: &fields,
        return_field: Rc::clone(&returned),
        ordering_fields: &[],
        is_distinct: false,
    };
    assert_eq!(aliased.state_fields(state_args())?.len(), sum.state_fields(state_args())?.len());

    let statistics = Statistics {
        num_rows: Precision::Exact(0),
        total_byte_size: Precision::Absent,
        column_statistics: Statistics::unknown_column(&schema),
    };
    let statistics_args = || StatisticsArgs {
        statistics: &statistics,
        return_type: &DataType::Int64,
        is_distinct: false,
        exprs: &exprs,
    };
    assert_eq!(
        aliased.value_from_stats(&statistics_args()),
        sum.value_from_stats(&statistics_args())
    );

    assert_eq!(aliased.return_type(&[DataType::Int64])?, sum.return_type(&[DataType::Int64])?);
    assert_eq!(aliased.return_field(&fields)?, sum.return_field(&fields)?);
    assert_eq!(
        aliased.coerce_types(&[DataType::Int64]).is_ok(),
        sum.coerce_types(&[DataType::Int64]).is_ok()
    );
    assert_eq!(
        aliased.groups_accumulator_supported_for_types(&[DataType::Int64], false),
        sum.groups_accumulator_supported_for_types(&[DataType::Int64], false)
    );
    assert_eq!(aliased.order_sensitivity(), sum.order_sensitivity());
    assert_eq!(aliased.simplify().is_some(), sum.simplify().is_some());
    assert_eq!(aliased.is_descending(), sum.is_descending());
    assert_eq!(aliased.default_value(&DataType::Int64)?, sum.default_value(&DataType::Int64)?);
    assert_eq!(aliased.supports_null_handling_clause(), sum.supports_null_handling_clause());
    assert_eq!(aliased.supports_within_group_clause(), sum.supports_within_group_clause());
    assert_eq!(aliased.documentation().is_some(), sum.documentation().is_some());
    assert_eq!(
        aliased.inner().set_monotonicity(&DataType::Int64),
        sum.inner().set_monotonicity(&DataType::Int64)
    );
    let _ = aliased.reverse_udf();
    assert!(aliased.with_beneficial_ordering(true).is_ok());
    Ok(())
}

/// An aggregate that implements only what it must, and is sensitive to the order of its rows.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Plain(teseladb_sqlplan::expr::Signature);

impl teseladb_sqlplan::expr::AggregateUDFImpl for Plain {
    fn name(&self) -> &str {
        "plain"
    }

    fn signature(&self) -> &teseladb_sqlplan::expr::Signature {
        &self.0
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Int64)
    }

    fn accumulator(
        &self,
        _acc_args: AccumulatorArgs,
    ) -> Result<Box<dyn teseladb_sqlplan::expr::Accumulator>> {
        teseladb_sqlplan::common::error::_exec_err!("no accumulator")
    }

    fn order_sensitivity(&self) -> teseladb_sqlplan::expr::utils::AggregateOrderSensitivity {
        teseladb_sqlplan::expr::utils::AggregateOrderSensitivity::Beneficial
    }
}

#[test]
fn an_aggregate_that_overrides_nothing_answers_with_the_defaults() -> Result<()> {
    use teseladb_sqlplan::expr::{AggregateUDFImpl, Operator, SetMonotonicity, Volatility};
    let plain = Plain(teseladb_sqlplan::expr::Signature::any(1, Volatility::Immutable));
    let schema = Schema::new(vec![Field::new("a", DataType::Int64, true)]);
    let exprs = [physical_col("a", &schema)?];
    let statistics = Statistics::new_unknown(&schema);
    let statistics_args = StatisticsArgs {
        statistics: &statistics,
        return_type: &DataType::Int64,
        is_distinct: false,
        exprs: &exprs,
    };
    assert_eq!(plain.value_from_stats(&statistics_args), None);
    assert!(plain.documentation().is_none());
    assert_eq!(plain.set_monotonicity(&DataType::Int64), SetMonotonicity::NotMonotonic);
    let udf = AggregateUDF::new_from_impl(Plain(plain.0.clone()));
    let call = udf.call(vec![col("a")]);
    let teseladb_sqlplan::expr::Expr::AggregateFunction(function) = &call else {
        panic!("an aggregate call")
    };
    assert_eq!(
        plain.simplify_expr_op_literal(function, &col("a"), Operator::Gt, &lit(1), true)?,
        None
    );
    // An aggregate that benefits from an ordering must say how to take one.
    let refused = Rc::new(Plain(plain.0.clone())).with_beneficial_ordering(true);
    assert!(refused.is_err());

    // An alias of an aggregate with an ordering of its own keeps its aliases when reordered.
    let first = aggregate_named("first_value").as_ref().clone().with_aliases(["earliest"]);
    let reordered = first.clone().with_beneficial_ordering(true)?.expect("an ordered form");
    assert!(reordered.aliases().contains(&"earliest".to_string()));
    let sum = aggregate_named("sum").as_ref().clone().with_aliases(["total"]);
    let total = sum.call(vec![col("a")]);
    let teseladb_sqlplan::expr::Expr::AggregateFunction(total) = &total else {
        panic!("an aggregate call")
    };
    let simplified =
        sum.inner().simplify_expr_op_literal(total, &col("a"), Operator::Plus, &lit(1), true)?;
    let unaliased = aggregate_named("sum");
    let plain_sum = unaliased.inner().simplify_expr_op_literal(
        total,
        &col("a"),
        Operator::Plus,
        &lit(1),
        true,
    )?;
    assert_eq!(simplified.is_some(), plain_sum.is_some());
    #[expect(deprecated, reason = "an alias passes the older question of nullability on")]
    let nullable = (sum.inner().is_nullable(), unaliased.inner().is_nullable());
    assert_eq!(nullable.0, nullable.1);
    Ok(())
}

#[test]
fn an_aliased_window_function_answers_as_its_function() -> Result<()> {
    let row_number = window_named("row_number");
    let aliased = row_number.as_ref().clone().with_aliases(["rn"]);
    assert!(
        row_number.inner().is::<RowNumber>()
            && row_number.inner().downcast_ref::<RowNumber>().is_some()
    );
    assert!(
        !aliased.inner().is::<RowNumber>() && aliased.inner().downcast_ref::<RowNumber>().is_none()
    );
    assert_eq!(aliased.name(), "row_number");
    assert_eq!(aliased.signature(), row_number.signature());
    assert_eq!(
        aliased.field(WindowUDFFieldArgs::new(&[], "n"))?,
        row_number.field(WindowUDFFieldArgs::new(&[], "n"))?
    );
    assert_eq!(aliased.sort_options(), row_number.sort_options());
    assert_eq!(aliased.coerce_types(&[]).is_ok(), row_number.coerce_types(&[]).is_ok());
    assert_eq!(aliased.simplify().is_some(), row_number.simplify().is_some());
    assert_eq!(aliased.documentation().is_some(), row_number.documentation().is_some());
    assert_eq!(
        aliased.expressions(ExpressionArgs::new(&[], &[])).len(),
        row_number.expressions(ExpressionArgs::new(&[], &[])).len()
    );
    assert!(
        aliased
            .partition_evaluator_factory(PartitionEvaluatorArgs::new(&[], &[], false, false))
            .is_ok()
    );
    let _ = (aliased.reverse_expr(), aliased.inner().limit_effect(&[]));
    Ok(())
}

/// An evaluator that overrides nothing.
#[derive(Debug)]
struct Bare;

impl PartitionEvaluator for Bare {}

/// An evaluator that gives the first row of each range, row by row.
#[derive(Debug)]
struct Starts;

impl PartitionEvaluator for Starts {
    fn evaluate(&mut self, _values: &[ArrayRef], range: &Range<usize>) -> Result<ScalarValue> {
        Ok(ScalarValue::UInt64(Some(range.start as u64)))
    }

    fn supports_bounded_execution(&self) -> bool {
        true
    }
}

/// An evaluator whose ranges come from its frame.
#[derive(Debug)]
struct Framed;

impl PartitionEvaluator for Framed {
    fn uses_window_frame(&self) -> bool {
        true
    }
}

fn starts(array: &ArrayRef) -> Vec<u64> {
    array.as_primitive::<UInt64Type>().values().to_vec()
}

#[test]
fn an_evaluator_that_overrides_nothing_refuses_to_evaluate() {
    let mut bare = Bare;
    assert!(!bare.is_causal() && !bare.include_rank());
    assert!(!bare.supports_bounded_execution() && !bare.uses_window_frame());
    assert_eq!(bare.get_range(2, 5).expect("one row"), 2..3);
    assert!(bare.evaluate(&[], &(0..1)).is_err());
    assert!(bare.evaluate_all(&[], 3).is_err(), "it is not bounded");
    assert!(bare.evaluate_all_with_rank(3, std::slice::from_ref(&(0..3))).is_err());
    assert!(bare.evaluate_ranges(&[], std::slice::from_ref(&(0..1))).is_err());
}

#[test]
fn an_evaluator_of_one_row_at_a_time_evaluates_whole_partitions_and_ranges() -> Result<()> {
    let mut evaluator = Starts;
    assert_eq!(starts(&evaluator.evaluate_all(&[], 3)?), [0, 1, 2]);
    assert_eq!(starts(&evaluator.evaluate_ranges(&[], std::slice::from_ref(&(4..6)))?), [4]);
    assert_eq!(starts(&evaluator.evaluate_ranges(&[], &[0..1, 4..6, 7..9])?), [0, 4, 7]);
    Ok(())
}

#[test]
fn an_evaluator_with_a_frame_takes_its_ranges_from_the_frame() {
    let mut framed = Framed;
    assert!(framed.get_range(0, 3).is_err());
    assert!(framed.evaluate_all(&[], 3).is_err());
    assert_eq!(Starts.get_range(1, 3).expect("one row").len(), 1);
    let array: ArrayRef = Rc::new(Int64Array::from(vec![1]));
    assert_eq!(array.len(), 1);
}
