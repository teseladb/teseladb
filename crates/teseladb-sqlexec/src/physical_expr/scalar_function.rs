// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Declaration of built-in (scalar) functions.
//! This module contains built-in functions' enumeration and metadata.
//!
//! Generally, a function has:
//! * a signature
//! * a return type, that is a function of the incoming argument's types
//! * the computation, that must accept each valid signature
//!
//! * Signature: see `Signature`
//! * Return type: a function `(arg_types) -> return_type`. E.g. for sqrt, ([f32]) -> f32, ([f64]) -> f64.
//!
//! This module also has a set of coercion rules to improve user experience: if an argument i32 is passed
//! to a function that supports f64, it is coerced to f64.

use std::fmt::{self, Debug, Formatter};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::Literal;

use teseladb_columns::array::{Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, FieldRef, Schema};
use teseladb_sqlplan::common::config::{ConfigEntry, ConfigOptions};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::interval_arithmetic::Interval;
use teseladb_sqlplan::expr::sort_properties::ExprProperties;
use teseladb_sqlplan::expr::type_coercion::functions::fields_with_udf;
use teseladb_sqlplan::expr::{
    ColumnarValue, ExpressionPlacement, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, Volatility,
};
use teseladb_sqlplan::internal_err;

/// Physical expression of a scalar function
pub struct ScalarFunctionExpr {
    fun: Rc<ScalarUDF>,
    name: String,
    args: Vec<Rc<dyn PhysicalExpr>>,
    return_field: FieldRef,
    config_options: Rc<ConfigOptions>,
}

impl Debug for ScalarFunctionExpr {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.debug_struct("ScalarFunctionExpr")
            .field("fun", &"<FUNC>")
            .field("name", &self.name)
            .field("args", &self.args)
            .field("return_field", &self.return_field)
            .finish()
    }
}

impl ScalarFunctionExpr {
    /// Create a new Scalar function
    pub fn new(
        name: &str,
        fun: Rc<ScalarUDF>,
        args: Vec<Rc<dyn PhysicalExpr>>,
        return_field: FieldRef,
        config_options: Rc<ConfigOptions>,
    ) -> Self {
        Self { fun, name: name.to_owned(), args, return_field, config_options }
    }

    /// Create a new Scalar function
    pub fn try_new(
        fun: Rc<ScalarUDF>,
        args: Vec<Rc<dyn PhysicalExpr>>,
        schema: &Schema,
        config_options: Rc<ConfigOptions>,
    ) -> Result<Self> {
        let name = fun.name().to_string();
        let arg_fields = args.iter().map(|e| e.return_field(schema)).collect::<Result<Vec<_>>>()?;

        // verify that input data types is consistent with function's `TypeSignature`
        fields_with_udf(&arg_fields, fun.as_ref())?;

        let arguments = args
            .iter()
            .map(|e| e.downcast_ref::<Literal>().map(|literal| literal.value()))
            .collect::<Vec<_>>();
        let ret_args = ReturnFieldArgs { arg_fields: &arg_fields, scalar_arguments: &arguments };
        let return_field = fun.return_field_from_args(ret_args)?;
        Ok(Self { fun, name, args, return_field, config_options })
    }

    /// Get the scalar function implementation
    pub fn fun(&self) -> &ScalarUDF {
        &self.fun
    }

    /// The name for this expression
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Input arguments
    pub fn args(&self) -> &[Rc<dyn PhysicalExpr>] {
        &self.args
    }

    /// Data type produced by this expression
    pub fn return_type(&self) -> &DataType {
        self.return_field.data_type()
    }

    /// The same function, with its result nullable or not.
    pub fn with_nullable(mut self, nullable: bool) -> Self {
        self.return_field = self.return_field.as_ref().clone().with_nullable(nullable).into();
        self
    }

    /// Whether the function can give a null.
    pub fn nullable(&self) -> bool {
        self.return_field.is_nullable()
    }

    /// The options of the statement the function runs in.
    pub fn config_options(&self) -> &ConfigOptions {
        &self.config_options
    }

    /// Returns whether this function expression's argument types and literal
    /// values have been audited as candidates for range-key locality analysis.
    ///
    /// See [`ScalarUDFImpl::supports_range_key_locality_analysis`] for the safety
    /// requirements.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the range-key locality analysis of the optimizer reads it; its tests do here"
        )
    )]
    pub(crate) fn supports_range_key_locality_analysis(
        &self,
        input_schema: &Schema,
    ) -> Result<bool> {
        let argument_types = self
            .args
            .iter()
            .map(|argument| argument.data_type(input_schema))
            .collect::<Result<Vec<_>>>()?;
        let literal_arguments = self
            .args
            .iter()
            .map(|argument| argument.downcast_ref::<Literal>().map(Literal::value))
            .collect::<Vec<_>>();
        Ok(self.fun.supports_range_key_locality_analysis(&argument_types, &literal_arguments))
    }
}

impl fmt::Display for ScalarFunctionExpr {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        write!(f, "{}({})", self.name, teseladb_sqlplan::expr_vec_fmt!(self.args))
    }
}

impl PartialEq for ScalarFunctionExpr {
    fn eq(&self, o: &Self) -> bool {
        if std::ptr::eq(self, o) {
            // The equality implementation is somewhat expensive, so let's short-circuit when possible.
            return true;
        }
        let Self { fun, name, args, return_field, config_options } = self;
        fun.eq(&o.fun)
            && name.eq(&o.name)
            && args.eq(&o.args)
            && return_field.eq(&o.return_field)
            && (Rc::ptr_eq(config_options, &o.config_options)
                || sorted_config_entries(config_options)
                    == sorted_config_entries(&o.config_options))
    }
}
impl Eq for ScalarFunctionExpr {}
impl Hash for ScalarFunctionExpr {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let Self {
            fun,
            name,
            args,
            return_field,
            config_options: _, // expensive to hash, and often equal
        } = self;
        fun.hash(state);
        name.hash(state);
        args.hash(state);
        return_field.hash(state);
    }
}

fn sorted_config_entries(config_options: &ConfigOptions) -> Vec<ConfigEntry> {
    let mut entries = config_options.entries();
    entries.sort_by(|l, r| l.key.cmp(&r.key));
    entries
}

impl PhysicalExpr for ScalarFunctionExpr {
    fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
        Ok(self.return_field.data_type().clone())
    }

    fn nullable(&self, _input_schema: &Schema) -> Result<bool> {
        Ok(self.return_field.is_nullable())
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        let args = self.args.iter().map(|e| e.evaluate(batch)).collect::<Result<Vec<_>>>()?;

        let arg_fields = self
            .args
            .iter()
            .map(|e| e.return_field(batch.schema_ref()))
            .collect::<Result<Vec<_>>>()?;

        let input_empty = args.is_empty();
        let input_all_scalar = args.iter().all(|arg| matches!(arg, ColumnarValue::Scalar(_)));

        // evaluate the function
        let output = self.fun.invoke_with_args(ScalarFunctionArgs {
            args,
            arg_fields,
            number_rows: batch.num_rows(),
            return_field: Rc::clone(&self.return_field),
            config_options: Rc::clone(&self.config_options),
        })?;

        if let ColumnarValue::Array(array) = &output
            && array.len() != batch.num_rows()
        {
            // If the arguments are a non-empty slice of scalar values, we can assume that
            // returning a one-element array is equivalent to returning a scalar.
            let preserve_scalar = array.len() == 1 && !input_empty && input_all_scalar;
            return if preserve_scalar {
                ScalarValue::try_from_array(array, 0).map(ColumnarValue::Scalar)
            } else {
                internal_err!(
                    "UDF {} returned a different number of rows than expected. Expected: {}, Got: {}",
                    self.name,
                    batch.num_rows(),
                    array.len()
                )
            };
        }
        Ok(output)
    }

    fn return_field(&self, _input_schema: &Schema) -> Result<FieldRef> {
        Ok(Rc::clone(&self.return_field))
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        self.args.iter().collect()
    }

    fn with_new_children(
        self: Rc<Self>,
        children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(Rc::new(ScalarFunctionExpr::new(
            &self.name,
            Rc::clone(&self.fun),
            children,
            Rc::clone(&self.return_field),
            Rc::clone(&self.config_options),
        )))
    }

    fn evaluate_bounds(&self, children: &[&Interval]) -> Result<Interval> {
        self.fun.evaluate_bounds(children)
    }

    fn propagate_constraints(
        &self,
        interval: &Interval,
        children: &[&Interval],
    ) -> Result<Option<Vec<Interval>>> {
        self.fun.propagate_constraints(interval, children)
    }

    fn get_properties(&self, children: &[ExprProperties]) -> Result<ExprProperties> {
        let sort_properties = self.fun.output_ordering(children)?;
        let preserves_lex_ordering = self.fun.preserves_lex_ordering(children)?;
        let strictly_order_preserving = self.fun.strictly_order_preserving(children)?;
        let children_range = children.iter().map(|props| &props.range).collect::<Vec<_>>();
        let range = self.fun().evaluate_bounds(&children_range)?;
        // Unbounded Null bounds carry no type information, even from an override.
        // Recover the resolved output type while preserving all other intervals.
        let range = if range.data_type() == DataType::Null && range.is_unbounded() {
            Interval::make_unbounded(self.return_type()).unwrap_or(range)
        } else {
            range
        };

        Ok(ExprProperties {
            sort_properties,
            range,
            preserves_lex_ordering,
            strictly_order_preserving,
        })
    }

    fn fmt_sql(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}(", self.name)?;
        for (i, expr) in self.args.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            expr.fmt_sql(f)?;
        }
        write!(f, ")")
    }

    fn is_volatile_node(&self) -> bool {
        self.fun.signature().volatility == Volatility::Volatile
    }

    fn placement(&self) -> ExpressionPlacement {
        let arg_placements: Vec<_> = self.args.iter().map(|arg| arg.placement()).collect();
        self.fun.placement(&arg_placements)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::physical_expr::expressions::Column;
    use teseladb_columns::array::{ArrayRef, Int32Array};
    use teseladb_columns::datatypes::{Field, IntervalUnit, TimeUnit};
    use teseladb_sqlplan::expr::sort_properties::SortProperties;
    use teseladb_sqlplan::expr::{ScalarUDFImpl, Signature};
    use teseladb_sqlplan::physical_common::physical_expr::is_volatile;

    /// Test UDF with configurable volatility and return type, using default bounds.
    #[derive(Debug, PartialEq, Eq, Hash)]
    struct MockScalarUDF {
        signature: Signature,
        return_type: DataType,
    }

    impl ScalarUDFImpl for MockScalarUDF {
        fn name(&self) -> &str {
            "mock_function"
        }

        fn signature(&self) -> &Signature {
            &self.signature
        }

        fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
            Ok(self.return_type.clone())
        }

        fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
            Ok(ColumnarValue::Scalar(ScalarValue::try_from(&self.return_type)?))
        }
    }

    fn default_bounds_expr(return_type: DataType) -> ScalarFunctionExpr {
        ScalarFunctionExpr::try_new(
            Rc::new(ScalarUDF::from(MockScalarUDF {
                signature: Signature::exact(vec![], Volatility::Immutable),
                return_type,
            })),
            vec![],
            &Schema::empty(),
            Rc::new(ConfigOptions::default()),
        )
        .unwrap()
    }

    #[test]
    fn properties_recover_return_type_without_changing_bounds_evaluation() {
        for data_type in [
            DataType::Null,
            DataType::Boolean,
            DataType::Int32,
            DataType::UInt64,
            DataType::Float64,
            DataType::Utf8,
            DataType::Timestamp(TimeUnit::Second, None),
            DataType::Timestamp(TimeUnit::Nanosecond, Some("America/Goose_Bay".into())),
            DataType::Time32(TimeUnit::Millisecond),
            DataType::Time64(TimeUnit::Microsecond),
            DataType::List(Rc::new(Field::new("item", DataType::Int32, true))),
        ] {
            let expr = default_bounds_expr(data_type.clone());
            let properties = expr.get_properties(&[]).unwrap();
            assert_eq!(properties.range, Interval::make_unbounded(&data_type).unwrap());
            assert_eq!(properties.sort_properties, SortProperties::Unordered);
            assert!(!properties.preserves_lex_ordering);
            assert!(!properties.strictly_order_preserving);
            // Direct bounds evaluation does not use the property-analysis fallback.
            assert_eq!(
                expr.evaluate_bounds(&[]).unwrap(),
                Interval::make_unbounded(&DataType::Null).unwrap()
            );
        }
    }

    #[test]
    fn properties_keep_unknown_bounds_for_unsupported_return_type() {
        // This unit is not supported for Time32 by ScalarValue/Interval.
        let data_type = DataType::Time32(TimeUnit::Nanosecond);
        assert!(Interval::make_unbounded(&data_type).is_err());
        let properties = default_bounds_expr(data_type).get_properties(&[]).unwrap();
        assert_eq!(properties.range, Interval::make_unbounded(&DataType::Null).unwrap());
    }

    #[derive(Debug, PartialEq, Eq, Hash)]
    struct BoundsUDF {
        inner: MockScalarUDF,
        fail: bool,
    }

    impl ScalarUDFImpl for BoundsUDF {
        fn name(&self) -> &str {
            "bounds_function"
        }

        fn signature(&self) -> &Signature {
            self.inner.signature()
        }

        fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
            self.inner.return_type(arg_types)
        }

        fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
            self.inner.invoke_with_args(args)
        }

        fn evaluate_bounds(&self, inputs: &[&Interval]) -> Result<Interval> {
            if self.fail {
                return internal_err!("bounds evaluation failed");
            }
            Ok(inputs[0].clone())
        }
    }

    fn bounds_expr(fail: bool) -> ScalarFunctionExpr {
        ScalarFunctionExpr::try_new(
            Rc::new(ScalarUDF::from(BoundsUDF {
                inner: MockScalarUDF {
                    signature: Signature::exact(vec![DataType::Int32], Volatility::Immutable),
                    return_type: DataType::Int32,
                },
                fail,
            })),
            vec![Rc::new(Column::new("a", 0))],
            &Schema::new(vec![Field::new("a", DataType::Int32, true)]),
            Rc::new(ConfigOptions::default()),
        )
        .unwrap()
    }

    #[test]
    fn properties_preserve_udf_bounds() {
        let expr = bounds_expr(false);
        for (lower, upper) in [
            (Some(0), Some(100)),
            (Some(1), Some(1)),
            (None, Some(100)),
            (Some(0), None),
            (None, None),
        ] {
            let bounds = Interval::make::<i32>(lower, upper).unwrap();
            let child = ExprProperties::new_unknown().with_range(bounds.clone());
            assert_eq!(expr.get_properties(&[child]).unwrap().range, bounds);
            assert_eq!(expr.evaluate_bounds(&[&bounds]).unwrap(), bounds);
        }
    }

    #[test]
    fn properties_recover_type_from_explicit_unknown_bounds() {
        let expr = bounds_expr(false);
        let bounds = Interval::make_unbounded(&DataType::Null).unwrap();
        let child = ExprProperties::new_unknown().with_range(bounds.clone());
        assert_eq!(
            expr.get_properties(&[child]).unwrap().range,
            Interval::make_unbounded(&DataType::Int32).unwrap()
        );
        assert_eq!(expr.evaluate_bounds(&[&bounds]).unwrap(), bounds);
    }

    #[test]
    fn properties_propagate_udf_bounds_errors() {
        let expr = bounds_expr(true);
        let bounds = Interval::make::<i32>(Some(0), Some(100)).unwrap();
        let child = ExprProperties::new_unknown().with_range(bounds.clone());
        assert!(
            expr.get_properties(&[child])
                .unwrap_err()
                .to_string()
                .contains("bounds evaluation failed")
        );
        assert!(
            expr.evaluate_bounds(&[&bounds])
                .unwrap_err()
                .to_string()
                .contains("bounds evaluation failed")
        );
    }

    #[test]
    fn test_scalar_function_volatile_node() {
        // Create a volatile UDF
        let volatile_udf = Rc::new(ScalarUDF::from(MockScalarUDF {
            return_type: DataType::Int32,
            signature: Signature::uniform(1, vec![DataType::Float32], Volatility::Volatile),
        }));

        // Create a non-volatile UDF
        let stable_udf = Rc::new(ScalarUDF::from(MockScalarUDF {
            return_type: DataType::Int32,
            signature: Signature::uniform(1, vec![DataType::Float32], Volatility::Stable),
        }));

        let schema = Schema::new(vec![Field::new("a", DataType::Float32, false)]);
        let args = vec![Rc::new(Column::new("a", 0)) as Rc<dyn PhysicalExpr>];
        let config_options = Rc::new(ConfigOptions::new());

        // Test volatile function
        let volatile_expr = ScalarFunctionExpr::try_new(
            volatile_udf,
            args.clone(),
            &schema,
            Rc::clone(&config_options),
        )
        .unwrap();

        assert!(volatile_expr.is_volatile_node());
        let volatile_arc: Rc<dyn PhysicalExpr> = Rc::new(volatile_expr);
        assert!(is_volatile(&volatile_arc));

        // Test non-volatile function
        let stable_expr =
            ScalarFunctionExpr::try_new(stable_udf, args, &schema, config_options).unwrap();

        assert!(!stable_expr.is_volatile_node());
        let stable_arc: Rc<dyn PhysicalExpr> = Rc::new(stable_expr);
        assert!(!is_volatile(&stable_arc));
    }

    /// Builds `date_bin(stride, ts)` and checks whether locality analysis is allowed.
    fn date_bin_supports_locality_with_stride(
        function: Rc<ScalarUDF>,
        stride: Rc<dyn PhysicalExpr>,
    ) -> Result<bool> {
        let schema = Schema::new(vec![
            Field::new("stride", DataType::Interval(IntervalUnit::MonthDayNano), true),
            Field::new("ts", DataType::Timestamp(TimeUnit::Nanosecond, None), true),
        ]);
        let expr = ScalarFunctionExpr::try_new(
            function,
            vec![stride, Rc::new(Column::new("ts", 1))],
            &schema,
            Rc::new(ConfigOptions::default()),
        )?;
        expr.supports_range_key_locality_analysis(&schema)
    }

    #[test]
    fn range_key_locality_analysis_receives_literal_values() -> Result<()> {
        let function = teseladb_sqlfn::scalar::datetime::date_bin();
        let hour = Rc::new(Literal::new(ScalarValue::new_interval_mdn(0, 0, 3_600_000_000_000)));
        let month = Rc::new(Literal::new(ScalarValue::new_interval_mdn(1, 0, 0)));

        assert!(date_bin_supports_locality_with_stride(Rc::clone(&function), hour)?);
        assert!(!date_bin_supports_locality_with_stride(function, month)?);
        Ok(())
    }

    #[test]
    fn range_key_locality_analysis_preserves_aliases() -> Result<()> {
        let date_bin = teseladb_sqlfn::scalar::datetime::date_bin();
        let function = Rc::new(date_bin.as_ref().clone().with_aliases(["date_bin_alias"]));
        let hour = Rc::new(Literal::new(ScalarValue::new_interval_mdn(0, 0, 3_600_000_000_000)));
        let month = Rc::new(Literal::new(ScalarValue::new_interval_mdn(1, 0, 0)));

        assert!(date_bin_supports_locality_with_stride(Rc::clone(&function), hour)?);
        assert!(!date_bin_supports_locality_with_stride(function, month)?);
        Ok(())
    }

    #[test]
    fn range_key_locality_analysis_rejects_non_literal_parameters() -> Result<()> {
        use crate::physical_expr::expressions::CastExpr;

        let function = teseladb_sqlfn::scalar::datetime::date_bin();
        let column = Rc::new(Column::new("stride", 0));
        let hour = Rc::new(Literal::new(ScalarValue::new_interval_mdn(0, 0, 3_600_000_000_000)));
        let cast =
            Rc::new(CastExpr::new(hour, DataType::Interval(IntervalUnit::MonthDayNano), None));

        assert!(!date_bin_supports_locality_with_stride(Rc::clone(&function), column)?);
        assert!(!date_bin_supports_locality_with_stride(function, cast)?);
        Ok(())
    }

    #[test]
    fn range_key_locality_analysis_accepts_date_trunc() -> Result<()> {
        let schema = Schema::new(vec![Field::new(
            "ts",
            DataType::Timestamp(TimeUnit::Nanosecond, None),
            true,
        )]);
        let expr = ScalarFunctionExpr::try_new(
            teseladb_sqlfn::scalar::datetime::date_trunc(),
            vec![Rc::new(Literal::new(ScalarValue::from("hour"))), Rc::new(Column::new("ts", 0))],
            &schema,
            Rc::new(ConfigOptions::default()),
        )?;
        assert!(expr.supports_range_key_locality_analysis(&schema)?);
        Ok(())
    }

    #[test]
    fn datetime_properties_use_resolved_return_types() {
        use teseladb_sqlfn::scalar::datetime::date_bin::DateBinFunc;
        use teseladb_sqlfn::scalar::datetime::from_unixtime::FromUnixtimeFunc;

        for source_type in [
            DataType::Timestamp(TimeUnit::Second, None),
            DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into())),
            DataType::Time32(TimeUnit::Millisecond),
            DataType::Time64(TimeUnit::Microsecond),
        ] {
            let expr = ScalarFunctionExpr::try_new(
                Rc::new(ScalarUDF::from(DateBinFunc::new())),
                vec![
                    Rc::new(Literal::new(ScalarValue::new_interval_mdn(0, 0, 60_000_000_000))),
                    Rc::new(Column::new("ts", 0)),
                ],
                &Schema::new(vec![Field::new("ts", source_type.clone(), true)]),
                Rc::new(ConfigOptions::default()),
            )
            .unwrap();
            let properties = expr
                .get_properties(&[
                    ExprProperties::new_unknown().with_order(SortProperties::Singleton),
                    ExprProperties::new_unknown()
                        .with_range(Interval::make_unbounded(&source_type).unwrap()),
                ])
                .unwrap();
            assert_eq!(properties.range, Interval::make_unbounded(&source_type).unwrap());
        }

        for (session_tz, explicit_tz, expected_tz) in [
            (None, None, None),
            (Some("America/Denver"), None, Some("America/Denver")),
            (Some("America/Denver"), Some("America/Goose_Bay"), Some("America/Goose_Bay")),
        ] {
            let mut config = ConfigOptions::default();
            config.execution.time_zone = session_tz.map(|tz| tz.parse().unwrap());
            let udf = FromUnixtimeFunc::new_with_config(&config);
            let mut args: Vec<Rc<dyn PhysicalExpr>> = vec![Rc::new(Column::new("c", 0))];
            if let Some(tz) = explicit_tz {
                args.push(Rc::new(Literal::new(ScalarValue::from(tz))));
            }
            let children = vec![ExprProperties::new_unknown(); args.len()];
            let expr = ScalarFunctionExpr::try_new(
                Rc::new(ScalarUDF::from(udf)),
                args,
                &Schema::new(vec![Field::new("c", DataType::Int64, true)]),
                Rc::new(config),
            )
            .unwrap();
            // The literal's timezone was resolved during construction, even
            // though the child intervals here contain no value information.
            let expected = DataType::Timestamp(TimeUnit::Second, expected_tz.map(Into::into));
            assert_eq!(
                expr.get_properties(&children).unwrap().range,
                Interval::make_unbounded(&expected).unwrap()
            );
        }
    }

    #[test]
    fn checked_time_arithmetic_uses_recovered_function_type() -> Result<()> {
        use crate::physical_expr::expressions::BinaryExpr;
        use teseladb_columns::compute::SortOptions;
        use teseladb_sqlfn::scalar::datetime::date_trunc::DateTruncFunc;
        use teseladb_sqlplan::expr::Operator;

        let time_type = DataType::Time64(TimeUnit::Nanosecond);
        let precision = Rc::new(Literal::new(ScalarValue::from("hour")));
        let precision_properties = precision.get_properties(&[])?;
        let date_trunc = ScalarFunctionExpr::try_new(
            Rc::new(ScalarUDF::from(DateTruncFunc::new())),
            vec![precision, Rc::new(Column::new("t", 0))],
            &Schema::new(vec![Field::new("t", time_type.clone(), true)]),
            Rc::new(ConfigOptions::default()),
        )?;
        let time_properties = ExprProperties::new_unknown()
            .with_order(SortProperties::Ordered(SortOptions::default()))
            .with_range(Interval::make_unbounded(&time_type)?);
        let truncated_properties =
            date_trunc.get_properties(&[precision_properties, time_properties])?;
        assert_eq!(truncated_properties.range, Interval::make_unbounded(&time_type)?);
        assert_eq!(
            truncated_properties.sort_properties,
            SortProperties::Ordered(SortOptions::default())
        );
        let interval =
            Rc::new(Literal::new(ScalarValue::new_interval_mdn(0, 0, 7_200_000_000_000)));
        let interval_properties = interval.get_properties(&[])?;
        let shifted = BinaryExpr::new(Rc::new(date_trunc), Operator::Plus, interval)
            .with_fail_on_overflow(true);

        // Checked arithmetic still wraps time-of-day across midnight. Recovering
        // the function's type is necessary to recognize this non-monotonic case.
        assert_eq!(
            shifted.get_properties(&[truncated_properties, interval_properties])?.sort_properties,
            SortProperties::Unordered
        );
        Ok(())
    }

    /// Gives an array of `rows` sevens whatever its input.
    #[derive(Debug, PartialEq, Eq, Hash)]
    struct FixedRowsUDF {
        signature: Signature,
        rows: usize,
    }

    impl ScalarUDFImpl for FixedRowsUDF {
        fn name(&self) -> &str {
            "fixed_rows"
        }

        fn signature(&self) -> &Signature {
            &self.signature
        }

        fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
            Ok(DataType::Int32)
        }

        fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
            Ok(ColumnarValue::Array(Rc::new(Int32Array::from(vec![7; self.rows]))))
        }
    }

    fn column_a_schema() -> Schema {
        Schema::new(vec![Field::new("a", DataType::Int32, true)])
    }

    fn fixed_rows_expr(rows: usize, args: Vec<Rc<dyn PhysicalExpr>>) -> ScalarFunctionExpr {
        let signature = if args.is_empty() {
            Signature::exact(vec![], Volatility::Immutable)
        } else {
            Signature::any(args.len(), Volatility::Immutable)
        };
        ScalarFunctionExpr::try_new(
            Rc::new(ScalarUDF::from(FixedRowsUDF { signature, rows })),
            args,
            &column_a_schema(),
            Rc::new(ConfigOptions::default()),
        )
        .unwrap()
    }

    fn column_a() -> Rc<dyn PhysicalExpr> {
        Rc::new(Column::new("a", 0))
    }

    fn five() -> Rc<dyn PhysicalExpr> {
        Rc::new(Literal::new(ScalarValue::Int32(Some(5))))
    }

    fn three_rows() -> RecordBatch {
        RecordBatch::try_new(
            Rc::new(column_a_schema()),
            vec![Rc::new(Int32Array::from(vec![1, 2, 3])) as ArrayRef],
        )
        .unwrap()
    }

    #[test]
    fn one_row_from_scalar_arguments_is_a_scalar() -> Result<()> {
        let ColumnarValue::Scalar(value) =
            fixed_rows_expr(1, vec![five()]).evaluate(&three_rows())?
        else {
            panic!("one row from scalar arguments is a scalar");
        };
        assert_eq!(value, ScalarValue::Int32(Some(7)));

        let ColumnarValue::Array(array) =
            fixed_rows_expr(3, vec![column_a()]).evaluate(&three_rows())?
        else {
            panic!("as many rows as the batch is an array");
        };
        assert_eq!(array.len(), 3);
        Ok(())
    }

    #[test]
    fn a_function_giving_another_number_of_rows_is_an_internal_error() {
        for expr in [
            fixed_rows_expr(1, vec![column_a()]),
            fixed_rows_expr(1, vec![]),
            fixed_rows_expr(2, vec![five()]),
        ] {
            let err = expr.evaluate(&three_rows()).unwrap_err();
            assert!(
                err.to_string().contains("returned a different number of rows than expected"),
                "{err}"
            );
        }
    }

    #[test]
    fn debug_hides_the_function_and_sql_lists_the_arguments() {
        let expr = fixed_rows_expr(3, vec![column_a(), five()]);
        let debug = format!("{expr:?}");
        assert!(debug.contains("ScalarFunctionExpr") && debug.contains("<FUNC>"), "{debug}");
        assert!(debug.contains("fixed_rows"), "{debug}");
        assert_eq!(
            teseladb_sqlplan::physical_common::physical_expr::fmt_sql(&expr).to_string(),
            "fixed_rows(a, 5)"
        );
        assert_eq!(expr.placement(), ExpressionPlacement::KeepInPlace);
    }

    #[test]
    fn nullability_follows_the_return_field() -> Result<()> {
        let expr = fixed_rows_expr(3, vec![column_a()]);
        assert!(expr.nullable());
        let expr = expr.with_nullable(false);
        assert!(!expr.nullable());
        assert!(!PhysicalExpr::nullable(&expr, &column_a_schema())?);
        Ok(())
    }

    #[test]
    fn the_default_constraint_propagation_leaves_children_alone() -> Result<()> {
        let expr = fixed_rows_expr(3, vec![column_a()]);
        let bounds = Interval::make::<i32>(Some(0), Some(10))?;
        assert_eq!(expr.propagate_constraints(&bounds, &[&bounds])?, Some(vec![]));
        Ok(())
    }

    #[test]
    fn functions_are_equal_when_every_part_is() {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);

        let expr = fixed_rows_expr(3, vec![column_a()]);
        let same = fixed_rows_expr(3, vec![column_a()]);
        assert!(PartialEq::eq(&expr, &expr));
        assert!(expr == same);
        assert_eq!(hasher.hash_one(&expr), hasher.hash_one(&same));

        let renamed = ScalarFunctionExpr::new(
            "renamed",
            Rc::clone(&expr.fun),
            expr.args.clone(),
            Rc::clone(&expr.return_field),
            Rc::clone(&expr.config_options),
        );
        assert!(expr != renamed);
        assert!(expr != fixed_rows_expr(2, vec![column_a()]));
        assert!(expr != fixed_rows_expr(3, vec![five()]));
        assert!(expr != fixed_rows_expr(3, vec![column_a()]).with_nullable(false));

        let mut config = ConfigOptions::default();
        config.execution.time_zone = Some("UTC".parse().unwrap());
        let configured = ScalarFunctionExpr::new(
            expr.name(),
            Rc::clone(&expr.fun),
            expr.args.clone(),
            Rc::clone(&expr.return_field),
            Rc::new(config),
        );
        assert!(expr != configured);
    }
}
