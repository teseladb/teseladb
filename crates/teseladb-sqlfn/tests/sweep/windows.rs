//! The contract of every window function over every kind of value its signature takes (025 FR-012): over a
//! partition of rows, as a whole, row by row over growing frames when it reads its frame, or by the ranks of the
//! rows' peers when it numbers them, its evaluator either refuses or gives one value per row of the type it declared.
//! It never panics, and every function answers some call.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{Field, FieldRef};
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::{Column, Literal};
use teseladb_sqlfn::window::all_default_window_functions;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::WindowUDF;
use teseladb_sqlplan::expr::type_coercion::functions::fields_with_udf;
use teseladb_sqlplan::function_args::window::expr::ExpressionArgs;
use teseladb_sqlplan::function_args::window::field::WindowUDFFieldArgs;
use teseladb_sqlplan::function_args::window::partition::PartitionEvaluatorArgs;

use crate::{ROWS, quietly, samples};

/// `None` for a refusal, else what went wrong (an empty text when nothing did).
fn check(
    function: &WindowUDF,
    column: Option<&ArrayRef>,
    constants: &[ScalarValue],
    reversed: bool,
) -> Option<String> {
    let kinds: Vec<_> = column.iter().map(|c| c.data_type().to_string()).collect();
    let what = || format!("{}({kinds:?}, {constants:?}) reversed {reversed}", function.name());
    let mut declared: Vec<FieldRef> =
        column.iter().map(|c| Rc::new(Field::new("c0", c.data_type().clone(), true))).collect();
    declared.extend(constants.iter().map(|v| Rc::new(Field::new("l", v.data_type(), true))));
    // The planner calls only what the signature accepts.
    fields_with_udf(&declared, function).ok()?;
    let outcome = quietly(|| -> Result<String> {
        let mut exprs: Vec<Rc<dyn PhysicalExpr>> = Vec::new();
        let mut fields: Vec<FieldRef> = Vec::new();
        let mut values: Vec<ArrayRef> = Vec::new();
        if let Some(column) = column {
            exprs.push(Rc::new(Column::new("c0", 0)));
            fields.push(Rc::new(Field::new("c0", column.data_type().clone(), true)));
            values.push(column.clone());
        }
        for (n, value) in constants.iter().enumerate() {
            exprs.push(Rc::new(Literal::new(value.clone())));
            fields.push(Rc::new(Field::new(format!("l{n}"), value.data_type(), true)));
            values.push(value.to_array_of_size(ROWS)?);
        }
        let field = function.field(WindowUDFFieldArgs::new(&fields, function.name()))?;
        let _ = function.expressions(ExpressionArgs::new(&exprs, &fields));
        let mut evaluator = function.partition_evaluator_factory(PartitionEvaluatorArgs::new(
            &exprs, &fields, reversed, false,
        ))?;
        let out = if evaluator.include_rank() {
            evaluator.evaluate_all_with_rank(ROWS, &[0..2, 2..3, 3..ROWS])?
        } else if evaluator.uses_window_frame() {
            let rows: Vec<ScalarValue> = (0..ROWS)
                .map(|row| evaluator.evaluate(&values, &(0..row + 1)))
                .collect::<Result<_>>()?;
            ScalarValue::iter_to_array(rows)?
        } else {
            evaluator.evaluate_all(&values, ROWS)?
        };
        if out.len() != ROWS {
            return Ok(format!("{}: {} rows for {ROWS}", what(), out.len()));
        }
        if out.data_type() != field.data_type() && !out.data_type().is_null() {
            return Ok(format!(
                "{}: gave {} for the declared {}",
                what(),
                out.data_type(),
                field.data_type()
            ));
        }
        Ok(String::new())
    });
    match outcome {
        Ok(Ok(found)) => Some(found),
        Ok(Err(_)) => None,
        Err(_) => Some(format!("{}: panicked", what())),
    }
}

#[test]
fn every_window_function_refuses_or_gives_a_value_of_its_type_for_each_row() {
    let (wide, narrow) = samples();
    let int = &narrow[0];
    let mut found = Vec::new();
    for function in all_default_window_functions() {
        let name = function.name().to_owned();
        if function.documentation().is_none() {
            found.push(format!("{name} has no documentation"));
        }
        let _ = (function.reverse_expr(), function.sort_options(), function.simplify());
        let mut outcomes = Vec::new();
        for reversed in [false, true] {
            outcomes.push(check(&function, None, &[], reversed));
            let constants = (0..ROWS).filter_map(|row| ScalarValue::try_from_array(int, row).ok());
            for constant in constants {
                outcomes.push(check(&function, None, &[constant], reversed));
            }
            for column in &wide {
                let field = Rc::new(Field::new("c0", column.data_type().clone(), true));
                let Ok(coerced) = fields_with_udf(&[field], function.as_ref()) else { continue };
                let Ok(column) = cast(column, coerced[0].data_type()) else { continue };
                outcomes.push(check(&function, Some(&column), &[], reversed));
                for row in 0..ROWS {
                    let Ok(offset) = ScalarValue::try_from_array(int, row) else { continue };
                    let Ok(default) = ScalarValue::try_from_array(&column, (row + 2) % ROWS) else {
                        continue;
                    };
                    outcomes.push(check(
                        &function,
                        Some(&column),
                        std::slice::from_ref(&offset),
                        reversed,
                    ));
                    outcomes.push(check(&function, Some(&column), &[offset, default], reversed));
                }
            }
        }
        if !outcomes.iter().flatten().any(String::is_empty) {
            found.push(format!("{name} answered no call"));
        }
        found.extend(outcomes.into_iter().flatten().filter(|why| !why.is_empty()));
    }
    assert!(found.is_empty(), "{} calls broke the contract:\n{}", found.len(), found.join("\n"));
}
