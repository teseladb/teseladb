//! The compute kernels of the columns, seen from outside the crate (025 FR-010, FR-013): what a kernel gives for
//! values, nulls and slices. The tests the original has for each kernel are with its code.

mod cmp {
    use std::cmp::Ordering;

    use teseladb_columns::array::{Int32Array, StringArray};
    use teseladb_columns::compute::cmp::make_comparator;
    use teseladb_columns::schema::SortOptions;

    #[test]
    fn two_arrays_compare_row_by_row_with_nulls_where_the_options_put_them() {
        let left = Int32Array::from(vec![Some(1), None, Some(3)]);
        let right = Int32Array::from(vec![Some(2), Some(0), Some(3)]);

        let nulls_first = make_comparator(&left, &right, SortOptions::default()).expect("one type");
        let nulls_last =
            make_comparator(&left, &right, SortOptions { descending: false, nulls_first: false })
                .expect("one type");

        assert_eq!(nulls_first(0, 0), Ordering::Less);
        assert_eq!(nulls_first(2, 2), Ordering::Equal);
        assert_eq!(nulls_first(1, 1), Ordering::Less);
        assert_eq!(nulls_last(1, 1), Ordering::Greater);
    }

    #[test]
    fn a_descending_comparison_turns_the_order_of_the_values() {
        let texts = StringArray::from(vec!["a", "b"]);

        let descending =
            make_comparator(&texts, &texts, SortOptions { descending: true, nulls_first: true })
                .expect("one type");

        assert_eq!(descending(0, 1), Ordering::Greater);
        assert_eq!(descending(1, 1), Ordering::Equal);
    }

    #[test]
    fn arrays_of_two_types_have_no_comparison() {
        let numbers = Int32Array::from(vec![1]);
        let texts = StringArray::from(vec!["a"]);

        let refused = make_comparator(&numbers, &texts, SortOptions::default());

        assert!(refused.is_err());
    }
}

mod select {
    use std::rc::Rc;

    use teseladb_columns::array::types::Int32Type;
    use teseladb_columns::array::{
        Array, ArrayRef, BooleanArray, DictionaryArray, Int32Array, ListArray, RecordBatch,
        StringArray, UInt32Array,
    };
    use teseladb_columns::compute::select::concat::{concat, concat_batches};
    use teseladb_columns::compute::select::filter::{filter, filter_record_batch};
    use teseladb_columns::compute::select::interleave::interleave;
    use teseladb_columns::compute::select::nullif::nullif;
    use teseladb_columns::compute::select::take::{TakeOptions, take};
    use teseladb_columns::compute::select::zip::zip;
    use teseladb_columns::schema::{DataType, Field, Schema};

    fn integers(array: &ArrayRef) -> Vec<Option<i32>> {
        array.as_any().downcast_ref::<Int32Array>().expect("integers").iter().collect()
    }

    #[test]
    fn a_filter_keeps_the_rows_its_mask_says_and_no_row_of_a_null() {
        let values = Int32Array::from(vec![Some(1), None, Some(3), Some(4)]);
        let mask = BooleanArray::from(vec![Some(true), Some(true), None, Some(false)]);

        let kept = filter(&values, &mask).expect("one length");

        assert_eq!(integers(&kept), vec![Some(1), None]);
    }

    #[test]
    fn a_filter_of_a_slice_reads_the_slice() {
        let values = Int32Array::from(vec![10, 20, 30, 40, 50]).slice(1, 3);
        let mask = BooleanArray::from(vec![true, false, true]);

        let kept = filter(&values, &mask).expect("one length");

        assert_eq!(integers(&kept), vec![Some(20), Some(40)]);
    }

    #[test]
    fn a_filter_of_a_batch_filters_each_column() {
        let schema = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int32, false),
            Field::new("t", DataType::Utf8, true),
        ]));
        let batch = RecordBatch::try_new(
            schema,
            vec![
                Rc::new(Int32Array::from(vec![1, 2, 3])),
                Rc::new(StringArray::from(vec![Some("a"), None, Some("c")])),
            ],
        )
        .expect("two columns of three rows");
        let mask = BooleanArray::from(vec![false, true, true]);

        let kept = filter_record_batch(&batch, &mask).expect("one length");

        assert_eq!(kept.num_rows(), 2);
        assert_eq!(integers(kept.column(0)), vec![Some(2), Some(3)]);
        let texts = kept.column(1).as_any().downcast_ref::<StringArray>().expect("texts");
        assert_eq!(texts.iter().collect::<Vec<_>>(), vec![None, Some("c")]);
    }

    #[test]
    fn a_take_picks_by_index_and_gives_a_null_for_a_null_index() {
        let values = StringArray::from(vec![Some("a"), None, Some("c")]);
        let indices = UInt32Array::from(vec![Some(2), None, Some(1), Some(0), Some(2)]);

        let taken = take(&values, &indices, None).expect("indices within the array");

        let texts = taken.as_any().downcast_ref::<StringArray>().expect("texts");
        assert_eq!(
            texts.iter().collect::<Vec<_>>(),
            vec![Some("c"), None, None, Some("a"), Some("c")]
        );
    }

    #[test]
    fn a_take_of_a_list_takes_its_items_with_it() {
        let lists = ListArray::from_iter_primitive::<Int32Type, _, _>([
            Some(vec![Some(1), Some(2)]),
            None,
            Some(vec![Some(3)]),
        ]);
        let indices = UInt32Array::from(vec![2, 0]);

        let taken = take(&lists, &indices, None).expect("indices within the array");

        let taken = taken.as_any().downcast_ref::<ListArray>().expect("lists");
        assert_eq!(integers(&taken.value(0)), vec![Some(3)]);
        assert_eq!(integers(&taken.value(1)), vec![Some(1), Some(2)]);
    }

    #[test]
    fn an_index_past_the_end_is_refused_when_the_take_checks() {
        let values = Int32Array::from(vec![1, 2]);
        let indices = UInt32Array::from(vec![5]);

        let refused = take(&values, &indices, Some(TakeOptions { check_bounds: true }));

        assert!(refused.is_err());
    }

    #[test]
    fn arrays_of_one_type_join_end_to_end_and_of_two_do_not() {
        let first = Int32Array::from(vec![Some(1), None]);
        let second = Int32Array::from(vec![3, 4]).slice(0, 1);
        let texts = StringArray::from(vec!["a"]);

        let joined = concat(&[&first, &second]).expect("one type");
        let refused = concat(&[&first as &dyn Array, &texts]);

        assert_eq!(integers(&joined), vec![Some(1), None, Some(3)]);
        assert!(refused.is_err());
    }

    #[test]
    fn dictionaries_join_into_one_that_gives_the_values_of_both() {
        let first: DictionaryArray<Int32Type> = vec!["a", "b", "a"].into_iter().collect();
        let second: DictionaryArray<Int32Type> = vec!["b", "c"].into_iter().collect();

        let joined = concat(&[&first, &second]).expect("one type");

        let joined =
            joined.as_any().downcast_ref::<DictionaryArray<Int32Type>>().expect("a dictionary");
        let texts = joined.downcast_dict::<StringArray>().expect("texts");
        assert_eq!(
            texts.into_iter().collect::<Vec<_>>(),
            vec![Some("a"), Some("b"), Some("a"), Some("b"), Some("c")]
        );
    }

    #[test]
    fn batches_of_one_schema_join_into_one_batch() {
        let schema = Rc::new(Schema::new(vec![Field::new("n", DataType::Int32, false)]));
        let batch = |values: Vec<i32>| {
            RecordBatch::try_new(Rc::clone(&schema), vec![Rc::new(Int32Array::from(values))])
                .expect("one column")
        };

        let joined = concat_batches(&schema, [&batch(vec![1, 2]), &batch(vec![]), &batch(vec![3])])
            .expect("one schema");

        assert_eq!(integers(joined.column(0)), vec![Some(1), Some(2), Some(3)]);
    }

    #[test]
    fn an_interleave_takes_each_row_from_the_array_and_the_place_it_is_told() {
        let first = Int32Array::from(vec![Some(1), None]);
        let second = Int32Array::from(vec![10, 20, 30]);

        let mixed =
            interleave(&[&first, &second], &[(1, 2), (0, 1), (0, 0), (1, 0)]).expect("one type");

        assert_eq!(integers(&mixed), vec![Some(30), None, Some(1), Some(10)]);
    }

    #[test]
    fn a_zip_takes_from_the_first_where_the_mask_is_true_and_from_the_second_elsewhere() {
        let mask = BooleanArray::from(vec![Some(true), Some(false), None]);
        let first = Int32Array::from(vec![1, 2, 3]);
        let second = Int32Array::from(vec![Some(10), None, Some(30)]);

        let chosen = zip(&mask, &first, &second).expect("one type and one length");

        assert_eq!(integers(&chosen), vec![Some(1), None, Some(30)]);
    }

    #[test]
    fn a_nullif_makes_null_the_rows_its_mask_marks() {
        let values = Int32Array::from(vec![Some(1), Some(2), None, Some(4)]);
        let mask = BooleanArray::from(vec![Some(true), Some(false), Some(true), None]);

        let result = nullif(&values, &mask).expect("one length");

        assert_eq!(integers(&result), vec![None, Some(2), None, Some(4)]);
    }
}

mod ord {
    use std::rc::Rc;

    use teseladb_columns::array::{Array, ArrayRef, BooleanArray, Int32Array, StringArray};
    use teseladb_columns::compute::ord::cmp::{distinct, eq, lt};
    use teseladb_columns::compute::ord::partition::partition;
    use teseladb_columns::compute::ord::rank::rank;
    use teseladb_columns::compute::ord::sort::{SortColumn, lexsort, sort, sort_to_indices};
    use teseladb_columns::schema::SortOptions;

    fn integers(array: &ArrayRef) -> Vec<Option<i32>> {
        array.as_any().downcast_ref::<Int32Array>().expect("integers").iter().collect()
    }

    fn flags(array: &BooleanArray) -> Vec<Option<bool>> {
        array.iter().collect()
    }

    #[test]
    fn a_sort_puts_the_nulls_where_the_options_say() {
        let values = Int32Array::from(vec![Some(3), None, Some(1), Some(2)]);

        let ascending = sort(&values, None).expect("a type with an order");
        let descending = sort(&values, Some(SortOptions { descending: true, nulls_first: false }))
            .expect("a type with an order");

        assert_eq!(integers(&ascending), vec![None, Some(1), Some(2), Some(3)]);
        assert_eq!(integers(&descending), vec![Some(3), Some(2), Some(1), None]);
    }

    #[test]
    fn the_indices_of_a_sort_with_a_limit_are_the_first_of_the_order() {
        let texts = StringArray::from(vec!["b", "c", "a"]);

        let indices = sort_to_indices(&texts, None, Some(2)).expect("a type with an order");

        assert_eq!(indices.values(), &[2, 0]);
    }

    #[test]
    fn a_sort_by_two_columns_breaks_the_ties_of_the_first_with_the_second() {
        let numbers: ArrayRef = Rc::new(Int32Array::from(vec![1, 2, 1, 2]));
        let texts: ArrayRef = Rc::new(StringArray::from(vec!["b", "a", "a", "b"]));
        let columns = [
            SortColumn { values: numbers, options: None },
            SortColumn {
                values: texts,
                options: Some(SortOptions { descending: true, nulls_first: true }),
            },
        ];

        let sorted = lexsort(&columns, None).expect("columns of one length");

        assert_eq!(integers(&sorted[0]), vec![Some(1), Some(1), Some(2), Some(2)]);
        let texts = sorted[1].as_any().downcast_ref::<StringArray>().expect("texts");
        assert_eq!(
            texts.iter().collect::<Vec<_>>(),
            vec![Some("b"), Some("a"), Some("b"), Some("a")]
        );
    }

    #[test]
    fn a_comparison_gives_a_null_where_either_side_is_null() {
        let left = Int32Array::from(vec![Some(1), None, Some(3)]);
        let right = Int32Array::from(vec![Some(1), Some(2), Some(4)]);

        let equal = eq(&left, &right).expect("one type");
        let less = lt(&left, &right).expect("one type");

        assert_eq!(flags(&equal), vec![Some(true), None, Some(false)]);
        assert_eq!(flags(&less), vec![Some(false), None, Some(true)]);
    }

    #[test]
    fn an_array_compares_with_one_value() {
        let values = Int32Array::from(vec![1, 2, 3]);
        let two = Int32Array::new_scalar(2);

        let less = lt(&values, &two).expect("one type");

        assert_eq!(flags(&less), vec![Some(true), Some(false), Some(false)]);
    }

    #[test]
    fn two_nulls_are_not_distinct_and_a_null_is_distinct_from_a_value() {
        let left = Int32Array::from(vec![Some(1), None, None]);
        let right = Int32Array::from(vec![Some(1), None, Some(2)]);

        let differ = distinct(&left, &right).expect("one type");

        assert_eq!(flags(&differ), vec![Some(false), Some(false), Some(true)]);
    }

    #[test]
    fn a_partition_gives_the_runs_of_equal_rows() {
        let column: ArrayRef = Rc::new(Int32Array::from(vec![1, 1, 2, 3, 3, 3]));

        let ranges = partition(&[column]).expect("a type that compares").ranges();

        assert_eq!(ranges, vec![0..2, 2..3, 3..6]);
    }

    #[test]
    fn equal_values_take_the_last_of_their_places() {
        let values = Int32Array::from(vec![30, 10, 30, 20]);

        let places = rank(&values, None).expect("a type with an order");

        assert_eq!(places, vec![4, 1, 4, 2]);
    }
}
