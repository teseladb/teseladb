// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Declaration of built-in (higher order) functions.
//! This module contains built-in functions' enumeration and metadata.
//!
//! Generally, a function has:
//! * a signature
//! * a return type, that is a function of the incoming argument's types
//! * the computation, that must accept each valid signature
//!
//! * Signature: see `Signature`
//! * Return type: a function `(arg_types) -> return_type`. E.g. for array_transform, ([[f32]], v -> v*2) -> [f32], ([[f32]], v -> v > 3.0) -> [bool].
//!
//! This module also has a set of coercion rules to improve user experience: if an argument i32 is passed
//! to a function that supports f64, it is coerced to f64.

use std::fmt::{self, Debug, Formatter};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::{LambdaExpr, Literal};

use teseladb_columns::array::{Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, FieldRef, Schema};
use teseladb_sqlplan::common::config::{ConfigEntry, ConfigOptions};
use teseladb_sqlplan::common::datatype::FieldExt;
use teseladb_sqlplan::common::utils::remove_list_null_values;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::type_coercion::functions::value_fields_with_higher_order_udf;
use teseladb_sqlplan::expr::{
    ColumnarValue, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs, HigherOrderUDF,
    LambdaArgument, LambdaParametersProgress, ValueOrLambda, Volatility,
};
use teseladb_sqlplan::{exec_err, internal_err, plan_err, plan_error};

use crate::error::Invariant;

/// Per-argument classification cached at construction time.
///
/// Walking the wrapped lambda tree and scanning a `Vec<usize>` of lambda
/// positions used to be done on every `evaluate` call. Both costs collapse
/// to a single up-front pass by storing the classification (and the resolved
/// inner [`LambdaExpr`]) here.
enum ArgSlot {
    /// A regular value-producing expression at this position.
    Value,
    /// A lambda position. Stores the inner [`LambdaExpr`] pre-extracted from
    /// any wrapper expressions that may have been introduced via
    /// [`PhysicalExpr::with_new_children`] tree rewrites.
    Lambda(Rc<LambdaExpr>),
}

/// Physical expression of a higher order function
pub struct HigherOrderFunctionExpr {
    /// A shared instance of the higher-order function
    fun: Rc<HigherOrderUDF>,
    /// The name of the higher-order function
    name: String,
    /// List of expressions to feed to the function as arguments
    ///
    /// For example, for `array_transform([2, 3], v -> v != 2)`, this will be:
    ///
    /// ```text
    /// ListExpression [2,3]
    /// LambdaExpression
    ///     parameters: ["v"]
    ///     body:
    ///         BinaryExpression (!=)
    ///             left:
    ///                 LambdaVariableExpression("v", Field::new("", Int32, false))
    ///             right:
    ///                 LiteralExpression(2)
    /// ```
    args: Vec<Rc<dyn PhysicalExpr>>,
    /// Per-arg classification, parallel to `args`. Length always equals
    /// `args.len()`. Lambda variants carry the resolved inner [`LambdaExpr`]
    /// so `evaluate` doesn't walk through wrapper nodes.
    slots: Vec<ArgSlot>,
    /// The output field associated this expression
    ///
    /// For example, for `array_transform([2, 3], v -> v != 2)`, this will be
    /// `Field::new("", DataType::new_list(DataType::Boolean, true), true)`
    return_field: FieldRef,
    /// The config options at execution time
    config_options: Rc<ConfigOptions>,
}

impl Debug for HigherOrderFunctionExpr {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        let lambda_positions: Vec<_> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| matches!(slot, ArgSlot::Lambda(_)).then_some(i))
            .collect();
        f.debug_struct("HigherOrderFunctionExpr")
            .field("fun", &"<FUNC>")
            .field("name", &self.name)
            .field("args", &self.args)
            .field("lambda_positions", &lambda_positions)
            .field("return_field", &self.return_field)
            .finish()
    }
}

impl HigherOrderFunctionExpr {
    /// Create a new Higher Order function
    ///
    /// Note that lambda arguments must be present directly in args as [LambdaExpr],
    /// and not as a wrapped child of any arg
    pub fn try_new_with_schema(
        fun: Rc<HigherOrderUDF>,
        args: Vec<Rc<dyn PhysicalExpr>>,
        schema: &Schema,
        config_options: Rc<ConfigOptions>,
    ) -> Result<Self> {
        let name = fun.name().to_string();
        let mut slots = Vec::with_capacity(args.len());
        let arg_fields = args
            .iter()
            .map(|e| match e.downcast_ref::<LambdaExpr>() {
                Some(lambda) => {
                    slots.push(ArgSlot::Lambda(Rc::new(lambda.clone())));
                    Ok(ValueOrLambda::Lambda(lambda.body().return_field(schema)?))
                }
                None => {
                    slots.push(ArgSlot::Value);
                    Ok(ValueOrLambda::Value(e.return_field(schema)?))
                }
            })
            .collect::<Result<Vec<_>>>()?;

        // verify that input data types is consistent with function's `HigherOrderTypeSignature`
        value_fields_with_higher_order_udf(&arg_fields, fun.as_ref())?;

        let arguments = args
            .iter()
            .map(|e| e.downcast_ref::<Literal>().map(|literal| literal.value()))
            .collect::<Vec<_>>();

        let ret_args =
            HigherOrderReturnFieldArgs { arg_fields: &arg_fields, scalar_arguments: &arguments };

        let return_field = fun.return_field_from_args(ret_args)?;

        Ok(Self { fun, name, args, slots, return_field, config_options })
    }

    /// Get the higher order function implementation
    pub fn fun(&self) -> &HigherOrderUDF {
        self.fun.as_ref()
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

    /// Whether the function can give a null.
    pub fn nullable(&self) -> bool {
        self.return_field.is_nullable()
    }

    /// The options of the statement the function runs in.
    pub fn config_options(&self) -> &ConfigOptions {
        &self.config_options
    }

    /// Resolve every lambda's parameter list. Returns an empty `Vec` when
    /// there are no lambdas, avoiding the [`teseladb_sqlplan::expr::HigherOrderUDFImpl::lambda_parameters`]
    /// virtual call entirely.
    fn resolve_lambda_parameters(
        &self,
        fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
    ) -> Result<Vec<Vec<FieldRef>>> {
        let num_lambdas = self.slots.iter().filter(|s| matches!(s, ArgSlot::Lambda(_))).count();
        if num_lambdas == 0 {
            return Ok(Vec::new());
        }
        match self.fun().lambda_parameters(0, fields)? {
            LambdaParametersProgress::Partial(_) => plan_err!(
                "{} lambda_parameters returned a partial result when the return type of all it's lambdas were provided",
                self.name()
            ),
            LambdaParametersProgress::Complete(items) => {
                // functions can support multiple lambdas where some trailing ones are optional,
                // but to simplify the implementor, lambda_parameters returns the parameters of all of them,
                // so we can't do equality check. one example is a `reduce` whose finishing lambda is optional.
                if items.len() < num_lambdas {
                    return exec_err!(
                        "{} invocation defined {num_lambdas} but lambda_parameters returned only {}",
                        self.name(),
                        items.len()
                    );
                }
                Ok(items)
            }
        }
    }
}

impl fmt::Display for HigherOrderFunctionExpr {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        write!(f, "{}({})", self.name, teseladb_sqlplan::expr_vec_fmt!(self.args))
    }
}

impl PartialEq for HigherOrderFunctionExpr {
    fn eq(&self, o: &Self) -> bool {
        if std::ptr::eq(self, o) {
            // The equality implementation is somewhat expensive, so let's short-circuit when possible.
            return true;
        }
        // `slots` is a deterministic function of `fun` and `args`, so it's
        // not part of the comparison.
        let Self { fun, name, args, slots: _, return_field, config_options } = self;
        fun.eq(&o.fun)
            && name.eq(&o.name)
            && args.eq(&o.args)
            && return_field.eq(&o.return_field)
            && (Rc::ptr_eq(config_options, &o.config_options)
                || sorted_config_entries(config_options)
                    == sorted_config_entries(&o.config_options))
    }
}
impl Eq for HigherOrderFunctionExpr {}
impl Hash for HigherOrderFunctionExpr {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let Self {
            fun,
            name,
            args,
            slots: _,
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

impl PhysicalExpr for HigherOrderFunctionExpr {
    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        let mut arg_fields = Vec::with_capacity(self.args.len());
        let mut fields = Vec::with_capacity(self.args.len());
        for (arg, slot) in self.args.iter().zip(&self.slots) {
            match slot {
                ArgSlot::Lambda(lambda) => {
                    let field = lambda.body().return_field(batch.schema_ref())?;
                    arg_fields.push(ValueOrLambda::Lambda(Rc::clone(&field)));
                    fields.push(ValueOrLambda::Lambda(Some(field)));
                }
                ArgSlot::Value => {
                    let field = arg.return_field(batch.schema_ref())?;
                    arg_fields.push(ValueOrLambda::Value(Rc::clone(&field)));
                    fields.push(ValueOrLambda::Value(field));
                }
            }
        }

        let mut lambda_parameters = self.resolve_lambda_parameters(&fields)?.into_iter();

        let args = self
            .args
            .iter()
            .zip(&self.slots)
            .map(|(arg, slot)| match slot {
                ArgSlot::Lambda(lambda) => {
                    // `resolve_lambda_parameters` gives one list of parameters for each lambda.
                    let lambda_params =
                        lambda_parameters.next().invariant("the parameters of a lambda")?;

                    if lambda.params().len() > lambda_params.len() {
                        return exec_err!(
                            "lambda defined {} params but higher-order function support only {}",
                            lambda.params().len(),
                            lambda_params.len()
                        );
                    }

                    let params = std::iter::zip(lambda.params(), lambda_params)
                        .map(|(name, param)| param.renamed(name.as_str()))
                        .collect();

                    // lambda.projection may include indexes of nested lambda variables not present on this batch
                    let projection = lambda
                        .projection()
                        .iter()
                        .copied()
                        .filter(|i| *i < batch.num_columns())
                        .collect::<Vec<_>>();

                    Ok(ValueOrLambda::Lambda(LambdaArgument::new(
                        params,
                        Rc::clone(lambda.projected_body()),
                        if projection.is_empty() {
                            None
                        } else {
                            Some(batch.project(&projection)?)
                        },
                        lambda.used_param_indices(),
                    )))
                }
                ArgSlot::Value => {
                    let value = arg.evaluate(batch)?;

                    let value = if self.fun.clear_null_values()
                        && matches!(value.data_type(), DataType::List(_) | DataType::LargeList(_))
                    {
                        let arr = value.into_array(batch.num_rows())?;
                        if arr.null_count() == 0 {
                            ColumnarValue::Array(arr)
                        } else {
                            ColumnarValue::Array(remove_list_null_values(&arr)?)
                        }
                    } else {
                        value
                    };

                    Ok(ValueOrLambda::Value(value))
                }
            })
            .collect::<Result<Vec<_>>>()?;

        let input_empty = args.is_empty();
        let input_all_scalar =
            args.iter().all(|arg| matches!(arg, ValueOrLambda::Value(ColumnarValue::Scalar(_))));

        // evaluate the function
        let output = self.fun.invoke_with_args(HigherOrderFunctionArgs {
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
                    "higher-order function {} returned a different number of rows than expected. Expected: {}, Got: {}",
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
        if children.len() != self.args.len() {
            return internal_err!(
                "HigherOrderFunctionExpr expects exactly {} child, got {}",
                self.args.len(),
                children.len()
            );
        }

        // Re-derive `slots` for the new children using the original slot kinds
        // as the source of truth for which positions must (still) be lambdas.
        let mut new_slots = Vec::with_capacity(children.len());
        for (i, child) in children.iter().enumerate() {
            match &self.slots[i] {
                ArgSlot::Lambda(_) => {
                    let lambda = wrapped_lambda(child).ok_or_else(|| {
                        plan_error!(
                            "{} unable to unwrap lambda from {} at position {i}",
                            &children[i],
                            self.name()
                        )
                    })?;
                    new_slots.push(ArgSlot::Lambda(Rc::new(lambda.clone())));
                }
                ArgSlot::Value => {
                    if child.is::<LambdaExpr>() {
                        return plan_err!(
                            "{} received a lambda via with_new_children at position {i} that wasn't a lambda before",
                            self.name()
                        );
                    }
                    new_slots.push(ArgSlot::Value);
                }
            }
        }

        Ok(Rc::new(HigherOrderFunctionExpr {
            name: self.name.clone(),
            fun: Rc::clone(&self.fun),
            args: children,
            slots: new_slots,
            return_field: Rc::clone(&self.return_field),
            config_options: Rc::clone(&self.config_options),
        }))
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
}

fn wrapped_lambda(expr: &Rc<dyn PhysicalExpr>) -> Option<&LambdaExpr> {
    let mut current = expr;

    loop {
        if let Some(lambda) = current.downcast_ref::<LambdaExpr>() {
            return Some(lambda);
        } else if current.is::<HigherOrderFunctionExpr>() {
            return None;
        }

        match current.children().as_slice() {
            [single_child] => current = *single_child,
            _ => return None,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::physical_expr::HigherOrderFunctionExpr;
    use crate::physical_expr::create_physical_expr;
    use crate::physical_expr::expressions::Column;
    use crate::physical_expr::expressions::lambda;
    use crate::physical_expr::expressions::not;
    use teseladb_columns::array::RecordBatchOptions;
    use teseladb_columns::array::{ArrayRef, Int32Array};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_sqlplan::common::Result;
    use teseladb_sqlplan::expr::execution_props::ExecutionProps;
    use teseladb_sqlplan::expr::physical_planning_context::PhysicalPlanningContext;
    use teseladb_sqlplan::expr::{
        HigherOrderFunctionArgs, HigherOrderSignature, HigherOrderUDF, HigherOrderUDFImpl,
    };
    use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
    use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;
    use teseladb_sqlplan::physical_common::physical_expr::is_volatile;
    use teseladb_sqltest::assert_contains;

    /// Test helper to create a mock UDF with a specific volatility
    #[derive(Debug, PartialEq, Eq, Hash)]
    struct MockHigherOrderUDF {
        signature: HigherOrderSignature,
    }

    impl HigherOrderUDFImpl for MockHigherOrderUDF {
        fn name(&self) -> &str {
            "mock_function"
        }

        fn signature(&self) -> &HigherOrderSignature {
            &self.signature
        }

        fn lambda_parameters(
            &self,
            _step: usize,
            _fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
        ) -> Result<LambdaParametersProgress> {
            // Offer two params; single-param lambdas just ignore the second.
            Ok(LambdaParametersProgress::Complete(vec![vec![
                Rc::new(Field::new("", DataType::Int32, true)),
                Rc::new(Field::new("", DataType::Int32, true)),
            ]]))
        }

        fn return_field_from_args(&self, args: HigherOrderReturnFieldArgs) -> Result<FieldRef> {
            match &args.arg_fields[0] {
                ValueOrLambda::Lambda(field) | ValueOrLambda::Value(field) => Ok(Rc::clone(field)),
            }
        }

        fn invoke_with_args(&self, args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
            match &args.args[0] {
                ValueOrLambda::Lambda(lambda) => {
                    lambda.evaluate(
                        &[
                            // Sentinel for the first param, distinct from the second's value.
                            &|| {
                                Ok(Rc::new(Int32Array::from(vec![-1000; args.number_rows]))
                                    as ArrayRef)
                            },
                            &|| {
                                Ok(Rc::new(Int32Array::from_iter_values(
                                    (0..args.number_rows as i32).map(|i| 10 * (i + 1)),
                                )) as ArrayRef)
                            },
                        ],
                        |arrays| Ok(arrays.to_vec()),
                    )
                }
                ValueOrLambda::Value(value) => Ok(value.clone()),
            }
        }
    }

    #[test]
    fn two_calls_are_equal_with_the_same_configuration_and_differ_by_their_return_field() {
        let udf = Rc::new(HigherOrderUDF::new_from_impl(MockHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(Volatility::Immutable),
        }));
        let args = vec![Rc::new(Column::new("a", 0)) as Rc<dyn PhysicalExpr>];
        let config_options = Rc::new(ConfigOptions::new());
        let call = |nullable: bool, config: &Rc<ConfigOptions>| {
            let schema = Schema::new(vec![Field::new("a", DataType::Int32, nullable)]);
            HigherOrderFunctionExpr::try_new_with_schema(
                Rc::clone(&udf),
                args.clone(),
                &schema,
                Rc::clone(config),
            )
            .unwrap()
        };
        // The same configuration, shared: equal without comparing its entries.
        assert!(call(true, &config_options) == call(true, &config_options));
        // Equal entries in another configuration.
        assert!(call(true, &config_options) == call(true, &Rc::new(ConfigOptions::new())));
        // A field that may be null is another return field.
        assert!(call(true, &config_options) != call(false, &config_options));
    }

    #[test]
    fn test_higher_order_function_volatile_node() {
        // Create a volatile UDF
        let volatile_udf = Rc::new(HigherOrderUDF::new_from_impl(MockHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(Volatility::Volatile),
        }));

        // Create a non-volatile UDF
        let stable_udf = Rc::new(HigherOrderUDF::new_from_impl(MockHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(Volatility::Stable),
        }));

        let schema = Schema::new(vec![Field::new("a", DataType::Float32, false)]);
        let args = vec![Rc::new(Column::new("a", 0)) as Rc<dyn PhysicalExpr>];
        let config_options = Rc::new(ConfigOptions::new());

        // Test volatile function
        let volatile_expr = HigherOrderFunctionExpr::try_new_with_schema(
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
            HigherOrderFunctionExpr::try_new_with_schema(stable_udf, args, &schema, config_options)
                .unwrap();

        assert!(!stable_expr.is_volatile_node());
        let stable_arc: Rc<dyn PhysicalExpr> = Rc::new(stable_expr);
        assert!(!is_volatile(&stable_arc));
    }

    #[test]
    fn test_higher_order_function_wrapped_lambda() {
        let fun = Rc::new(HigherOrderUDF::new_from_impl(MockHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(Volatility::Stable),
        }));

        let expected = ScalarValue::Int32(Some(42));

        let hof = HigherOrderFunctionExpr::try_new_with_schema(
            fun,
            vec![lambda(["a"], Rc::new(Literal::new(expected.clone()))).unwrap()],
            &Schema::empty(),
            Rc::new(ConfigOptions::new()),
        )
        .unwrap();

        let new_children = vec![not(Rc::clone(&hof.args[0])).unwrap()];
        let wrapped = Rc::new(hof).with_new_children(new_children).unwrap();

        let result = wrapped
            .evaluate(
                &RecordBatch::try_new_with_options(
                    Rc::new(Schema::empty()),
                    vec![],
                    &RecordBatchOptions::new().with_row_count(Some(0)),
                )
                .unwrap(),
            )
            .unwrap();

        let ColumnarValue::Scalar(result) = result else { unreachable!() };

        assert_eq!(result, expected);
    }

    #[test]
    fn test_higher_order_function_badly_wrapped_lambda() {
        let fun = Rc::new(HigherOrderUDF::new_from_impl(MockHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(Volatility::Stable),
        }));

        let hof = HigherOrderFunctionExpr::try_new_with_schema(
            fun,
            vec![
                not(lambda(["a"], Rc::new(Literal::new(ScalarValue::Int32(Some(42))))).unwrap())
                    .unwrap(),
            ],
            &Schema::empty(),
            Rc::new(ConfigOptions::new()),
        )
        .unwrap();

        let result = hof
            .evaluate(
                &RecordBatch::try_new_with_options(
                    Rc::new(Schema::empty()),
                    vec![],
                    &RecordBatchOptions::new().with_row_count(Some(0)),
                )
                .unwrap(),
            )
            .unwrap_err();

        assert_contains!(result.to_string(), "LambdaExpr::evaluate() should not be called");
    }

    #[test]
    fn test_higher_order_function_unexpected_lambda() {
        let fun = Rc::new(HigherOrderUDF::new_from_impl(MockHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(Volatility::Stable),
        }));

        let hof = HigherOrderFunctionExpr::try_new_with_schema(
            fun,
            vec![forty_two()],
            &Schema::empty(),
            Rc::new(ConfigOptions::new()),
        )
        .unwrap();

        let result =
            Rc::new(hof).with_new_children(vec![lambda(["a"], forty_two()).unwrap()]).unwrap_err();

        assert_contains!(
            result.to_string(),
            "mock_function received a lambda via with_new_children at position 0 that wasn't a lambda before"
        );
    }

    /// Exercises the real planner end to end (not hand-picked indices) to
    /// check the "captures before own-params" layout invariant.
    #[test]
    fn test_higher_order_function_two_lambda_params_capture_and_unused_param() {
        use teseladb_sqlplan::common::DFSchema;
        use teseladb_sqlplan::expr::expr::{HigherOrderFunction, LambdaVariable};
        use teseladb_sqlplan::expr::{Expr, col, lambda as logical_lambda};

        let fun = Rc::new(HigherOrderUDF::new_from_impl(MockHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(Volatility::Stable),
        }));

        // Body uses capture "a" and param "v"; param "k" is left unused.
        let v = Expr::LambdaVariable(LambdaVariable::new(
            "v".to_string(),
            Some(Rc::new(Field::new("v", DataType::Int32, true))),
        ));
        let body = col("a") + v;
        let lambda_expr = logical_lambda(["k", "v"], body);

        let schema = DFSchema::from_unqualified_fields(
            vec![Field::new("a", DataType::Int32, false)].into(),
            std::collections::BTreeMap::<String, String>::new(),
        )
        .unwrap();

        let physical_expr = create_physical_expr(
            &Expr::HigherOrderFunction(HigherOrderFunction::new(fun, vec![lambda_expr])),
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )
        .unwrap();

        let batch = RecordBatch::try_new(
            Rc::clone(schema.inner()),
            vec![Rc::new(Int32Array::from(vec![1, 2, 3])) as ArrayRef],
        )
        .unwrap();

        let result = physical_expr.evaluate(&batch).unwrap();
        let ColumnarValue::Array(result) = result else { unreachable!() };

        // a + v; k's sentinel (-1000) must not leak into the result.
        let expected = Int32Array::from(vec![11, 22, 33]);
        assert_eq!(result.as_ref(), &expected);
    }

    fn forty_two() -> Rc<dyn PhysicalExpr> {
        Rc::new(Literal::new(ScalarValue::Int32(Some(42))))
    }

    fn column_a() -> Rc<dyn PhysicalExpr> {
        Rc::new(Column::new("a", 0))
    }

    fn column_a_schema() -> Schema {
        Schema::new(vec![Field::new("a", DataType::Int32, true)])
    }

    fn three_rows() -> RecordBatch {
        RecordBatch::try_new(
            Rc::new(column_a_schema()),
            vec![Rc::new(Int32Array::from(vec![1, 2, 3])) as ArrayRef],
        )
        .unwrap()
    }

    fn mock(volatility: Volatility) -> Rc<HigherOrderUDF> {
        Rc::new(HigherOrderUDF::new_from_impl(MockHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(volatility),
        }))
    }

    fn mock_over(
        fun: Rc<HigherOrderUDF>,
        args: Vec<Rc<dyn PhysicalExpr>>,
        config_options: ConfigOptions,
    ) -> HigherOrderFunctionExpr {
        HigherOrderFunctionExpr::try_new_with_schema(
            fun,
            args,
            &column_a_schema(),
            Rc::new(config_options),
        )
        .unwrap()
    }

    #[test]
    fn debug_sql_and_accessors_describe_the_call() {
        let expr = mock_over(
            mock(Volatility::Stable),
            vec![column_a(), lambda(["v"], forty_two()).unwrap()],
            ConfigOptions::new(),
        );
        let debug = format!("{expr:?}");
        assert!(debug.contains("<FUNC>") && debug.contains("lambda_positions: [1]"), "{debug}");
        assert_eq!(
            teseladb_sqlplan::physical_common::physical_expr::fmt_sql(&expr).to_string(),
            "mock_function(a, (v) -> 42)"
        );
        assert_eq!(expr.args().len(), 2);
        assert_eq!(expr.return_type(), &DataType::Int32);
        assert!(expr.nullable());
        assert_eq!(expr.config_options().entries().len(), ConfigOptions::new().entries().len());
    }

    #[test]
    fn calls_are_equal_when_function_arguments_and_options_are() {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);

        let fun = mock(Volatility::Stable);
        let expr = mock_over(Rc::clone(&fun), vec![column_a()], ConfigOptions::new());
        let same = mock_over(Rc::clone(&fun), vec![column_a()], ConfigOptions::new());
        assert!(PartialEq::eq(&expr, &expr));
        assert!(expr == same);
        assert_eq!(hasher.hash_one(&expr), hasher.hash_one(&same));

        assert!(
            expr != mock_over(mock(Volatility::Volatile), vec![column_a()], ConfigOptions::new())
        );
        assert!(expr != mock_over(Rc::clone(&fun), vec![forty_two()], ConfigOptions::new()));
        let mut zoned = ConfigOptions::new();
        zoned.execution.time_zone = Some("UTC".parse().unwrap());
        assert!(expr != mock_over(fun, vec![column_a()], zoned));
    }

    #[test]
    fn new_children_must_keep_the_count_and_the_lambda_positions() {
        let fun = mock(Volatility::Stable);
        let expr = Rc::new(mock_over(
            Rc::clone(&fun),
            vec![lambda(["v"], forty_two()).unwrap()],
            ConfigOptions::new(),
        ));

        let err = Rc::clone(&expr).with_new_children(vec![forty_two(), forty_two()]).unwrap_err();
        assert_contains!(err.to_string(), "expects exactly 1 child, got 2");

        let err = Rc::clone(&expr).with_new_children(vec![forty_two()]).unwrap_err();
        assert_contains!(err.to_string(), "unable to unwrap lambda");

        // A lambda inside another higher-order call is that call's, not this one's.
        let nested: Rc<dyn PhysicalExpr> = Rc::clone(&expr) as Rc<dyn PhysicalExpr>;
        let err = expr.with_new_children(vec![not(nested).unwrap()]).unwrap_err();
        assert_contains!(err.to_string(), "unable to unwrap lambda");
    }

    #[test]
    fn a_lambda_with_more_parameters_than_the_function_offers_is_an_error() {
        let expr = mock_over(
            mock(Volatility::Stable),
            vec![lambda(["a", "b", "c"], forty_two()).unwrap()],
            ConfigOptions::new(),
        );
        let err = expr.evaluate(&three_rows()).unwrap_err();
        assert_contains!(
            err.to_string(),
            "lambda defined 3 params but higher-order function support only 2"
        );
    }

    #[test]
    fn more_lambdas_than_parameter_lists_is_an_error() {
        let expr = mock_over(
            mock(Volatility::Stable),
            vec![lambda(["a"], forty_two()).unwrap(), lambda(["b"], forty_two()).unwrap()],
            ConfigOptions::new(),
        );
        let err = expr.evaluate(&three_rows()).unwrap_err();
        assert_contains!(
            err.to_string(),
            "mock_function invocation defined 2 but lambda_parameters returned only 1"
        );
    }

    /// Gives an array of `rows` sevens whatever its arguments.
    #[derive(Debug, PartialEq, Eq, Hash)]
    struct FixedRowsHigherOrderUDF {
        signature: HigherOrderSignature,
        rows: usize,
    }

    impl HigherOrderUDFImpl for FixedRowsHigherOrderUDF {
        fn name(&self) -> &str {
            "fixed_rows"
        }

        fn signature(&self) -> &HigherOrderSignature {
            &self.signature
        }

        fn lambda_parameters(
            &self,
            _step: usize,
            _fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
        ) -> Result<LambdaParametersProgress> {
            Ok(LambdaParametersProgress::Complete(vec![]))
        }

        fn return_field_from_args(&self, _args: HigherOrderReturnFieldArgs) -> Result<FieldRef> {
            Ok(Rc::new(Field::new("", DataType::Int32, true)))
        }

        fn invoke_with_args(&self, _args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
            Ok(ColumnarValue::Array(Rc::new(Int32Array::from(vec![7; self.rows]))))
        }
    }

    fn fixed_rows(rows: usize, arg: Rc<dyn PhysicalExpr>) -> HigherOrderFunctionExpr {
        let fun = Rc::new(HigherOrderUDF::new_from_impl(FixedRowsHigherOrderUDF {
            signature: HigherOrderSignature::variadic_any(Volatility::Immutable),
            rows,
        }));
        mock_over(fun, vec![arg], ConfigOptions::new())
    }

    #[test]
    fn one_row_from_scalar_arguments_is_a_scalar_and_other_counts_are_errors() {
        let ColumnarValue::Scalar(value) =
            fixed_rows(1, forty_two()).evaluate(&three_rows()).unwrap()
        else {
            panic!("one row from scalar arguments is a scalar");
        };
        assert_eq!(value, ScalarValue::Int32(Some(7)));

        for expr in [fixed_rows(1, column_a()), fixed_rows(2, forty_two())] {
            let err = expr.evaluate(&three_rows()).unwrap_err();
            assert_contains!(
                err.to_string(),
                "higher-order function fixed_rows returned a different number of rows than expected"
            );
        }
    }
}
