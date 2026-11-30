//! The aggregate and window functions the tests of the rules name, written here with the names, the signatures,
//! the return types and the properties the rules read (`DISTINCT` handling, order sensitivity, nullability). They
//! are not run: the functions themselves come with the functions of the node (`teseladb-sqlfn`), which this crate
//! is below.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, FieldRef};

use crate::common::error::{_exec_err as exec_err, _not_impl_err as not_impl_err};
use crate::common::{Result, ScalarValue};
use crate::expr::expr::AggregateFunction;
use crate::expr::function::{AccumulatorArgs, StateFieldsArgs};
use crate::expr::utils::AggregateOrderSensitivity;
use crate::expr::{
    Accumulator, AggregateUDF, AggregateUDFImpl, DistinctHandling, Expr, Operator,
    PartitionEvaluator, ReversedUDAF, Signature, Volatility, WindowUDF, WindowUDFImpl,
};
use crate::function_args::window::field::WindowUDFFieldArgs;
use crate::function_args::window::partition::PartitionEvaluatorArgs;

/// How the type of the result follows from that of the arguments.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Returns {
    Fixed(DataType),
    SameAsArgument,
    /// The sum of numbers: a signed integer as `Int64`, an unsigned one as `UInt64`, a float as `Float64`.
    Sum,
}

/// How the arguments are made to fit the function.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Coerce {
    AsTheyAre,
    /// One argument only, as `min` and `max` take.
    OneArgument,
    /// One number, widened as [`Returns::Sum`] says.
    SumOfNumbers,
}

/// What `DISTINCT` does to the function, as [`DistinctHandling`] says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Distinct {
    Insensitive,
    Sensitive,
    Unsupported,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Stub {
    name: &'static str,
    signature: Signature,
    returns: Returns,
    coerce: Coerce,
    nullable: bool,
    distinct: Distinct,
    default_zero: bool,
}

fn widened(data_type: &DataType) -> Result<DataType> {
    Ok(match data_type {
        DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 => DataType::Int64,
        DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64 => {
            DataType::UInt64
        }
        DataType::Float32 | DataType::Float64 => DataType::Float64,
        DataType::Decimal128(precision, scale) => {
            DataType::Decimal128((*precision + 10).min(38), *scale)
        }
        DataType::Null => DataType::Int64,
        other => return exec_err!("sum of {other} is not supported"),
    })
}

impl AggregateUDFImpl for Stub {
    fn name(&self) -> &str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        match self.coerce {
            Coerce::AsTheyAre => Ok(arg_types.to_vec()),
            Coerce::OneArgument if arg_types.len() != 1 => exec_err!(
                "min/max was called with {} arguments. It requires only 1",
                arg_types.len()
            ),
            Coerce::OneArgument => Ok(arg_types.to_vec()),
            Coerce::SumOfNumbers => match arg_types {
                [one] => Ok(vec![widened(one)?]),
                _ => exec_err!("sum function requires 1 argument, got {}", arg_types.len()),
            },
        }
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        match &self.returns {
            Returns::Fixed(data_type) => Ok(data_type.clone()),
            Returns::SameAsArgument => Ok(arg_types.first().cloned().unwrap_or(DataType::Null)),
            Returns::Sum => widened(arg_types.first().unwrap_or(&DataType::Null)),
        }
    }

    fn return_field(&self, arg_fields: &[FieldRef]) -> Result<FieldRef> {
        let types: Vec<DataType> = arg_fields.iter().map(|f| f.data_type().clone()).collect();
        Ok(Rc::new(Field::new(self.name, self.return_type(&types)?, self.nullable)))
    }

    fn is_nullable(&self) -> bool {
        self.nullable
    }

    fn default_value(&self, data_type: &DataType) -> Result<ScalarValue> {
        if self.default_zero {
            return Ok(ScalarValue::Int64(Some(0)));
        }
        ScalarValue::try_from(data_type)
    }

    fn distinct_handling(&self) -> DistinctHandling {
        match self.distinct {
            Distinct::Insensitive => DistinctHandling::Insensitive,
            Distinct::Sensitive => DistinctHandling::Sensitive,
            Distinct::Unsupported => DistinctHandling::Unsupported,
        }
    }

    fn order_sensitivity(&self) -> AggregateOrderSensitivity {
        AggregateOrderSensitivity::Insensitive
    }

    fn reverse_expr(&self) -> ReversedUDAF {
        ReversedUDAF::Identical
    }

    fn state_fields(&self, _args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        not_impl_err!("{} is a stub of the tests", self.name)
    }

    fn accumulator(&self, _acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        not_impl_err!("{} is a stub of the tests", self.name)
    }

    /// `count` has an accumulator of groups for one argument, and for `DISTINCT` only over integers, as the count
    /// of the node does.
    fn groups_accumulator_supported_for_types(
        &self,
        arg_types: &[DataType],
        is_distinct: bool,
    ) -> Option<bool> {
        if self.name != "count" {
            return None;
        }
        if arg_types.len() != 1 {
            return Some(false);
        }
        Some(!is_distinct || arg_types[0].is_integer())
    }

    /// `sum(arg + constant)` is `sum(arg) + constant * count(arg)`, as the sum of the node does it.
    fn simplify_expr_op_literal(
        &self,
        agg_function: &AggregateFunction,
        arg: &Expr,
        op: Operator,
        lit: &Expr,
        _arg_is_left: bool,
    ) -> Result<Option<Expr>> {
        if self.returns != Returns::Sum || op != Operator::Plus {
            return Ok(None);
        }
        let Expr::Literal(value, _) = lit else {
            return Ok(None);
        };
        let lit_type = value.data_type();
        if !(lit_type.is_integer() || lit_type.is_floating()) {
            return Ok(None);
        }
        let mut sum_agg = agg_function.clone();
        sum_agg.params.args = vec![arg.clone()];
        let count_agg = crate::expr::cast(count(arg.clone()), lit_type);
        Ok(Some(Expr::AggregateFunction(sum_agg) + (lit.clone() * count_agg)))
    }
}

fn stub(name: &'static str, signature: Signature, returns: Returns, coerce: Coerce) -> Stub {
    Stub {
        name,
        signature,
        returns,
        coerce,
        nullable: true,
        distinct: Distinct::Sensitive,
        default_zero: false,
    }
}

thread_local! {
    /// One instance of each function in a thread, as the functions of the node are: the rules compare them as
    /// the same function only when they are the same instance.
    static INSTANCES: std::cell::RefCell<Vec<Rc<AggregateUDF>>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn udaf(stub: Stub) -> Rc<AggregateUDF> {
    INSTANCES.with(|instances| {
        let mut instances = instances.borrow_mut();
        if let Some(known) = instances.iter().find(|known| known.name() == stub.name) {
            return Rc::clone(known);
        }
        let new = Rc::new(AggregateUDF::new_from_impl(stub));
        instances.push(Rc::clone(&new));
        new
    })
}

/// `count` of rows or of values.
pub fn count_udaf() -> Rc<AggregateUDF> {
    udaf(Stub {
        nullable: false,
        default_zero: true,
        ..stub(
            "count",
            Signature::one_of(
                vec![crate::expr::TypeSignature::VariadicAny, crate::expr::TypeSignature::Nullary],
                Volatility::Immutable,
            ),
            Returns::Fixed(DataType::Int64),
            Coerce::AsTheyAre,
        )
    })
}

/// `sum` of numbers.
pub fn sum_udaf() -> Rc<AggregateUDF> {
    udaf(stub(
        "sum",
        Signature::user_defined(Volatility::Immutable),
        Returns::Sum,
        Coerce::SumOfNumbers,
    ))
}

fn min_max(name: &'static str) -> Rc<AggregateUDF> {
    udaf(Stub {
        distinct: Distinct::Insensitive,
        ..stub(
            name,
            Signature::user_defined(Volatility::Immutable),
            Returns::SameAsArgument,
            Coerce::OneArgument,
        )
    })
}

/// `min` of values.
pub fn min_udaf() -> Rc<AggregateUDF> {
    min_max("min")
}

/// `max` of values.
pub fn max_udaf() -> Rc<AggregateUDF> {
    min_max("max")
}

/// `bit_xor` of integers.
pub fn bit_xor_udaf() -> Rc<AggregateUDF> {
    udaf(stub(
        "bit_xor",
        Signature::any(1, Volatility::Immutable),
        Returns::SameAsArgument,
        Coerce::AsTheyAre,
    ))
}

/// `corr` of two numbers.
pub fn corr_udaf() -> Rc<AggregateUDF> {
    udaf(Stub {
        distinct: Distinct::Unsupported,
        ..stub(
            "corr",
            Signature::exact(vec![DataType::Float64, DataType::Float64], Volatility::Immutable),
            Returns::Fixed(DataType::Float64),
            Coerce::AsTheyAre,
        )
    })
}

fn call(function: Rc<AggregateUDF>, args: Vec<Expr>, distinct: bool) -> Expr {
    Expr::AggregateFunction(AggregateFunction::new_udf(
        function,
        args,
        distinct,
        None,
        vec![],
        None,
    ))
}

/// `count(expr)`.
pub fn count(expr: Expr) -> Expr {
    call(count_udaf(), vec![expr], false)
}

/// `count(DISTINCT expr)`.
pub fn count_distinct(expr: Expr) -> Expr {
    call(count_udaf(), vec![expr], true)
}

/// `sum(expr)`.
pub fn sum(expr: Expr) -> Expr {
    call(sum_udaf(), vec![expr], false)
}

/// `min(expr)`.
pub fn min(expr: Expr) -> Expr {
    call(min_udaf(), vec![expr], false)
}

/// `max(expr)`.
pub fn max(expr: Expr) -> Expr {
    call(max_udaf(), vec![expr], false)
}

/// `stddev(expr)`.
pub fn stddev(expr: Expr) -> Expr {
    let function = udaf(Stub {
        distinct: Distinct::Unsupported,
        ..stub(
            "stddev",
            Signature::any(1, Volatility::Immutable),
            Returns::Fixed(DataType::Float64),
            Coerce::AsTheyAre,
        )
    });
    call(function, vec![expr], false)
}

/// `corr(left, right)`.
pub fn corr(left: Expr, right: Expr) -> Expr {
    call(corr_udaf(), vec![left, right], false)
}

/// `regr_count(left, right)`.
pub fn regr_count(left: Expr, right: Expr) -> Expr {
    let function = udaf(Stub {
        nullable: false,
        distinct: Distinct::Unsupported,
        ..stub(
            "regr_count",
            Signature::any(2, Volatility::Immutable),
            Returns::Fixed(DataType::UInt64),
            Coerce::AsTheyAre,
        )
    });
    call(function, vec![left, right], false)
}

/// `bit_xor(expr)`.
pub fn bit_xor(expr: Expr) -> Expr {
    call(bit_xor_udaf(), vec![expr], false)
}

/// The accumulator of an average, as a user's aggregate is built with one: the tests build it and do not run it.
#[derive(Debug, Default)]
pub struct AvgAccumulator;

impl Accumulator for AvgAccumulator {
    fn update_batch(&mut self, _values: &[teseladb_columns::array::ArrayRef]) -> Result<()> {
        not_impl_err!("the average of the tests is not run")
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        not_impl_err!("the average of the tests is not run")
    }

    fn size(&self) -> usize {
        size_of::<Self>()
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        not_impl_err!("the average of the tests is not run")
    }

    fn merge_batch(&mut self, _states: &[teseladb_columns::array::ArrayRef]) -> Result<()> {
        not_impl_err!("the average of the tests is not run")
    }
}

/// The planner of the aggregates: `count(*)` and `count()` are `count(1)` under the name they were written with.
#[derive(Debug)]
pub struct AggregateFunctionPlanner;

impl crate::expr::planner::ExprPlanner for AggregateFunctionPlanner {
    fn plan_aggregate(
        &self,
        raw: crate::expr::planner::RawAggregateExpr,
    ) -> Result<crate::expr::planner::PlannerResult<crate::expr::planner::RawAggregateExpr>> {
        use crate::expr::planner::{PlannerResult, RawAggregateExpr};
        #[expect(deprecated, reason = "the wildcard of count(*) is what the analyser gives")]
        let is_count_star = raw.func.name() == "count"
            && (raw.args.is_empty()
                || (raw.args.len() == 1 && matches!(raw.args[0], Expr::Wildcard { .. })));
        if !is_count_star {
            return Ok(PlannerResult::Original(raw));
        }
        let RawAggregateExpr { func, args, distinct, filter, order_by, null_treatment } = raw;
        let written = Expr::AggregateFunction(AggregateFunction::new_udf(
            Rc::clone(&func),
            args,
            distinct,
            filter.clone(),
            order_by.clone(),
            null_treatment,
        ));
        let saved_name =
            crate::expr::expr_rewriter::NamePreserver::new_for_projection().save(&written);
        let planned = Expr::AggregateFunction(AggregateFunction::new_udf(
            func,
            vec![Expr::Literal(crate::expr::utils::COUNT_STAR_EXPANSION, None)],
            distinct,
            filter,
            order_by,
            null_treatment,
        ));
        Ok(PlannerResult::Planned(saved_name.restore(planned)))
    }
}

/// `avg` of numbers, as a `Float64`.
pub fn avg_udaf() -> Rc<AggregateUDF> {
    udaf(stub(
        "avg",
        Signature::coercible(
            vec![crate::expr::Coercion::new_implicit(
                crate::expr::TypeSignatureClass::Native(crate::common::types::logical_float64()),
                vec![crate::expr::TypeSignatureClass::Numeric],
                crate::common::types::NativeType::Float64,
            )],
            Volatility::Immutable,
        ),
        Returns::Fixed(DataType::Float64),
        Coerce::AsTheyAre,
    ))
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Window {
    name: &'static str,
    signature: Signature,
}

impl WindowUDFImpl for Window {
    fn name(&self) -> &str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn partition_evaluator(
        &self,
        _args: PartitionEvaluatorArgs,
    ) -> Result<Box<dyn PartitionEvaluator>> {
        not_impl_err!("{} is a stub of the tests", self.name)
    }

    fn field(&self, field_args: WindowUDFFieldArgs) -> Result<FieldRef> {
        Ok(Field::new(field_args.name(), DataType::UInt64, false).into())
    }
}

fn window(name: &'static str) -> Rc<WindowUDF> {
    Rc::new(WindowUDF::new_from_impl(Window {
        name,
        signature: Signature::nullary(Volatility::Immutable),
    }))
}

/// `rank()`.
pub fn rank_udwf() -> Rc<WindowUDF> {
    window("rank")
}

/// `row_number()`.
pub fn row_number_udwf() -> Rc<WindowUDF> {
    window("row_number")
}
