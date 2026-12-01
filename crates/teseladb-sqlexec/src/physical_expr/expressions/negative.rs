// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Negation (-) expression

use std::hash::Hash;
use std::rc::Rc;

use crate::physical_expr::PhysicalExpr;

use teseladb_columns::datatypes::FieldRef;
use teseladb_columns::{
    compute::kernels::numeric::neg_wrapping,
    datatypes::{DataType, Schema},
    record_batch::RecordBatch,
};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::interval_arithmetic::Interval;
use teseladb_sqlplan::expr::sort_properties::{ExprProperties, SortProperties};
#[expect(deprecated)]
use teseladb_sqlplan::expr::statistics::Distribution::{
    self, Bernoulli, Exponential, Gaussian, Generic, Uniform,
};
use teseladb_sqlplan::expr::{
    ColumnarValue,
    type_coercion::{is_interval, is_signed_numeric, is_timestamp},
};
use teseladb_sqlplan::{internal_err, plan_err};

/// Negative expression
#[derive(Debug, Eq)]
pub struct NegativeExpr {
    /// Input expression
    arg: Rc<dyn PhysicalExpr>,
}

// Manually derive PartialEq and Hash to work around https://github.com/rust-lang/rust/issues/78808
impl PartialEq for NegativeExpr {
    fn eq(&self, other: &Self) -> bool {
        self.arg.eq(&other.arg)
    }
}

impl Hash for NegativeExpr {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.arg.hash(state);
    }
}

impl NegativeExpr {
    /// Create new not expression
    pub fn new(arg: Rc<dyn PhysicalExpr>) -> Self {
        Self { arg }
    }

    /// Get the input expression
    pub fn arg(&self) -> &Rc<dyn PhysicalExpr> {
        &self.arg
    }
}

impl std::fmt::Display for NegativeExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "(- {})", self.arg)
    }
}

impl PhysicalExpr for NegativeExpr {
    fn data_type(&self, input_schema: &Schema) -> Result<DataType> {
        self.arg.data_type(input_schema)
    }

    fn nullable(&self, input_schema: &Schema) -> Result<bool> {
        self.arg.nullable(input_schema)
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        match self.arg.evaluate(batch)? {
            ColumnarValue::Array(array) => {
                let result = neg_wrapping(array.as_ref())?;
                Ok(ColumnarValue::Array(result))
            }
            ColumnarValue::Scalar(scalar) => Ok(ColumnarValue::Scalar(scalar.arithmetic_negate()?)),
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
        Ok(Rc::new(NegativeExpr::new(Rc::clone(&children[0]))))
    }

    /// Given the child interval of a NegativeExpr, it calculates the NegativeExpr's interval.
    /// Reflects the bounds unless signed integer negation can wrap.
    fn evaluate_bounds(&self, children: &[&Interval]) -> Result<Interval> {
        negate_bounds(children[0])
    }

    /// Returns a new [`Interval`] of a NegativeExpr  that has the existing `interval` given that
    /// given the input interval is known to be `children`.
    fn propagate_constraints(
        &self,
        interval: &Interval,
        children: &[&Interval],
    ) -> Result<Option<Vec<Interval>>> {
        let negated_interval = negate_bounds(interval)?;

        Ok(children[0].intersect(negated_interval)?.map(|result| vec![result]))
    }

    #[expect(deprecated)]
    fn evaluate_statistics(&self, children: &[&Distribution]) -> Result<Distribution> {
        match children[0] {
            Uniform(u) => Distribution::new_uniform(u.range().arithmetic_negate()?),
            Exponential(e) => Distribution::new_exponential(
                e.rate().clone(),
                e.offset().arithmetic_negate()?,
                !e.positive_tail(),
            ),
            Gaussian(g) => {
                Distribution::new_gaussian(g.mean().arithmetic_negate()?, g.variance().clone())
            }
            Bernoulli(_) => {
                internal_err!("NegativeExpr cannot operate on Boolean datatypes")
            }
            Generic(u) => Distribution::new_generic(
                u.mean().arithmetic_negate()?,
                u.median().arithmetic_negate()?,
                u.variance().clone(),
                u.range().arithmetic_negate()?,
            ),
        }
    }

    /// Negation reverses ordering only when the input cannot cross a wrap.
    fn get_properties(&self, children: &[ExprProperties]) -> Result<ExprProperties> {
        Ok(ExprProperties {
            sort_properties: if children[0].sort_properties != SortProperties::Singleton
                && negation_may_wrap(&children[0].range)
            {
                SortProperties::Unordered
            } else {
                -children[0].sort_properties
            },
            range: negate_bounds(&children[0].range)?,
            preserves_lex_ordering: false,
            // Negation is one-to-one but reverses the ordering direction.
            strictly_order_preserving: false,
        })
    }

    fn fmt_sql(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "(- ")?;
        self.arg.fmt_sql(f)?;
        write!(f, ")")
    }
}

fn negate_bounds(range: &Interval) -> Result<Interval> {
    if range.data_type() == DataType::Null {
        return Ok(range.clone());
    }
    if range.data_type().is_signed_integer() && negation_may_wrap(range) {
        // Do not derive bounds across a possible integer wrap.
        return Interval::make_unbounded(&range.data_type());
    }
    range.arithmetic_negate()
}

// Signed integer array negation wraps at the minimum value.
fn negation_may_wrap(range: &Interval) -> bool {
    let data_type = range.data_type();
    data_type == DataType::Null
        || (data_type.is_signed_integer()
            && (range.lower().is_null()
                || ScalarValue::min(&data_type).as_ref() == Some(range.lower())))
}

/// Creates a unary expression NEGATIVE
///
/// # Errors
///
/// This function errors when the argument's type is not signed numeric
pub fn negative(arg: Rc<dyn PhysicalExpr>, input_schema: &Schema) -> Result<Rc<dyn PhysicalExpr>> {
    let data_type = arg.data_type(input_schema)?;
    if data_type.is_null() {
        Ok(arg)
    } else if !is_signed_numeric(&data_type)
        && !is_interval(&data_type)
        && !is_timestamp(&data_type)
    {
        plan_err!("Negation only supports numeric, interval and timestamp types")
    } else {
        Ok(Rc::new(NegativeExpr::new(arg)))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::physical_expr::expressions::{Column, col};

    use teseladb_columns::array::*;
    use teseladb_columns::datatypes::DataType::{Float32, Float64, Int8, Int16, Int32, Int64};
    use teseladb_columns::datatypes::*;
    use teseladb_sqlplan::common::cast::as_primitive_array;
    use teseladb_sqlplan::common::{ScalarValue, SqlError};

    use teseladb_sqlplan::physical_common::physical_expr::fmt_sql;

    macro_rules! test_array_negative_op {
        ($DATA_TY:tt, $ARRAY_TY:ty, $($VALUE:expr),*   ) => {
            let schema = Schema::new(vec![Field::new("a", DataType::$DATA_TY, true)]);
            let expr = negative(col("a", &schema)?, &schema)?;
            assert_eq!(expr.data_type(&schema)?, DataType::$DATA_TY);
            assert!(expr.nullable(&schema)?);
            let mut arr = Vec::new();
            let mut arr_expected = Vec::new();
            $(
                arr.push(Some($VALUE));
                arr_expected.push(Some(-$VALUE));
            )+
            arr.push(None);
            arr_expected.push(None);
            let input = <$ARRAY_TY>::from(arr);
            let expected = &<$ARRAY_TY>::from(arr_expected);
            let batch =
                RecordBatch::try_new(Rc::new(schema.clone()), vec![Rc::new(input)])?;
            let result = expr.evaluate(&batch)?.into_array(batch.num_rows()).expect("Failed to convert to array");
            let result =
                as_primitive_array(&result).expect(format!("failed to downcast to {:?}Array", $DATA_TY).as_str());
            assert_eq!(result, expected);
        };
    }

    #[test]
    fn array_negative_op() -> Result<()> {
        test_array_negative_op!(Int8, Int8Array, 2i8, 1i8);
        test_array_negative_op!(Int16, Int16Array, 234i16, 123i16);
        test_array_negative_op!(Int32, Int32Array, 2345i32, 1234i32);
        test_array_negative_op!(Int64, Int64Array, 23456i64, 12345i64);
        test_array_negative_op!(Float32, Float32Array, 2345.0f32, 1234.0f32);
        test_array_negative_op!(Float64, Float64Array, 23456.0f64, 12345.0f64);
        Ok(())
    }

    #[test]
    fn test_wrapping_negation_properties() {
        let expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));
        let ordered = SortProperties::Ordered(Default::default());
        for data_type in [Int8, Int16, Int32, Int64] {
            let minimum = ScalarValue::min(&data_type).unwrap();
            let full = Interval::make_unbounded(&data_type).unwrap();
            let singleton = Interval::try_new(minimum.clone(), minimum.clone()).unwrap();
            for range in [
                full.clone(),
                singleton.clone(),
                Interval::try_new(ScalarValue::try_from(&data_type).unwrap(), minimum).unwrap(),
            ] {
                let child =
                    ExprProperties::new_unknown().with_range(range.clone()).with_order(ordered);
                let result = expr.get_properties(&[child]).unwrap();
                assert_eq!(result.sort_properties, SortProperties::Unordered);
                assert_eq!(result.range, full);
                assert_eq!(expr.evaluate_bounds(&[&range]).unwrap(), full);
                assert_eq!(
                    expr.propagate_constraints(&range, &[&full]).unwrap(),
                    Some(vec![full.clone()])
                );
            }
            let child = ExprProperties::new_unknown()
                .with_range(singleton)
                .with_order(SortProperties::Singleton);
            assert_eq!(
                expr.get_properties(&[child]).unwrap().sort_properties,
                SortProperties::Singleton
            );
        }
    }

    #[test]
    fn test_non_wrapping_negation_properties() {
        let expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));
        let ranges = [
            Interval::make(Some(i8::MIN + 1), Some(1_i8)).unwrap(),
            Interval::make(Some(i16::MIN + 1), Some(1_i16)).unwrap(),
            Interval::make(Some(i32::MIN + 1), Some(1_i32)).unwrap(),
            Interval::make(Some(i64::MIN + 1), Some(1_i64)).unwrap(),
            // An unbounded upper bound cannot introduce MIN when the lower bound excludes it.
            Interval::make(Some(i8::MIN + 1), None).unwrap(),
            Interval::make(Some(i16::MIN + 1), None).unwrap(),
            Interval::make(Some(i32::MIN + 1), None).unwrap(),
            Interval::make(Some(i64::MIN + 1), None).unwrap(),
            Interval::make(Some(-2_f32), Some(1_f32)).unwrap(),
            Interval::make(Some(-2_f64), Some(1_f64)).unwrap(),
            Interval::make_unbounded(&Float32).unwrap(),
            Interval::make_unbounded(&Float64).unwrap(),
        ];
        for range in ranges {
            let expected_range = range.arithmetic_negate().unwrap();
            for descending in [false, true] {
                for nulls_first in [false, true] {
                    let ordered = SortProperties::Ordered(teseladb_columns::compute::SortOptions {
                        descending,
                        nulls_first,
                    });
                    let child =
                        ExprProperties::new_unknown().with_range(range.clone()).with_order(ordered);
                    let result = expr.get_properties(&[child]).unwrap();
                    assert_eq!(result.sort_properties, -ordered);
                    assert_eq!(result.range, expected_range);
                }
            }
            assert_eq!(expr.evaluate_bounds(&[&range]).unwrap(), expected_range);
            assert_eq!(
                expr.propagate_constraints(&expected_range, &[&range]).unwrap(),
                Some(vec![range])
            );
        }
    }

    #[test]
    fn test_unknown_negation_properties() {
        let expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));
        for order in [
            SortProperties::Ordered(Default::default()),
            SortProperties::Unordered,
            SortProperties::Singleton,
        ] {
            let child = ExprProperties::new_unknown().with_order(order);
            let range = child.range.clone();
            let result = expr.get_properties(&[child]).unwrap();
            assert_eq!(
                result.sort_properties,
                if order == SortProperties::Singleton {
                    SortProperties::Singleton
                } else {
                    SortProperties::Unordered
                }
            );
            assert_eq!(result.range, range);
            assert_eq!(expr.evaluate_bounds(&[&range]).unwrap(), range);
        }
    }

    #[test]
    fn test_negation_bounds_errors() {
        let expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));
        // Boolean intervals cannot be negated. All callers must propagate the error.
        let range = Interval::make(Some(false), Some(true)).unwrap();
        let child = ExprProperties::new_unknown().with_range(range.clone());
        // Compare the error messages without call-site-dependent backtraces.
        let expected = range.arithmetic_negate().unwrap_err().strip_backtrace();
        assert_eq!(expr.evaluate_bounds(&[&range]).unwrap_err().strip_backtrace(), expected);
        assert_eq!(expr.get_properties(&[child]).unwrap_err().strip_backtrace(), expected);
        assert_eq!(
            expr.propagate_constraints(&range, &[&range]).unwrap_err().strip_backtrace(),
            expected
        );
    }

    #[test]
    fn test_evaluate_bounds() -> Result<()> {
        let negative_expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));
        let child_interval = Interval::make(Some(-2), Some(1))?;
        let negative_expr_interval = Interval::make(Some(-1), Some(2))?;
        assert_eq!(negative_expr.evaluate_bounds(&[&child_interval])?, negative_expr_interval);
        Ok(())
    }

    #[test]
    #[expect(deprecated)]
    fn test_evaluate_statistics() -> Result<()> {
        let negative_expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));

        // Uniform
        assert_eq!(
            negative_expr.evaluate_statistics(&[&Distribution::new_uniform(Interval::make(
                Some(-2.),
                Some(3.)
            )?)?])?,
            Distribution::new_uniform(Interval::make(Some(-3.), Some(2.))?)?
        );

        // Bernoulli
        assert!(
            negative_expr
                .evaluate_statistics(&[&Distribution::new_bernoulli(ScalarValue::from(0.75))?])
                .is_err()
        );

        // Exponential
        assert_eq!(
            negative_expr.evaluate_statistics(&[&Distribution::new_exponential(
                ScalarValue::from(1.),
                ScalarValue::from(1.),
                true
            )?])?,
            Distribution::new_exponential(ScalarValue::from(1.), ScalarValue::from(-1.), false)?
        );

        // Gaussian
        assert_eq!(
            negative_expr.evaluate_statistics(&[&Distribution::new_gaussian(
                ScalarValue::from(15),
                ScalarValue::from(225),
            )?])?,
            Distribution::new_gaussian(ScalarValue::from(-15), ScalarValue::from(225),)?
        );

        // Unknown
        assert_eq!(
            negative_expr.evaluate_statistics(&[&Distribution::new_generic(
                ScalarValue::from(15),
                ScalarValue::from(15),
                ScalarValue::from(10),
                Interval::make(Some(10), Some(20))?
            )?])?,
            Distribution::new_generic(
                ScalarValue::from(-15),
                ScalarValue::from(-15),
                ScalarValue::from(10),
                Interval::make(Some(-20), Some(-10))?
            )?
        );

        Ok(())
    }

    #[test]
    fn test_propagate_constraints() -> Result<()> {
        let negative_expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));
        let original_child_interval = Interval::make(Some(-2), Some(3))?;
        let negative_expr_interval = Interval::make(Some(0), Some(4))?;
        let after_propagation = Some(vec![Interval::make(Some(-2), Some(0))?]);
        assert_eq!(
            negative_expr
                .propagate_constraints(&negative_expr_interval, &[&original_child_interval])?,
            after_propagation
        );
        Ok(())
    }

    #[test]
    #[expect(deprecated)]
    fn test_propagate_statistics_range_holders() -> Result<()> {
        let negative_expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));
        let original_child_interval = Interval::make(Some(-2), Some(3))?;
        let after_propagation = Interval::make(Some(-2), Some(0))?;

        let parent = Distribution::new_uniform(Interval::make(Some(0), Some(4))?)?;
        let children: Vec<Vec<Distribution>> = vec![
            vec![Distribution::new_uniform(original_child_interval.clone())?],
            vec![Distribution::new_generic(
                ScalarValue::from(0),
                ScalarValue::from(0),
                ScalarValue::Int32(None),
                original_child_interval.clone(),
            )?],
        ];

        for child_view in children {
            let child_refs: Vec<_> = child_view.iter().collect();
            let actual = negative_expr.propagate_statistics(&parent, &child_refs)?;
            let expected = Some(vec![Distribution::new_from_interval(after_propagation.clone())?]);
            assert_eq!(actual, expected);
        }

        Ok(())
    }

    #[test]
    fn test_negation_valid_types() -> Result<()> {
        let negatable_types = [
            Int8,
            DataType::Timestamp(TimeUnit::Second, None),
            DataType::Interval(IntervalUnit::YearMonth),
        ];
        for negatable_type in negatable_types {
            let schema = Schema::new(vec![Field::new("a", negatable_type, true)]);
            let _expr = negative(col("a", &schema)?, &schema)?;
        }
        Ok(())
    }

    #[test]
    fn test_negation_invalid_types() -> Result<()> {
        let schema = Schema::new(vec![Field::new("a", DataType::Utf8, true)]);
        let expr = negative(col("a", &schema)?, &schema).unwrap_err();
        matches!(expr, SqlError::Plan(_));
        Ok(())
    }

    #[test]
    fn test_fmt_sql() -> Result<()> {
        let expr = NegativeExpr::new(Rc::new(Column::new("a", 0)));
        let display_string = expr.to_string();
        assert_eq!(display_string, "(- a@0)");
        let sql_string = fmt_sql(&expr).to_string();
        assert_eq!(sql_string, "(- a)");

        Ok(())
    }

    #[test]
    fn negatives_follow_their_argument() -> Result<()> {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);
        let a: Rc<dyn PhysicalExpr> = Rc::new(Column::new("a", 0));
        let b: Rc<dyn PhysicalExpr> = Rc::new(Column::new("b", 1));
        let expr = NegativeExpr::new(Rc::clone(&a));
        assert!(expr == NegativeExpr::new(Rc::clone(&a)));
        assert!(expr != NegativeExpr::new(Rc::clone(&b)));
        assert_eq!(hasher.hash_one(&expr), hasher.hash_one(NegativeExpr::new(Rc::clone(&a))));
        let renewed = Rc::new(expr).with_new_children(vec![b])?;
        assert_eq!(renewed.to_string(), "(- b@1)");
        Ok(())
    }
}
