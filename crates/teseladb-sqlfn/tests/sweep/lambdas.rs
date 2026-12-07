//! The contract of the functions that take a lambda (`array_transform`, `array_filter`, `array_any_match`,
//! `array_first`...): over lists of every layout, as a column or a constant, with a lambda that reads its element or
//! one that gives a constant, a function either refuses the call or gives one value per row of the type it declared.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::{Column, Literal};
use teseladb_sqlfn::scalar::nested::all_default_higher_order_functions;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{
    ColumnarValue, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs, HigherOrderUDF,
    LambdaArgument, LambdaParametersProgress, ValueOrLambda,
};

use crate::{ROWS, Shape, i, lists, s, samples};

/// The lists the lambdas run over: every list of the pool, lists of booleans, and a column of null lists.
fn list_columns() -> Vec<ArrayRef> {
    let (wide, _) = samples();
    let mut out: Vec<ArrayRef> = wide
        .into_iter()
        .filter(|a| {
            matches!(
                a.data_type(),
                DataType::List(_) | DataType::LargeList(_) | DataType::FixedSizeList(..)
            )
        })
        .collect();
    let b = |v: Option<bool>| ScalarValue::Boolean(v);
    out.push(lists(
        &DataType::Boolean,
        vec![
            Some(vec![b(Some(true)), b(Some(false))]),
            None,
            Some(vec![]),
            Some(vec![b(None), b(Some(false))]),
            Some(vec![b(Some(true))]),
        ],
    ));
    out.push(lists(&DataType::Int64, vec![None; ROWS]));
    out.push(lists(
        &DataType::Utf8,
        vec![Some(vec![s("x")]), None, Some(vec![s("")]), None, Some(vec![])],
    ));
    out.push(lists(&DataType::Int64, vec![Some(vec![i(1)]); ROWS]));
    out
}

/// The parameters of the one lambda of `function` over `list`, once all are known.
fn parameters(function: &HigherOrderUDF, list: &FieldRef) -> Result<Vec<FieldRef>> {
    let mut lambda: Option<FieldRef> = None;
    for step in 0..4 {
        let fields = [ValueOrLambda::Value(list.clone()), ValueOrLambda::Lambda(lambda.clone())];
        match function.lambda_parameters(step, &fields)? {
            LambdaParametersProgress::Complete(mut all) => return Ok(all.remove(0)),
            LambdaParametersProgress::Partial(mut known) => {
                let params = known.remove(0).unwrap_or_default();
                lambda = params.first().cloned();
            }
        }
    }
    teseladb_sqlplan::plan_err!("{} never knew its parameters", function.name())
}

/// A lambda's body: the first parameter, or a constant.
enum Body {
    Element,
    Constant(ScalarValue),
}

/// What went wrong with one call of `function` over `list` with `body`.
fn check(function: &HigherOrderUDF, list: &ArrayRef, body: &Body, how: Shape) -> Call {
    let what = || format!("{}({}) {how:?}", function.name(), list.data_type());
    let outcome = catch_unwind(AssertUnwindSafe(|| -> Result<Option<String>> {
        let coerced = function.coerce_value_types(&[list.data_type().clone()])?;
        let list = cast(list, &coerced[0])?;
        let list_field = Rc::new(Field::new("l", list.data_type().clone(), true));
        let params = parameters(function, &list_field)?;
        let (expr, body_field, used): (Rc<dyn PhysicalExpr>, FieldRef, Vec<usize>) = match body {
            Body::Element => {
                let Some(first) = params.first() else { return Ok(None) };
                (Rc::new(Column::new(first.name(), 0)), first.clone(), vec![0])
            }
            Body::Constant(value) => (
                Rc::new(Literal::new(value.clone())),
                Rc::new(Field::new("c", value.data_type(), true)),
                vec![],
            ),
        };
        let (value, rows) = match how {
            Shape::Constants(row) => {
                (ColumnarValue::Scalar(ScalarValue::try_from_array(&list, row)?), 1)
            }
            _ => (ColumnarValue::Array(list.clone()), ROWS),
        };
        let scalar = match &value {
            ColumnarValue::Scalar(s) => Some(s.clone()),
            ColumnarValue::Array(_) => None,
        };
        let arg_fields = vec![ValueOrLambda::Value(list_field), ValueOrLambda::Lambda(body_field)];
        let return_field = function.return_field_from_args(HigherOrderReturnFieldArgs {
            arg_fields: &arg_fields,
            scalar_arguments: &[scalar.as_ref(), None],
        })?;
        let lambda = LambdaArgument::new(params, expr, None, &used);
        let out = function
            .invoke_with_args(HigherOrderFunctionArgs {
                args: vec![ValueOrLambda::Value(value), ValueOrLambda::Lambda(lambda)],
                arg_fields,
                number_rows: rows,
                return_field: return_field.clone(),
                config_options: Rc::new(ConfigOptions::default()),
            })?
            .into_array(rows)?;
        if out.len() != rows {
            return Ok(Some(format!("{}: {} rows for {rows}", what(), out.len())));
        }
        if out.data_type() != return_field.data_type() {
            let declared = return_field.data_type();
            return Ok(Some(format!(
                "{}: gave {} for the declared {declared}",
                what(),
                out.data_type()
            )));
        }
        Ok(None)
    }));
    match outcome {
        Ok(Ok(None)) => Call::Answered,
        Ok(Ok(Some(broken))) => Call::Broken(broken),
        Ok(Err(e)) => Call::Refused(format!("{}: {e}", what())),
        Err(_) => Call::Broken(format!("{}: panicked", what())),
    }
}

/// How a call went.
enum Call {
    Answered,
    Refused(String),
    Broken(String),
}

#[test]
fn every_function_of_a_lambda_refuses_or_gives_a_value_of_its_type_for_each_row() {
    let bodies = [
        Body::Element,
        Body::Constant(ScalarValue::Boolean(Some(true))),
        Body::Constant(ScalarValue::Boolean(Some(false))),
        Body::Constant(ScalarValue::Boolean(None)),
        Body::Constant(ScalarValue::Int64(Some(7))),
    ];
    let mut found = Vec::new();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    for function in all_default_higher_order_functions() {
        assert!(function.documentation().is_some(), "{} has no documentation", function.name());
        let (mut answered, mut refused) = (0, Vec::new());
        for list in list_columns() {
            for body in &bodies {
                for how in [Shape::Columns, Shape::Constants(0), Shape::Constants(1)] {
                    match check(&function, &list, body, how) {
                        Call::Answered => answered += 1,
                        Call::Refused(why) => refused.push(why),
                        Call::Broken(why) => found.push(why),
                    }
                }
            }
        }
        if answered == 0 {
            found.push(format!("{} answered no call: {}", function.name(), refused.join(" | ")));
        }
    }
    std::panic::set_hook(hook);
    assert!(found.is_empty(), "{} calls broke the contract:\n{}", found.len(), found.join("\n"));
}
