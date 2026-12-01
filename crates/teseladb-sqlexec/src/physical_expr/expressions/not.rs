// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Not expression

use std::fmt;
use std::hash::Hash;
use std::rc::Rc;

use crate::physical_expr::PhysicalExpr;

use teseladb_columns::datatypes::{DataType, FieldRef, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::{Result, ScalarValue, cast::as_boolean_array};
use teseladb_sqlplan::expr::ColumnarValue;
use teseladb_sqlplan::expr::interval_arithmetic::Interval;
#[expect(deprecated)]
use teseladb_sqlplan::expr::statistics::Distribution::{self, Bernoulli};
use teseladb_sqlplan::internal_err;

/// Not expression
#[derive(Debug, Eq)]
pub struct NotExpr {
    /// Input expression
    arg: Rc<dyn PhysicalExpr>,
}

// Manually derive PartialEq and Hash to work around https://github.com/rust-lang/rust/issues/78808
impl PartialEq for NotExpr {
    fn eq(&self, other: &Self) -> bool {
        self.arg.eq(&other.arg)
    }
}

impl Hash for NotExpr {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.arg.hash(state);
    }
}

impl NotExpr {
    /// Create new not expression
    pub fn new(arg: Rc<dyn PhysicalExpr>) -> Self {
        Self { arg }
    }

    /// Get the input expression
    pub fn arg(&self) -> &Rc<dyn PhysicalExpr> {
        &self.arg
    }
}

impl fmt::Display for NotExpr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "NOT {}", self.arg)
    }
}

impl PhysicalExpr for NotExpr {
    fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
        Ok(DataType::Boolean)
    }

    fn nullable(&self, input_schema: &Schema) -> Result<bool> {
        self.arg.nullable(input_schema)
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        match self.arg.evaluate(batch)? {
            ColumnarValue::Array(array) => {
                let array = as_boolean_array(&array)?;
                Ok(ColumnarValue::Array(Rc::new(teseladb_columns::compute::kernels::boolean::not(
                    array,
                )?)))
            }
            ColumnarValue::Scalar(scalar) => {
                if scalar.is_null() {
                    return Ok(ColumnarValue::Scalar(ScalarValue::Boolean(None)));
                }
                let bool_value: bool = scalar.try_into()?;
                Ok(ColumnarValue::Scalar(ScalarValue::from(!bool_value)))
            }
        }
    }

    fn return_field(&self, input_schema: &Schema) -> Result<FieldRef> {
        self.arg.return_field(input_schema)
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![&self.arg]
    }

    fn with_new_children(
        self: Rc<Self>,
        children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(Rc::new(NotExpr::new(Rc::clone(&children[0]))))
    }

    fn evaluate_bounds(&self, children: &[&Interval]) -> Result<Interval> {
        children[0].not()
    }

    fn propagate_constraints(
        &self,
        interval: &Interval,
        children: &[&Interval],
    ) -> Result<Option<Vec<Interval>>> {
        let complemented_interval = interval.not()?;

        Ok(children[0].intersect(complemented_interval)?.map(|result| vec![result]))
    }

    #[expect(deprecated)]
    fn evaluate_statistics(&self, children: &[&Distribution]) -> Result<Distribution> {
        match children[0] {
            Bernoulli(b) => {
                let p_value = b.p_value();
                if p_value.is_null() {
                    Ok(children[0].clone())
                } else {
                    let one = ScalarValue::new_one(&p_value.data_type())?;
                    Distribution::new_bernoulli(one.sub_checked(p_value)?)
                }
            }
            _ => internal_err!("NotExpr can only operate on Boolean datatypes"),
        }
    }

    #[expect(deprecated)]
    fn propagate_statistics(
        &self,
        parent: &Distribution,
        children: &[&Distribution],
    ) -> Result<Option<Vec<Distribution>>> {
        match (parent, children[0]) {
            (Bernoulli(parent), Bernoulli(child)) => {
                let parent_range = parent.range();
                let result = if parent_range == Interval::TRUE {
                    if child.range() == Interval::TRUE {
                        None
                    } else {
                        Some(vec![Distribution::new_bernoulli(ScalarValue::new_zero(
                            &child.data_type(),
                        )?)?])
                    }
                } else if parent_range == Interval::FALSE {
                    if child.range() == Interval::FALSE {
                        None
                    } else {
                        Some(vec![Distribution::new_bernoulli(ScalarValue::new_one(
                            &child.data_type(),
                        )?)?])
                    }
                } else {
                    Some(vec![])
                };
                Ok(result)
            }
            _ => internal_err!("NotExpr can only operate on Boolean datatypes"),
        }
    }

    fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NOT ")?;
        self.arg.fmt_sql(f)
    }
}

/// Creates a unary expression NOT
pub fn not(arg: Rc<dyn PhysicalExpr>) -> Result<Rc<dyn PhysicalExpr>> {
    Ok(Rc::new(NotExpr::new(arg)))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {

    use super::*;
    use crate::physical_expr::expressions::{Column, col};

    use teseladb_columns::{array::BooleanArray, datatypes::*};
    use teseladb_sqlplan::physical_common::physical_expr::fmt_sql;

    #[test]
    fn neg_op() -> Result<()> {
        let schema = schema();

        let expr = not(col("a", &schema)?)?;
        assert_eq!(expr.data_type(&schema)?, DataType::Boolean);
        assert!(expr.nullable(&schema)?);

        let input = BooleanArray::from(vec![Some(true), None, Some(false)]);
        let expected = &BooleanArray::from(vec![Some(false), None, Some(true)]);

        let batch = RecordBatch::try_new(schema, vec![Rc::new(input)])?;

        let result = expr
            .evaluate(&batch)?
            .into_array(batch.num_rows())
            .expect("Failed to convert to array");
        let result = as_boolean_array(&result).expect("failed to downcast to BooleanArray");
        assert_eq!(result, expected);

        Ok(())
    }

    #[test]
    fn test_evaluate_bounds() -> Result<()> {
        // Note that `None` for boolean intervals is converted to `Some(false)`
        // / `Some(true)` by `Interval::make`, so it is not explicitly tested
        // here

        // if the bounds are all booleans (false, true) so is the negation
        assert_evaluate_bounds(
            Interval::make(Some(false), Some(true))?,
            Interval::make(Some(false), Some(true))?,
        )?;
        // (true, false) is not tested because it is not a valid interval (lower
        // bound is greater than upper bound)
        assert_evaluate_bounds(
            Interval::make(Some(true), Some(true))?,
            Interval::make(Some(false), Some(false))?,
        )?;
        assert_evaluate_bounds(
            Interval::make(Some(false), Some(false))?,
            Interval::make(Some(true), Some(true))?,
        )?;
        Ok(())
    }

    fn assert_evaluate_bounds(interval: Interval, expected_interval: Interval) -> Result<()> {
        let not_expr = not(col("a", &schema())?)?;
        assert_eq!(not_expr.evaluate_bounds(&[&interval])?, expected_interval);
        Ok(())
    }

    #[test]
    #[expect(deprecated)]
    fn test_evaluate_statistics() -> Result<()> {
        let _schema = &Schema::new(vec![Field::new("a", DataType::Boolean, false)]);
        let a = Rc::new(Column::new("a", 0)) as _;
        let expr = not(a)?;

        // Uniform with non-boolean bounds
        assert!(
            expr.evaluate_statistics(&[&Distribution::new_uniform(Interval::make_unbounded(
                &DataType::Float64
            )?)?])
            .is_err()
        );

        // Exponential
        assert!(
            expr.evaluate_statistics(&[&Distribution::new_exponential(
                ScalarValue::from(1.0),
                ScalarValue::from(1.0),
                true
            )?])
            .is_err()
        );

        // Gaussian
        assert!(
            expr.evaluate_statistics(&[&Distribution::new_gaussian(
                ScalarValue::from(1.0),
                ScalarValue::from(1.0),
            )?])
            .is_err()
        );

        // Bernoulli
        assert_eq!(
            expr.evaluate_statistics(&[&Distribution::new_bernoulli(ScalarValue::from(0.0),)?])?,
            Distribution::new_bernoulli(ScalarValue::from(1.))?
        );

        assert_eq!(
            expr.evaluate_statistics(&[&Distribution::new_bernoulli(ScalarValue::from(1.0),)?])?,
            Distribution::new_bernoulli(ScalarValue::from(0.))?
        );

        assert_eq!(
            expr.evaluate_statistics(&[&Distribution::new_bernoulli(ScalarValue::from(0.25),)?])?,
            Distribution::new_bernoulli(ScalarValue::from(0.75))?
        );

        assert!(
            expr.evaluate_statistics(&[&Distribution::new_generic(
                ScalarValue::Null,
                ScalarValue::Null,
                ScalarValue::Null,
                Interval::make_unbounded(&DataType::UInt8)?
            )?])
            .is_err()
        );

        // Unknown with non-boolean interval as range
        assert!(
            expr.evaluate_statistics(&[&Distribution::new_generic(
                ScalarValue::Null,
                ScalarValue::Null,
                ScalarValue::Null,
                Interval::make_unbounded(&DataType::Float64)?
            )?])
            .is_err()
        );

        Ok(())
    }

    #[test]
    fn test_fmt_sql() -> Result<()> {
        let schema = schema();

        let expr = not(col("a", &schema)?)?;

        let display_string = expr.to_string();
        assert_eq!(display_string, "NOT a@0");

        let sql_string = fmt_sql(expr.as_ref()).to_string();
        assert_eq!(sql_string, "NOT a");

        Ok(())
    }

    #[test]
    fn not_expressions_follow_their_argument() -> Result<()> {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);
        let schema = schema();
        let a = NotExpr::new(col("a", &schema)?);
        assert!(a == NotExpr::new(col("a", &schema)?));
        assert!(a != NotExpr::new(Rc::new(Column::new("b", 0))));
        assert_eq!(hasher.hash_one(&a), hasher.hash_one(NotExpr::new(col("a", &schema)?)));
        Ok(())
    }

    #[test]
    fn a_certain_result_fixes_the_argument_to_its_opposite() -> Result<()> {
        let expr = not(col("a", &schema())?)?;
        let unknown = Interval::make(Some(false), Some(true))?;
        assert_eq!(
            expr.propagate_constraints(&Interval::TRUE, &[&unknown])?,
            Some(vec![Interval::FALSE])
        );
        assert_eq!(
            expr.propagate_constraints(&Interval::FALSE, &[&unknown])?,
            Some(vec![Interval::TRUE])
        );
        // NOT true cannot be true.
        assert_eq!(expr.propagate_constraints(&Interval::TRUE, &[&Interval::TRUE])?, None);
        Ok(())
    }

    #[test]
    #[expect(deprecated)]
    fn statistics_of_not_turn_the_probability_around() -> Result<()> {
        let expr = not(col("a", &schema())?)?;
        let bernoulli = |p: f64| Distribution::new_bernoulli(ScalarValue::from(p));
        let certain = bernoulli(1.0)?;
        let impossible = bernoulli(0.0)?;
        let even = bernoulli(0.5)?;

        assert_eq!(expr.propagate_statistics(&certain, &[&certain])?, None);
        assert_eq!(expr.propagate_statistics(&certain, &[&even])?, Some(vec![bernoulli(0.0)?]));
        assert_eq!(expr.propagate_statistics(&impossible, &[&impossible])?, None);
        assert_eq!(expr.propagate_statistics(&impossible, &[&even])?, Some(vec![bernoulli(1.0)?]));
        assert_eq!(expr.propagate_statistics(&even, &[&even])?, Some(vec![]));

        let gaussian = Distribution::new_gaussian(ScalarValue::from(1.0), ScalarValue::from(1.0))?;
        let err = expr.propagate_statistics(&even, &[&gaussian]).unwrap_err();
        assert!(err.to_string().contains("NotExpr can only operate on Boolean datatypes"));

        let unknown_probability = Distribution::new_bernoulli(ScalarValue::Float64(None))?;
        assert_eq!(expr.evaluate_statistics(&[&unknown_probability])?, unknown_probability);
        Ok(())
    }

    fn schema() -> SchemaRef {
        thread_local! {
            static SCHEMA: SchemaRef = {
            Rc::new(Schema::new(vec![Field::new("a", DataType::Boolean, true)]))
            };
        }
        SCHEMA.with(Rc::clone)
    }
}
