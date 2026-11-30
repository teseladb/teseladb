//! The tests of the higher-order functions over lists (`array_any_match`, `array_filter`, `array_first`,
//! `array_transform`) that plan their expressions with the physical planner: they came with the functions
//! (teseladb-sqlfn) and run here, where the planner of physical expressions is.

/// The helpers of these tests: lists of Int32 and the evaluation of a higher-order function over them.
#[allow(dead_code)]
mod test_utils {
    use std::collections::BTreeMap;
    use std::rc::Rc;

    use teseladb_columns::array::{
        Array, ArrayRef, Float64Array, Int32Array, LargeListArray, ListArray, RecordBatch,
    };
    use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlexec::physical_expr::create_physical_expr;
    use teseladb_sqlplan::common::{DFSchema, Result};
    use teseladb_sqlplan::expr::execution_props::ExecutionProps;
    use teseladb_sqlplan::expr::expr::HigherOrderFunction;
    use teseladb_sqlplan::expr::expr::LambdaVariable;
    use teseladb_sqlplan::expr::physical_planning_context::PhysicalPlanningContext;
    use teseladb_sqlplan::expr::{Expr, HigherOrderUDF, col, lambda};

    /// The lambda variable `v`, an Int32.
    pub fn v() -> Expr {
        Expr::LambdaVariable(LambdaVariable::new(
            "v".to_string(),
            Some(Rc::new(Field::new("v", DataType::Int32, true))),
        ))
    }

    pub fn eval_hof_on_i32_list(
        func: Rc<HigherOrderUDF>,
        list: impl Array + Clone + 'static,
        lambda_body: Expr,
    ) -> Result<ArrayRef> {
        let schema = DFSchema::from_unqualified_fields(
            vec![Field::new("list", list.data_type().clone(), list.is_nullable())].into(),
            BTreeMap::<String, String>::new(),
        )?;

        create_physical_expr(
            &Expr::HigherOrderFunction(HigherOrderFunction::new(
                func,
                vec![col("list"), lambda(["v"], lambda_body)],
            )),
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )?
        .evaluate(&RecordBatch::try_new(Rc::clone(schema.inner()), vec![Rc::new(list.clone())])?)?
        .into_array(list.len())
    }

    /// Evaluates a HOF whose lambda body may capture an outer `number` column.
    pub fn eval_hof_on_i32_list_with_outer(
        func: Rc<HigherOrderUDF>,
        list: impl Array + Clone + 'static,
        number: Int32Array,
        lambda_body: Expr,
    ) -> Result<ArrayRef> {
        assert_eq!(list.len(), number.len());
        let schema = DFSchema::from_unqualified_fields(
            vec![
                Field::new("list", list.data_type().clone(), list.is_nullable()),
                Field::new("number", DataType::Int32, true),
            ]
            .into(),
            BTreeMap::<String, String>::new(),
        )?;

        create_physical_expr(
            &Expr::HigherOrderFunction(HigherOrderFunction::new(
                func,
                vec![col("list"), lambda(["v"], lambda_body)],
            )),
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )?
        .evaluate(&RecordBatch::try_new(
            Rc::clone(schema.inner()),
            vec![Rc::new(list.clone()), Rc::new(number)],
        )?)?
        .into_array(list.len())
    }

    pub fn create_i32_list(
        values: impl Into<Int32Array>,
        offsets: OffsetBuffer<i32>,
        nulls: Option<NullBuffer>,
    ) -> ListArray {
        let list_field = Rc::new(Field::new_list_field(DataType::Int32, true));
        ListArray::new(list_field, offsets, Rc::new(values.into()), nulls)
    }

    pub fn create_i32_large_list(
        values: impl Into<Int32Array>,
        offsets: OffsetBuffer<i64>,
        nulls: Option<NullBuffer>,
    ) -> LargeListArray {
        let list_field = Rc::new(Field::new_list_field(DataType::Int32, true));
        LargeListArray::new(list_field, offsets, Rc::new(values.into()), nulls)
    }

    /// Tests the array function supplied via `run` on small slices of a large
    /// list, checking two independent properties:
    ///
    /// 1. Correctness: results match those from equivalent inputs with compact
    ///    child storage.
    /// 2. Capacity: newly created outputs retain little memory, catching
    ///    reservations based on the full child rather than the visible slice.
    ///    Returning the original input is allowed for no-op cases.
    pub fn check_sliced_list_behavior(run: impl Fn(&ArrayRef) -> Result<ArrayRef>) -> Result<()> {
        let padding = 8192;
        let visible = vec![Some(3.0), None, Some(4.0), Some(9.0), Some(9.0)];
        let values = Float64Array::from_iter(
            std::iter::repeat_n(Some(1.0), padding)
                .chain(visible.iter().copied())
                .chain(std::iter::repeat_n(Some(1.0), padding)),
        );
        let field = Rc::new(Field::new_list_field(DataType::Float64, true));
        let input = ListArray::new(
            Rc::clone(&field),
            OffsetBuffer::from_lengths([padding, 3, 0, 2, padding]),
            Rc::new(values),
            Some(NullBuffer::from(vec![true, true, true, false, true])),
        );
        let compact = ListArray::new(
            Rc::clone(&field),
            OffsetBuffer::from_lengths([3, 0, 2]),
            Rc::new(Float64Array::from(visible)),
            Some(NullBuffer::from(vec![true, true, false])),
        );
        for data_type in [input.data_type().clone(), DataType::LargeList(field)] {
            let input = teseladb_columns::compute::cast(&input, &data_type)?;
            let compact = teseladb_columns::compute::cast(&compact, &data_type)?;
            // Middle slice, empty slice, empty row, and null row with child data.
            for (offset, len) in [(0, 3), (0, 0), (1, 1), (2, 1)] {
                let sliced = input.slice(1 + offset, len);
                let result = run(&sliced)?;
                let expected = run(&compact.slice(offset, len))?;
                assert_eq!(result.as_ref(), expected.as_ref());
                // Compare buffers, since evaluating through a plan re-wraps arrays.
                assert!(
                    result.to_data().ptr_eq(&sliced.to_data())
                        || result.get_buffer_memory_size() < 1024,
                    "{data_type}: {} bytes for {len} rows",
                    result.get_buffer_memory_size()
                );
            }
        }
        Ok(())
    }
}

// The tests of `array_any_match`, which plan their expressions with the physical planner.

mod array_any_match {
    use std::{collections::BTreeMap, rc::Rc};

    use teseladb_columns::{
        array::{
            ArrayRef, BooleanArray, DictionaryArray, Int32Array, ListArray, RecordBatch,
            StringViewArray,
        },
        buffer::{NullBuffer, OffsetBuffer},
        datatypes::{DataType, Field, UInt32Type},
    };
    use teseladb_sqlexec::physical_expr::create_physical_expr;
    use teseladb_sqlplan::common::{DFSchema, Result, ScalarValue};
    use teseladb_sqlplan::expr::{
        Expr, HigherOrderReturnFieldArgs, HigherOrderUDFImpl, ValueOrLambda, col,
        execution_props::ExecutionProps,
        expr::{HigherOrderFunction, LambdaVariable},
        lambda, lit,
        physical_planning_context::PhysicalPlanningContext,
    };

    use crate::test_utils::{
        create_i32_large_list, create_i32_list, eval_hof_on_i32_list,
        eval_hof_on_i32_list_with_outer, v,
    };
    use teseladb_sqlfn::scalar::nested::array_any_match::{
        ArrayAnyMatch, array_any_match_higher_order_function,
    };

    fn run_any_match(
        list: impl teseladb_columns::array::Array + Clone + 'static,
    ) -> Result<ArrayRef> {
        let schema = DFSchema::from_unqualified_fields(
            vec![Field::new("list", list.data_type().clone(), list.is_nullable())].into(),
            BTreeMap::<String, String>::new(),
        )?;

        create_physical_expr(
            &Expr::HigherOrderFunction(HigherOrderFunction::new(
                array_any_match_higher_order_function(),
                vec![
                    col("list"),
                    lambda(
                        ["x"],
                        Expr::LambdaVariable(LambdaVariable::new(
                            "x".to_string(),
                            Some(Rc::new(Field::new("x", DataType::Int32, true))),
                        ))
                        .gt(lit(2i32)),
                    ),
                ],
            )),
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )?
        .evaluate(&RecordBatch::try_new(Rc::clone(schema.inner()), vec![Rc::new(list.clone())])?)?
        .into_array(list.len())
    }

    fn run_any_match_div(
        list: impl teseladb_columns::array::Array + Clone + 'static,
    ) -> Result<ArrayRef> {
        let schema = DFSchema::from_unqualified_fields(
            vec![Field::new("list", list.data_type().clone(), list.is_nullable())].into(),
            BTreeMap::<String, String>::new(),
        )?;

        let x = Expr::LambdaVariable(LambdaVariable::new(
            "x".to_string(),
            Some(Rc::new(Field::new("x", DataType::Int32, true))),
        ));
        // predicate: (100 / x) > 5 — panics on divide by zero if x == 0 is evaluated
        create_physical_expr(
            &Expr::HigherOrderFunction(HigherOrderFunction::new(
                array_any_match_higher_order_function(),
                vec![col("list"), lambda(["x"], (lit(100i32) / x).gt(lit(5i32)))],
            )),
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )?
        .evaluate(&RecordBatch::try_new(Rc::clone(schema.inner()), vec![Rc::new(list.clone())])?)?
        .into_array(list.len())
    }

    fn make_list(values: Vec<i32>, offsets: OffsetBuffer<i32>) -> ListArray {
        make_list_with_nulls(values, offsets, None)
    }

    fn make_list_with_nulls(
        values: Vec<i32>,
        offsets: OffsetBuffer<i32>,
        nulls: Option<NullBuffer>,
    ) -> ListArray {
        ListArray::new(
            Rc::new(Field::new_list_field(DataType::Int32, true)),
            offsets,
            Rc::new(Int32Array::from(values)),
            nulls,
        )
    }

    #[test]
    fn test_any_match_some_true() -> Result<()> {
        let list = make_list(vec![1, 2, 3], OffsetBuffer::from_lengths(vec![3]));
        let result = run_any_match(list)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(true)])
        );
        Ok(())
    }

    #[test]
    fn test_any_match_none_true() -> Result<()> {
        let list = make_list(vec![1, 2], OffsetBuffer::from_lengths(vec![2]));
        let result = run_any_match(list)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(false)])
        );
        Ok(())
    }

    #[test]
    fn test_any_match_empty_array() -> Result<()> {
        let list = make_list(vec![], OffsetBuffer::from_lengths(vec![0]));
        let result = run_any_match(list)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(false)])
        );
        Ok(())
    }

    #[test]
    fn test_any_match_multiple_rows() -> Result<()> {
        let list = make_list(vec![1, 2, 3, 1, 2], OffsetBuffer::from_lengths(vec![3, 2]));
        let result = run_any_match(list)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(true), Some(false)])
        );
        Ok(())
    }

    #[test]
    fn test_any_match_return_field_nullability() -> Result<()> {
        for list_nullable in [true, false] {
            for lambda_nullable in [true, false] {
                let list = Rc::new(Field::new(
                    "list",
                    DataType::new_list(DataType::Int32, true),
                    list_nullable,
                ));
                let lambda = Rc::new(Field::new("predicate", DataType::Boolean, lambda_nullable));
                let arg_fields = [
                    ValueOrLambda::Value(Rc::clone(&list)),
                    ValueOrLambda::Lambda(Rc::clone(&lambda)),
                ];
                let scalar_arguments = [None, None];

                let result =
                    ArrayAnyMatch::new().return_field_from_args(HigherOrderReturnFieldArgs {
                        arg_fields: &arg_fields,
                        scalar_arguments: &scalar_arguments,
                    })?;

                assert_eq!(
                    result,
                    Rc::new(Field::new("", DataType::Boolean, list_nullable || lambda_nullable,))
                );
            }
        }

        Ok(())
    }

    // Predicate must not be evaluated on elements belonging to null rows.
    // The 10 in the null row would satisfy x > 5, but the row result must be None.
    #[test]
    fn test_any_match_should_not_evaluate_predicate_on_values_underlying_null() -> Result<()> {
        let list = make_list_with_nulls(
            vec![1, 2, 10, 1, 2],
            OffsetBuffer::from_lengths(vec![3, 2]),
            Some(NullBuffer::from(vec![false, true])),
        );
        let result = run_any_match(list)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![None, Some(false)])
        );
        Ok(())
    }

    // Predicate must not be evaluated on elements before the slice offset.
    // The 10 before the slice would satisfy x > 5, but it is unreachable.
    #[test]
    fn test_any_match_on_sliced_list_should_not_evaluate_on_unreachable_values() -> Result<()> {
        let list =
            make_list(vec![10, 1, 2, 1, 2], OffsetBuffer::from_lengths(vec![1, 2, 2])).slice(1, 2);
        let result = run_any_match(list)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(false), Some(false)])
        );
        Ok(())
    }

    // 0 in the null row would cause divide by zero if the predicate is evaluated on it.
    #[test]
    fn test_any_match_does_not_evaluate_predicate_on_null_row_values() -> Result<()> {
        let list = make_list_with_nulls(
            vec![1, 2, 0, 4, 5],
            OffsetBuffer::from_lengths(vec![3, 2]),
            Some(NullBuffer::from(vec![false, true])),
        );
        let result = run_any_match_div(list)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![None, Some(true)])
        );
        Ok(())
    }

    // 0 before the slice offset would cause divide by zero if evaluated.
    #[test]
    fn test_any_match_does_not_evaluate_predicate_on_unreachable_values() -> Result<()> {
        let list = make_list(vec![0, 4, 5, 50, 100], OffsetBuffer::from_lengths(vec![1, 2, 2]))
            .slice(1, 2);
        let result = run_any_match_div(list)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(true), Some(false)])
        );
        Ok(())
    }

    #[test]
    fn test_any_match_large_list_parity() -> Result<()> {
        let list =
            create_i32_large_list(vec![1, 2, 3], OffsetBuffer::<i64>::from_lengths(vec![3]), None);
        let result =
            eval_hof_on_i32_list(array_any_match_higher_order_function(), list, v().gt(lit(2i32)))?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(true)])
        );
        Ok(())
    }

    #[test]
    fn test_any_match_captured_outer_column() -> Result<()> {
        let list = create_i32_list(
            vec![1, 50, 4, 50, 7, 50],
            OffsetBuffer::<i32>::from_lengths(vec![2, 2, 2]),
            None,
        );
        let number = Int32Array::from(vec![10, 40, 60]);
        let result = eval_hof_on_i32_list_with_outer(
            array_any_match_higher_order_function(),
            list,
            number,
            v().gt(col("number")),
        )?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(true), Some(true), Some(false)])
        );
        Ok(())
    }

    /// Evaluates `any_match(list, x -> x = needle)` over two rows, `[a, b]` and
    /// `[c, a]`, built from `values`, with the lambda variable declared as the element
    /// type. `needle` carries its own type, as these expressions are planned directly
    /// and so are never type coerced.
    fn run_any_match_eq(values: ArrayRef, needle: Expr) -> Result<ArrayRef> {
        let element_type = values.data_type().clone();
        let element_field = Rc::new(Field::new_list_field(element_type.clone(), true));
        let list = ListArray::new(
            Rc::clone(&element_field),
            OffsetBuffer::<i32>::from_lengths(vec![2, 2]),
            values,
            None,
        );

        let schema = DFSchema::from_unqualified_fields(
            vec![Field::new("list", DataType::List(element_field), true)].into(),
            BTreeMap::<String, String>::new(),
        )?;

        create_physical_expr(
            &Expr::HigherOrderFunction(HigherOrderFunction::new(
                array_any_match_higher_order_function(),
                vec![
                    col("list"),
                    lambda(
                        ["x"],
                        Expr::LambdaVariable(LambdaVariable::new(
                            "x".to_string(),
                            Some(Rc::new(Field::new("x", element_type, true))),
                        ))
                        .eq(needle),
                    ),
                ],
            )),
            &schema,
            &ExecutionProps::new(),
            &PhysicalPlanningContext::default(),
        )?
        .evaluate(&RecordBatch::try_new(Rc::clone(schema.inner()), vec![Rc::new(list)])?)?
        .into_array(2)
    }

    #[test]
    fn test_any_match_on_dictionary_encoded_elements() -> Result<()> {
        let values: ArrayRef =
            Rc::new(DictionaryArray::<UInt32Type>::from_iter(["a", "b", "c", "a"]));
        let result = run_any_match_eq(values, lit("c"))?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(false), Some(true)])
        );
        Ok(())
    }

    #[test]
    fn test_any_match_on_string_view_elements() -> Result<()> {
        let values: ArrayRef = Rc::new(StringViewArray::from(vec!["a", "b", "c", "a"]));
        let needle = lit(ScalarValue::Utf8View(Some("c".to_string())));
        let result = run_any_match_eq(values, needle)?;
        assert_eq!(
            result.as_any().downcast_ref::<BooleanArray>().unwrap(),
            &BooleanArray::from(vec![Some(false), Some(true)])
        );
        Ok(())
    }
}

// The tests of `array_filter`, which plan their expressions with the physical planner.

mod array_filter {
    use std::{collections::BTreeMap, rc::Rc};

    use teseladb_columns::{
        array::{Array, ArrayRef, AsArray, Int32Array, ListArray, OffsetSizeTrait},
        buffer::{NullBuffer, OffsetBuffer},
        compute::cast,
        datatypes::{DataType, Field},
    };

    use crate::test_utils::{
        create_i32_large_list, create_i32_list, eval_hof_on_i32_list,
        eval_hof_on_i32_list_with_outer, v,
    };
    use teseladb_sqlfn::scalar::nested::array_filter::array_filter_higher_order_function;
    use teseladb_sqlplan::expr::{Expr, col, expr::LambdaVariable, lit};

    /// The result must share the input's element and offset buffers.
    fn assert_reuses_input(actual: &ListArray, input: &ListArray) {
        assert_eq!(actual, input);
        assert!(Rc::ptr_eq(actual.values(), input.values()));
        assert!(actual.offsets().ptr_eq(input.offsets()));
    }

    /// Compare physical layouts, which logical equality ignores.
    fn assert_same_layout<O: OffsetSizeTrait>(actual: &dyn Array, expected: &dyn Array) {
        let (actual, expected) = (actual.as_list::<O>(), expected.as_list::<O>());
        assert_eq!(actual.offsets(), expected.offsets());
        assert_eq!(actual.values(), expected.values());
    }

    fn keep_greater_than_two(
        list: impl Array + Clone + 'static,
    ) -> teseladb_sqlplan::common::Result<ArrayRef> {
        eval_hof_on_i32_list(array_filter_higher_order_function(), list, v().gt(lit(2i32)))
    }

    #[test]
    fn filter_basic() {
        let list =
            create_i32_list(vec![1, 2, 3, 4, 5], OffsetBuffer::<i32>::from_lengths(vec![5]), None);

        let res = keep_greater_than_two(list).unwrap();
        let actual = res.as_list::<i32>();

        let expected =
            create_i32_list(vec![3, 4, 5], OffsetBuffer::<i32>::from_lengths(vec![3]), None);

        assert_eq!(actual, &expected);
    }

    #[test]
    fn filter_multiple_sublists() {
        let list = create_i32_list(
            vec![1, 5, 2, 4, 3],
            OffsetBuffer::<i32>::from_lengths(vec![2, 3]),
            None,
        );

        let res = keep_greater_than_two(list).unwrap();
        let actual = res.as_list::<i32>();

        // [1,5] -> [5], [2,4,3] -> [4,3]
        let expected =
            create_i32_list(vec![5, 4, 3], OffsetBuffer::<i32>::from_lengths(vec![1, 2]), None);

        assert_eq!(actual, &expected);
    }

    #[test]
    fn filter_sliced_list() {
        // First sublist [0] is sliced away; sliced array covers sublists [1..3]
        let list = create_i32_list(
            vec![
                0, // Outside the visible list rows.
                1, 5, 2, 4, 3, 7,
            ],
            OffsetBuffer::<i32>::from_lengths(vec![1, 3, 3]),
            None,
        )
        .slice(1, 2);

        let res = keep_greater_than_two(list).unwrap();
        let actual = res.as_list::<i32>();

        // [1,5,2] -> [5], [4,3,7] -> [4,3,7]
        let expected =
            create_i32_list(vec![5, 4, 3, 7], OffsetBuffer::<i32>::from_lengths(vec![1, 3]), None);

        assert_eq!(actual, &expected);
    }

    #[test]
    fn filter_does_not_copy_values_underlying_null_rows() {
        // The NULL list row contains values that pass the predicate. They must
        // not occupy space in the result's element array.
        let list = create_i32_list(
            vec![1, 5, 99, 100, 3, 7],
            OffsetBuffer::<i32>::from_lengths(vec![2, 2, 2]),
            Some(NullBuffer::from(vec![true, false, true])),
        );

        let res = keep_greater_than_two(list).unwrap();
        let actual = res.as_list::<i32>();

        // sublist 0: [1,5] -> [5]
        // sublist 1: null  -> null (empty range, null bit)
        // sublist 2: [3,7] -> [3,7]
        let expected = create_i32_list(
            vec![5, 3, 7],
            OffsetBuffer::<i32>::from_lengths(vec![1, 0, 2]),
            Some(NullBuffer::from(vec![true, false, true])),
        );

        assert_eq!(actual.data_type(), expected.data_type());
        assert_eq!(actual, &expected);
        assert_same_layout::<i32>(actual, &expected);
    }

    #[test]
    fn filter_passing_values_under_null_rows_are_not_kept() {
        let nulls = Some(NullBuffer::from(vec![true, false, true]));
        for (values, threshold, expected_values, expected_lengths) in [
            // Only the elements stored under the NULL row pass, so the result
            // keeps no elements.
            (vec![1, 2, 99, 100, 3], 50, vec![], [0, 0, 0]),
            // Every element passes, but the elements stored under the NULL row
            // must still be dropped rather than returning the input as is.
            (vec![3, 4, 98, 99, 5], 2, vec![3, 4, 5], [2, 0, 1]),
        ] {
            let list = create_i32_list(
                values,
                OffsetBuffer::<i32>::from_lengths([2, 2, 1]),
                nulls.clone(),
            );
            let res = eval_hof_on_i32_list(
                array_filter_higher_order_function(),
                list,
                v().gt(lit(threshold)),
            )
            .unwrap();
            let expected = create_i32_list(
                expected_values,
                OffsetBuffer::<i32>::from_lengths(expected_lengths),
                nulls.clone(),
            );
            assert_eq!(res.as_list::<i32>(), &expected);
            assert_same_layout::<i32>(&res, &expected);
        }
    }

    #[test]
    fn filter_all_filtered_out() {
        let list = create_i32_list(vec![1, 2], OffsetBuffer::<i32>::from_lengths(vec![2]), None);

        let res = keep_greater_than_two(list).unwrap();
        let actual = res.as_list::<i32>();

        let expected =
            create_i32_list(vec![0i32; 0], OffsetBuffer::<i32>::from_lengths(vec![0]), None);

        assert_eq!(actual, &expected);
    }

    #[test]
    fn filter_nothing_filtered_reuses_values() {
        let list = create_i32_list(vec![3, 4, 5], OffsetBuffer::<i32>::from_lengths(vec![3]), None);
        // all elements > 2, so nothing is filtered — values buffer should be reused
        let res = keep_greater_than_two(list.clone()).unwrap();
        assert_reuses_input(res.as_list::<i32>(), &list);
    }

    #[test]
    fn scalar_true_predicate_returns_original_list() {
        let list = create_i32_list(vec![1, 2, 3], OffsetBuffer::<i32>::from_lengths(vec![3]), None);
        // x -> true: every element kept, should return list unchanged
        let res =
            eval_hof_on_i32_list(array_filter_higher_order_function(), list.clone(), lit(true))
                .unwrap();
        assert_reuses_input(res.as_list::<i32>(), &list);
    }

    #[test]
    fn filter_sliced_null_elements_and_rows() {
        // Slice both the element array and the list rows. The visible input is
        // [[NULL, 1, 4, NULL], NULL, [], [NULL, 3, 7]]. The NULL row retains 99,100.
        let values = Int32Array::from(vec![
            Some(-1),
            Some(42),
            None,
            Some(1),
            Some(4),
            None,
            Some(99),
            Some(100),
            None,
            Some(3),
            Some(7),
            Some(88),
        ])
        .slice(1, 11);
        let field =
            Rc::new(Field::new("element", DataType::Int32, true).with_metadata([("key", "value")]));
        let value =
            || Expr::LambdaVariable(LambdaVariable::new("v".into(), Some(Rc::clone(&field))));
        let list = ListArray::new(
            Rc::clone(&field),
            OffsetBuffer::<i32>::from_lengths([1, 4, 2, 0, 3, 1]),
            Rc::new(values),
            Some(NullBuffer::from(vec![true, true, false, true, true, true])),
        )
        .slice(1, 4);

        for large in [false, true] {
            let data_type = if large {
                DataType::LargeList(Rc::clone(&field))
            } else {
                DataType::List(Rc::clone(&field))
            };
            let input = cast(&list, &data_type).unwrap();
            for (predicate, values, lengths) in [
                (value().gt(lit(2i32)), vec![Some(4), Some(3), Some(7)], [1, 0, 0, 2]),
                (value().is_null(), vec![None, None, None], [2, 0, 0, 1]),
                (
                    value().is_null().or(value().gt(lit(2i32))),
                    vec![None, Some(4), None, None, Some(3), Some(7)],
                    [3, 0, 0, 3],
                ),
            ] {
                let result = eval_hof_on_i32_list(
                    array_filter_higher_order_function(),
                    Rc::clone(&input),
                    predicate,
                )
                .unwrap();
                let expected = ListArray::new(
                    Rc::clone(&field),
                    OffsetBuffer::<i32>::from_lengths(lengths),
                    Rc::new(Int32Array::from(values)),
                    list.nulls().cloned(),
                );
                let expected = cast(&expected, &data_type).unwrap();
                assert_eq!(result.as_ref(), expected.as_ref());
                if large {
                    assert_same_layout::<i64>(&result, &expected);
                } else {
                    assert_same_layout::<i32>(&result, &expected);
                }
                result.to_data().validate_full().unwrap();
            }
        }
    }

    #[test]
    fn test_sliced_capacity() -> teseladb_sqlplan::common::Result<()> {
        crate::test_utils::check_sliced_list_behavior(|input| {
            eval_hof_on_i32_list(
                array_filter_higher_order_function(),
                Rc::clone(input),
                Expr::LambdaVariable(LambdaVariable::new(
                    "v".into(),
                    Some(Rc::new(Field::new("v", DataType::Float64, true))),
                ))
                .gt(lit(3.5)),
            )
        })
    }

    #[test]
    fn scalar_false_predicate_returns_empty_sublists() {
        let list =
            create_i32_list(vec![1, 2, 3, 4], OffsetBuffer::<i32>::from_lengths(vec![2, 2]), None);
        // x -> false: every sublist emptied
        let res =
            eval_hof_on_i32_list(array_filter_higher_order_function(), list, lit(false)).unwrap();
        let actual = res.as_list::<i32>();
        let expected =
            create_i32_list(vec![0i32; 0], OffsetBuffer::<i32>::from_lengths(vec![0, 0]), None);
        assert_eq!(actual, &expected);
    }

    #[test]
    fn filter_large_list_parity() {
        let list = create_i32_large_list(
            vec![1, 2, 3, 4, 5],
            OffsetBuffer::<i64>::from_lengths(vec![5]),
            None,
        );
        let res = keep_greater_than_two(list).unwrap();
        let actual = res.as_list::<i64>();
        let expected =
            create_i32_large_list(vec![3, 4, 5], OffsetBuffer::<i64>::from_lengths(vec![3]), None);
        assert_eq!(actual, &expected);
    }

    #[test]
    fn filter_captured_outer_column() {
        let list = create_i32_list(
            vec![1, 50, 4, 50, 7, 50],
            OffsetBuffer::<i32>::from_lengths(vec![2, 2, 2]),
            None,
        );
        let number = Int32Array::from(vec![10, 40, 60]);
        let res = eval_hof_on_i32_list_with_outer(
            array_filter_higher_order_function(),
            list,
            number,
            v().gt(col("number")),
        )
        .unwrap();
        let actual = res.as_list::<i32>();
        let expected =
            create_i32_list(vec![50, 50], OffsetBuffer::<i32>::from_lengths(vec![1, 1, 0]), None);
        assert_eq!(actual, &expected);
    }
}

// The tests of `array_first`, which plan their expressions with the physical planner.

mod array_first {
    use teseladb_columns::{
        array::{Array, AsArray, Int32Array, StringArray},
        buffer::{NullBuffer, OffsetBuffer},
        datatypes::Int32Type,
    };

    use crate::test_utils::{
        create_i32_large_list, create_i32_list, eval_hof_on_i32_list,
        eval_hof_on_i32_list_with_outer, v,
    };
    use teseladb_sqlfn::scalar::nested::array_first::array_first_higher_order_function;
    use teseladb_sqlplan::common::Result;
    use teseladb_sqlplan::expr::{col, lit};

    fn first_greater_than_two(
        list: impl Array + Clone + 'static,
    ) -> Result<teseladb_columns::array::ArrayRef> {
        eval_hof_on_i32_list(array_first_higher_order_function(), list, v().gt(lit(2i32)))
    }

    // predicate: (100 / v) > 5; panics on divide by zero if v == 0 is evaluated
    fn first_where_hundred_div_gt_five(
        list: impl Array + Clone + 'static,
    ) -> Result<teseladb_columns::array::ArrayRef> {
        eval_hof_on_i32_list(
            array_first_higher_order_function(),
            list,
            (lit(100i32) / v()).gt(lit(5i32)),
        )
    }

    #[test]
    fn test_first_basic() -> Result<()> {
        let list =
            create_i32_list(vec![1, 2, 3, 4, 5], OffsetBuffer::<i32>::from_lengths(vec![5]), None);
        let res = first_greater_than_two(list)?;
        assert_eq!(res.as_primitive::<Int32Type>(), &Int32Array::from(vec![Some(3)]));
        Ok(())
    }

    #[test]
    fn test_first_no_match_is_null() -> Result<()> {
        let list = create_i32_list(vec![1, 2], OffsetBuffer::<i32>::from_lengths(vec![2]), None);
        let res = first_greater_than_two(list)?;
        assert_eq!(res.as_primitive::<Int32Type>(), &Int32Array::from(vec![None]));
        Ok(())
    }

    #[test]
    fn test_first_empty_array_is_null() -> Result<()> {
        let list =
            create_i32_list(Vec::<i32>::new(), OffsetBuffer::<i32>::from_lengths(vec![0]), None);
        let res = first_greater_than_two(list)?;
        assert_eq!(res.as_primitive::<Int32Type>(), &Int32Array::from(vec![None]));
        Ok(())
    }

    #[test]
    fn test_first_multiple_sublists() -> Result<()> {
        // [1,5] -> 5, [2,4,3] -> 4, [1,2] -> null
        let list = create_i32_list(
            vec![1, 5, 2, 4, 3, 1, 2],
            OffsetBuffer::<i32>::from_lengths(vec![2, 3, 2]),
            None,
        );
        let res = first_greater_than_two(list)?;
        assert_eq!(
            res.as_primitive::<Int32Type>(),
            &Int32Array::from(vec![Some(5), Some(4), None])
        );
        Ok(())
    }

    #[test]
    fn test_first_null_predicate_element_is_skipped() -> Result<()> {
        // [1, NULL, 4] with v > 2: the NULL element's predicate is null and is
        // skipped, so the first match is 4.
        let list = create_i32_list(
            Int32Array::from(vec![Some(1), None, Some(4)]),
            OffsetBuffer::<i32>::from_lengths(vec![3]),
            None,
        );
        let res = first_greater_than_two(list)?;
        assert_eq!(res.as_primitive::<Int32Type>(), &Int32Array::from(vec![Some(4)]));
        Ok(())
    }

    #[test]
    fn test_first_matched_null_element_is_returned() -> Result<()> {
        // [1, NULL, 3] with `v IS NULL`: the first match is the null element,
        // which is returned as null.
        let list = create_i32_list(
            Int32Array::from(vec![Some(1), None, Some(3)]),
            OffsetBuffer::<i32>::from_lengths(vec![3]),
            None,
        );
        let res = eval_hof_on_i32_list(array_first_higher_order_function(), list, v().is_null())?;
        assert_eq!(res.as_primitive::<Int32Type>(), &Int32Array::from(vec![None]));
        Ok(())
    }

    // The 0 in the null row would divide by zero if the predicate were evaluated
    // on it. The result for the null row must be null.
    #[test]
    fn test_first_does_not_evaluate_predicate_on_null_row_values() -> Result<()> {
        let list = create_i32_list(
            vec![1, 2, 0, 4, 5],
            OffsetBuffer::<i32>::from_lengths(vec![3, 2]),
            Some(NullBuffer::from(vec![false, true])),
        );
        let res = first_where_hundred_div_gt_five(list)?;
        assert_eq!(res.as_primitive::<Int32Type>(), &Int32Array::from(vec![None, Some(4)]));
        Ok(())
    }

    // The 0 before the slice offset would divide by zero if evaluated.
    #[test]
    fn test_first_does_not_evaluate_predicate_on_unreachable_values() -> Result<()> {
        // sublists: [0], [4,5], [50,100]; slice away the first
        let list = create_i32_list(
            vec![0, 4, 5, 50, 100],
            OffsetBuffer::<i32>::from_lengths(vec![1, 2, 2]),
            None,
        )
        .slice(1, 2);
        let res = first_where_hundred_div_gt_five(list)?;
        // [4,5]: 100/4=25>5 -> 4. [50,100]: 2>5 false, 1>5 false -> null
        assert_eq!(res.as_primitive::<Int32Type>(), &Int32Array::from(vec![Some(4), None]));
        Ok(())
    }

    #[test]
    fn test_first_eagerly_evaluates_predicate_after_match() {
        // Although 4 is the first match, the predicate is evaluated for the
        // later 0 in the same sublist and produces a division-by-zero error.
        let list = create_i32_list(vec![4, 0], OffsetBuffer::<i32>::from_lengths(vec![2]), None);

        let err = first_where_hundred_div_gt_five(list).unwrap_err();
        assert!(err.to_string().contains("Divide by zero"), "unexpected error: {err}");
    }

    #[test]
    fn test_first_large_list_parity() -> Result<()> {
        let list = create_i32_large_list(
            vec![1, 2, 3, 4, 5],
            OffsetBuffer::<i64>::from_lengths(vec![5]),
            None,
        );
        let res = first_greater_than_two(list)?;
        assert_eq!(res.as_primitive::<Int32Type>(), &Int32Array::from(vec![Some(3)]));
        Ok(())
    }

    #[test]
    fn test_first_captured_outer_column() -> Result<()> {
        let list = create_i32_list(
            vec![1, 50, 4, 50, 7, 50],
            OffsetBuffer::<i32>::from_lengths(vec![2, 2, 2]),
            None,
        );
        let number = Int32Array::from(vec![10, 40, 60]);
        let res = eval_hof_on_i32_list_with_outer(
            array_first_higher_order_function(),
            list,
            number,
            v().gt(col("number")),
        )?;
        assert_eq!(
            res.as_primitive::<Int32Type>(),
            &Int32Array::from(vec![Some(50), Some(50), None])
        );
        Ok(())
    }

    #[test]
    fn test_first_string_elements() -> Result<()> {
        use std::rc::Rc;
        use teseladb_columns::array::ListArray;
        use teseladb_columns::datatypes::{DataType, Field};
        use teseladb_sqlplan::expr::Expr;
        use teseladb_sqlplan::expr::expr::LambdaVariable;

        // ['a', 'bb', 'ccc'] with v > 'a' -> 'bb' (exercises take on a non-primitive type)
        let values = StringArray::from(vec!["a", "bb", "ccc"]);
        let list = ListArray::new(
            Rc::new(Field::new_list_field(DataType::Utf8, true)),
            OffsetBuffer::<i32>::from_lengths(vec![3]),
            Rc::new(values),
            None,
        );

        let x = Expr::LambdaVariable(LambdaVariable::new(
            "v".to_string(),
            Some(Rc::new(Field::new("v", DataType::Utf8, true))),
        ));
        let body = x.gt(lit("a"));

        let res = eval_hof_on_i32_list(array_first_higher_order_function(), list, body)?;
        assert_eq!(res.as_string::<i32>(), &StringArray::from(vec![Some("bb")]));
        Ok(())
    }
}

// The tests of `array_transform`, which plan their expressions with the physical planner.

mod array_transform {
    use teseladb_columns::{
        array::{Array, AsArray},
        buffer::{NullBuffer, OffsetBuffer},
    };

    use crate::test_utils::{create_i32_list, eval_hof_on_i32_list, v};
    use teseladb_sqlfn::scalar::nested::array_transform::array_transform_higher_order_function;
    use teseladb_sqlplan::expr::lit;

    fn divide_100_by(
        list: impl Array + Clone + 'static,
    ) -> teseladb_sqlplan::common::Result<teseladb_columns::array::ArrayRef> {
        eval_hof_on_i32_list(array_transform_higher_order_function(), list, lit(100i32) / v())
    }

    #[test]
    fn transform_on_sliced_list_should_not_evaluate_on_unreachable_values() {
        let list = create_i32_list(
            vec![
                // Have 0 here so if the expression is called on data that it will fail
                0, 4, 100, 25, 20, 5, 2, 1, 10,
            ],
            OffsetBuffer::<i32>::from_lengths(vec![1, 3, 4, 1]),
            None,
        )
        .slice(1, 3);

        let res = divide_100_by(list).unwrap();

        let actual_list = res.as_list::<i32>();

        let expected_list = create_i32_list(
            vec![25, 1, 4, 5, 20, 50, 100, 10],
            OffsetBuffer::<i32>::from_lengths(vec![3, 4, 1]),
            None,
        );

        assert_eq!(actual_list, &expected_list);
    }

    #[test]
    fn transform_function_should_not_be_evaluated_on_values_underlying_null() {
        let list = create_i32_list(
            // 0 here for one of the values behind null, so if it will be evaluated
            // it will fail due to divide by 0
            vec![100, 20, 10, 0, 1, 2, 0, 1, 50],
            OffsetBuffer::<i32>::from_lengths(vec![3, 4, 2]),
            Some(NullBuffer::from(vec![true, false, true])),
        );

        let res = divide_100_by(list).unwrap();

        let actual_list = res.as_list::<i32>();

        let expected_list = create_i32_list(
            vec![1, 5, 10, 100, 2],
            OffsetBuffer::<i32>::from_lengths(vec![3, 0, 2]),
            Some(NullBuffer::from(vec![true, false, true])),
        );

        assert_eq!(actual_list.data_type(), expected_list.data_type());
        assert_eq!(actual_list, &expected_list);
    }
}
