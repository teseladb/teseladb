//! The functions of the node the tests of the planner name, written here as stubs: a name, a signature and a
//! return type, which is what the planner asks of a function. They are not run. The functions themselves come
//! with the functions of the node (`teseladb-sqlfn`).

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, FieldRef, TimeUnit};
use teseladb_sqlplan::common::error::{_exec_err as exec_err, _not_impl_err as not_impl_err};
use teseladb_sqlplan::common::{Column, DFSchema, Result, ScalarValue, TableReference};
use teseladb_sqlplan::expr::expr::ScalarFunction;
use teseladb_sqlplan::expr::function::{AccumulatorArgs, StateFieldsArgs};
use teseladb_sqlplan::expr::planner::{ExprPlanner, PlannerResult, RawDictionaryExpr};
use teseladb_sqlplan::expr::{
    Accumulator, AggregateUDF, AggregateUDFImpl, ColumnarValue, Expr, PartitionEvaluator,
    ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility, WindowUDF, WindowUDFImpl,
    lit,
};
use teseladb_sqlplan::function_args::window::field::WindowUDFFieldArgs;
use teseladb_sqlplan::function_args::window::partition::PartitionEvaluatorArgs;

/// How a stub's return type follows from the types of its arguments.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Returns {
    /// Always the same type.
    Fixed(DataType),
    /// An integer as wide as the offsets of the text it is given.
    LengthOfText,
    /// A text, a view of a text when any argument is one.
    Text,
    /// The type of its first argument that is not null.
    FirstNotNull,
    /// A list of the type of its first argument that is not null.
    ListOfFirst,
    /// A timestamp with the zone the first argument names.
    TimestampInZone,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct StubScalar {
    name: &'static str,
    aliases: Vec<String>,
    signature: Signature,
    returns: Returns,
}

fn first_not_null(arg_types: &[DataType]) -> DataType {
    arg_types.iter().find(|t| !t.is_null()).cloned().unwrap_or(DataType::Null)
}

impl ScalarUDFImpl for StubScalar {
    fn name(&self) -> &str {
        self.name
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(match &self.returns {
            Returns::Fixed(data_type) => data_type.clone(),
            Returns::LengthOfText => match arg_types.first() {
                Some(DataType::LargeUtf8) => DataType::Int64,
                _ => DataType::Int32,
            },
            Returns::Text => {
                if arg_types.contains(&DataType::Utf8View) {
                    DataType::Utf8View
                } else if arg_types.contains(&DataType::LargeUtf8) {
                    DataType::LargeUtf8
                } else {
                    DataType::Utf8
                }
            }
            Returns::FirstNotNull => first_not_null(arg_types),
            Returns::ListOfFirst => DataType::new_list(
                match first_not_null(arg_types) {
                    DataType::Null => DataType::Int64,
                    other => other,
                },
                true,
            ),
            Returns::TimestampInZone => {
                DataType::Timestamp(TimeUnit::Nanosecond, Some("+00".into()))
            }
        })
    }

    fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        not_impl_err!("{} is a stub of the tests", self.name)
    }
}

fn scalar(
    name: &'static str,
    aliases: &[&str],
    signature: Signature,
    returns: Returns,
) -> Rc<ScalarUDF> {
    let aliases = aliases.iter().map(|alias| alias.to_string()).collect();
    Rc::new(ScalarUDF::new_from_impl(StubScalar { name, aliases, signature, returns }))
}

/// `character_length` of a text.
pub fn character_length() -> Rc<ScalarUDF> {
    scalar(
        "character_length",
        &["length", "char_length"],
        Signature::uniform(
            1,
            vec![DataType::Utf8View, DataType::Utf8, DataType::LargeUtf8],
            Volatility::Immutable,
        ),
        Returns::LengthOfText,
    )
}

/// `concat` of texts.
pub fn concat() -> Rc<ScalarUDF> {
    scalar(
        "concat",
        &[],
        Signature::variadic(
            vec![DataType::Utf8View, DataType::Utf8, DataType::LargeUtf8],
            Volatility::Immutable,
        ),
        Returns::Text,
    )
}

/// `coalesce`: the first of its arguments that is not null.
pub fn coalesce() -> Rc<ScalarUDF> {
    scalar("coalesce", &[], Signature::variadic_any(Volatility::Immutable), Returns::FirstNotNull)
}

/// `make_array`: a list of its arguments.
pub fn make_array_udf() -> Rc<ScalarUDF> {
    scalar(
        "make_array",
        &["make_list"],
        Signature::variadic_any(Volatility::Immutable),
        Returns::ListOfFirst,
    )
}

/// The expression `make_array(args)`.
pub fn make_array(args: Vec<Expr>) -> Expr {
    Expr::ScalarFunction(ScalarFunction::new_udf(make_array_udf(), args))
}

/// `timezone(zone, timestamp)`, what `AT TIME ZONE` is planned as.
pub fn timezone() -> Rc<ScalarUDF> {
    scalar("timezone", &[], Signature::any(2, Volatility::Immutable), Returns::TimestampInZone)
}

fn named_struct() -> Rc<ScalarUDF> {
    scalar(
        "named_struct",
        &[],
        Signature::variadic_any(Volatility::Immutable),
        Returns::Fixed(DataType::Null),
    )
}

fn r#struct() -> Rc<ScalarUDF> {
    scalar(
        "struct",
        &["row"],
        Signature::variadic_any(Volatility::Immutable),
        Returns::Fixed(DataType::Null),
    )
}

fn overlay() -> Rc<ScalarUDF> {
    scalar("overlay", &[], Signature::variadic_any(Volatility::Immutable), Returns::Text)
}

fn get_field() -> Rc<ScalarUDF> {
    scalar(
        "get_field",
        &[],
        Signature::variadic_any(Volatility::Immutable),
        Returns::Fixed(DataType::Null),
    )
}

fn date_part() -> Rc<ScalarUDF> {
    scalar(
        "date_part",
        &["datepart"],
        Signature::any(2, Volatility::Immutable),
        Returns::Fixed(DataType::Int32),
    )
}

/// The planner of the core functions: literals of structs and of dictionaries, `OVERLAY`, and the fields of a
/// subdocument named with points.
#[derive(Default, Debug)]
pub struct CoreFunctionPlanner {}

impl ExprPlanner for CoreFunctionPlanner {
    fn plan_dictionary_literal(
        &self,
        expr: RawDictionaryExpr,
        _schema: &DFSchema,
    ) -> Result<PlannerResult<RawDictionaryExpr>> {
        let mut args = Vec::with_capacity(expr.keys.len() * 2);
        for (k, v) in expr.keys.into_iter().zip(expr.values) {
            args.push(k);
            args.push(v);
        }
        Ok(PlannerResult::Planned(named_struct().call(args)))
    }

    fn plan_struct_literal(
        &self,
        args: Vec<Expr>,
        is_named_struct: bool,
    ) -> Result<PlannerResult<Vec<Expr>>> {
        let function = if is_named_struct { named_struct() } else { r#struct() };
        Ok(PlannerResult::Planned(Expr::ScalarFunction(ScalarFunction::new_udf(function, args))))
    }

    fn plan_overlay(&self, args: Vec<Expr>) -> Result<PlannerResult<Vec<Expr>>> {
        Ok(PlannerResult::Planned(Expr::ScalarFunction(ScalarFunction::new_udf(overlay(), args))))
    }

    fn plan_compound_identifier(
        &self,
        field: &Field,
        qualifier: Option<&TableReference>,
        nested_names: &[String],
    ) -> Result<PlannerResult<Vec<Expr>>> {
        let mut expr = Expr::Column(Column::from((qualifier, field)));
        for nested_name in nested_names {
            let args = vec![expr, lit(ScalarValue::from(nested_name.clone()))];
            expr = Expr::ScalarFunction(ScalarFunction::new_udf(get_field(), args));
        }
        Ok(PlannerResult::Planned(expr))
    }
}

/// The planner of the date and time functions: `EXTRACT` and `AT TIME ZONE`.
#[derive(Default, Debug)]
pub struct DatetimeFunctionPlanner;

impl ExprPlanner for DatetimeFunctionPlanner {
    fn plan_extract(&self, args: Vec<Expr>) -> Result<PlannerResult<Vec<Expr>>> {
        Ok(PlannerResult::Planned(Expr::ScalarFunction(ScalarFunction::new_udf(date_part(), args))))
    }

    fn plan_at_time_zone(&self, args: Vec<Expr>) -> Result<PlannerResult<Vec<Expr>>> {
        Ok(PlannerResult::Planned(Expr::ScalarFunction(ScalarFunction::new_udf(timezone(), args))))
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct StubAggregate {
    name: &'static str,
    signature: Signature,
    returns: Returns,
    /// The arguments a function of one argument takes, or `None` for any.
    one_argument: bool,
    nullable: bool,
}

impl AggregateUDFImpl for StubAggregate {
    fn name(&self) -> &str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(match &self.returns {
            Returns::Fixed(data_type) => data_type.clone(),
            _ => first_not_null(arg_types),
        })
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        if self.one_argument && arg_types.len() != 1 {
            return exec_err!(
                "min/max was called with {} arguments. It requires only 1",
                arg_types.len()
            );
        }
        Ok(arg_types.to_vec())
    }

    fn return_field(&self, arg_fields: &[FieldRef]) -> Result<FieldRef> {
        let arg_types: Vec<_> = arg_fields.iter().map(|f| f.data_type().clone()).collect();
        Ok(Rc::new(Field::new(self.name, self.return_type(&arg_types)?, self.nullable)))
    }

    fn is_nullable(&self) -> bool {
        self.nullable
    }

    fn state_fields(&self, _args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        not_impl_err!("{} is a stub of the tests", self.name)
    }

    fn accumulator(&self, _acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        not_impl_err!("{} is a stub of the tests", self.name)
    }
}

fn aggregate(name: &'static str, signature: Signature, returns: Returns) -> Rc<AggregateUDF> {
    Rc::new(AggregateUDF::new_from_impl(StubAggregate {
        name,
        signature,
        returns,
        one_argument: false,
        nullable: true,
    }))
}

/// `count` of rows or of values that are not null.
pub fn count_udaf() -> Rc<AggregateUDF> {
    Rc::new(AggregateUDF::new_from_impl(StubAggregate {
        name: "count",
        signature: Signature::variadic_any(Volatility::Immutable),
        returns: Returns::Fixed(DataType::Int64),
        one_argument: false,
        nullable: false,
    }))
}

fn min_max(name: &'static str) -> Rc<AggregateUDF> {
    Rc::new(AggregateUDF::new_from_impl(StubAggregate {
        name,
        signature: Signature::user_defined(Volatility::Immutable),
        returns: Returns::FirstNotNull,
        one_argument: true,
        nullable: true,
    }))
}

/// `max` of values.
pub fn max_udaf() -> Rc<AggregateUDF> {
    min_max("max")
}

/// `min` of values.
pub fn min_udaf() -> Rc<AggregateUDF> {
    min_max("min")
}

/// `approx_median` of numbers: a number of the same type.
pub fn approx_median_udaf() -> Rc<AggregateUDF> {
    aggregate("approx_median", Signature::numeric(1, Volatility::Immutable), Returns::FirstNotNull)
}

/// `grouping` of the columns of a grouping set.
pub fn grouping_udaf() -> Rc<AggregateUDF> {
    aggregate(
        "grouping",
        Signature::variadic_any(Volatility::Immutable),
        Returns::Fixed(DataType::Int32),
    )
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct StubWindow {
    name: &'static str,
    signature: Signature,
}

impl WindowUDFImpl for StubWindow {
    fn name(&self) -> &str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn partition_evaluator(
        &self,
        _partition_evaluator_args: PartitionEvaluatorArgs,
    ) -> Result<Box<dyn PartitionEvaluator>> {
        not_impl_err!("{} is a stub of the tests", self.name)
    }

    fn field(&self, field_args: WindowUDFFieldArgs) -> Result<FieldRef> {
        Ok(Field::new(field_args.name(), DataType::UInt64, false).into())
    }
}

fn window(name: &'static str) -> Rc<WindowUDF> {
    Rc::new(WindowUDF::new_from_impl(StubWindow {
        name,
        signature: Signature::nullary(Volatility::Immutable),
    }))
}

/// `rank()` over a window.
pub fn rank_udwf() -> Rc<WindowUDF> {
    window("rank")
}

/// `row_number()` over a window.
pub fn row_number_udwf() -> Rc<WindowUDF> {
    window("row_number")
}
