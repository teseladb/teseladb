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

mod arith {
    use teseladb_columns::array::{
        Array, ArrayRef, BooleanArray, Date32Array, Float64Array, Int32Array, UInt8Array,
    };
    use teseladb_columns::compute::arith::aggregate::{max, min, sum, sum_checked};
    use teseladb_columns::compute::arith::arity::{binary, unary};
    use teseladb_columns::compute::arith::bitwise::bitwise_and;
    use teseladb_columns::compute::arith::boolean::{and, and_kleene, is_null, not, or_kleene};
    use teseladb_columns::compute::arith::numeric::{add, add_wrapping, div, mul, neg, rem, sub};
    use teseladb_columns::compute::arith::temporal::{DatePart, date_part};

    fn integers(array: &ArrayRef) -> Vec<Option<i32>> {
        array.as_any().downcast_ref::<Int32Array>().expect("integers").iter().collect()
    }

    fn flags(array: &BooleanArray) -> Vec<Option<bool>> {
        array.iter().collect()
    }

    #[test]
    fn a_sum_of_two_arrays_is_null_where_either_is() {
        let left = Int32Array::from(vec![Some(1), None, Some(3)]);
        let right = Int32Array::from(vec![10, 20, 30]);

        let total = add(&left, &right).expect("one type");
        let difference = sub(&right, &left).expect("one type");

        assert_eq!(integers(&total), vec![Some(11), None, Some(33)]);
        assert_eq!(integers(&difference), vec![Some(9), None, Some(27)]);
    }

    #[test]
    fn an_overflow_is_an_error_and_wraps_when_asked() {
        let most = Int32Array::from(vec![i32::MAX]);
        let one = Int32Array::from(vec![1]);

        let checked = add(&most, &one);
        let wrapped = add_wrapping(&most, &one).expect("one type");

        assert!(checked.is_err());
        assert_eq!(integers(&wrapped), vec![Some(i32::MIN)]);
    }

    #[test]
    fn a_division_by_zero_is_an_error_for_integers_and_infinite_for_floats() {
        let whole = div(&Int32Array::from(vec![1]), &Int32Array::from(vec![0]));
        let float =
            div(&Float64Array::from(vec![1.0]), &Float64Array::from(vec![0.0])).expect("one type");

        assert!(whole.is_err());
        let float = float.as_any().downcast_ref::<Float64Array>().expect("doubles");
        assert_eq!(float.value(0), f64::INFINITY);
    }

    #[test]
    fn an_array_is_computed_with_one_value_and_with_itself() {
        let values = Int32Array::from(vec![Some(7), None, Some(-9)]);
        let four = Int32Array::new_scalar(4);

        let product = mul(&values, &four).expect("one type");
        let remainder = rem(&values, &four).expect("one type");
        let negated = neg(&values).expect("a signed type");

        assert_eq!(integers(&product), vec![Some(28), None, Some(-36)]);
        assert_eq!(integers(&remainder), vec![Some(3), None, Some(-1)]);
        assert_eq!(integers(&negated), vec![Some(-7), None, Some(9)]);
    }

    #[test]
    fn the_logic_of_three_values_knows_what_a_null_cannot_change() {
        let left = BooleanArray::from(vec![Some(true), Some(false), None, None]);
        let right = BooleanArray::from(vec![None, None, Some(false), Some(true)]);

        let both = and_kleene(&left, &right).expect("one length");
        let either = or_kleene(&left, &right).expect("one length");
        let strict = and(&left, &right).expect("one length");

        assert_eq!(flags(&both), vec![None, Some(false), Some(false), None]);
        assert_eq!(flags(&either), vec![Some(true), None, None, Some(true)]);
        assert_eq!(flags(&strict), vec![None, None, None, None]);
    }

    #[test]
    fn a_negation_keeps_the_nulls_and_a_null_can_be_asked_for() {
        let values = BooleanArray::from(vec![Some(true), None, Some(false)]);

        let negated = not(&values).expect("booleans");
        let missing = is_null(&values).expect("any array");

        assert_eq!(flags(&negated), vec![Some(false), None, Some(true)]);
        assert_eq!(flags(&missing), vec![Some(false), Some(true), Some(false)]);
    }

    #[test]
    fn an_aggregate_skips_the_nulls_and_has_no_value_without_values() {
        let values = Int32Array::from(vec![Some(5), None, Some(-2), Some(9)]);
        let none = Int32Array::from(vec![None, None]);

        assert_eq!((sum(&values), min(&values), max(&values)), (Some(12), Some(-2), Some(9)));
        assert_eq!((sum(&none), min(&none), max(&none)), (None, None, None));
        assert_eq!(sum_checked(&values).expect("no overflow"), Some(12));
        assert!(sum_checked(&Int32Array::from(vec![i32::MAX, 1])).is_err());
    }

    #[test]
    fn a_function_goes_over_the_values_of_one_array_or_of_two() {
        let left = Int32Array::from(vec![Some(1), None, Some(3)]);
        let right = Int32Array::from(vec![Some(10), Some(20), None]);

        let doubled: Int32Array = unary(&left, |value| value * 2);
        let joined: Int32Array = binary(&left, &right, |a, b| a + b).expect("one length");

        assert_eq!(doubled.iter().collect::<Vec<_>>(), vec![Some(2), None, Some(6)]);
        assert_eq!(joined.iter().collect::<Vec<_>>(), vec![Some(11), None, None]);
    }

    #[test]
    fn the_bits_of_two_arrays_are_combined_one_by_one() {
        let left = UInt8Array::from(vec![Some(0b1100), None]);
        let right = UInt8Array::from(vec![Some(0b1010), Some(1)]);

        let common = bitwise_and(&left, &right).expect("one length");

        assert_eq!(common.iter().collect::<Vec<_>>(), vec![Some(0b1000), None]);
    }

    #[test]
    fn a_part_of_a_date_is_read_from_its_days() {
        // 19,782 days after the first of 1970 is the 29th of February of 2024.
        let dates = Date32Array::from(vec![Some(19_782), None]);

        let year = date_part(&dates, DatePart::Year).expect("a date");
        let month = date_part(&dates, DatePart::Month).expect("a date");
        let day = date_part(&dates, DatePart::Day).expect("a date");

        assert_eq!(integers(&year), vec![Some(2024), None]);
        assert_eq!(integers(&month), vec![Some(2), None]);
        assert_eq!(integers(&day), vec![Some(29), None]);
    }
}

mod cast {
    use std::rc::Rc;

    use teseladb_columns::array::types::{Date32Type, Float64Type, Int64Type};
    use teseladb_columns::array::{
        Array, ArrayRef, Date32Array, Decimal128Array, Float64Array, Int32Array, Int64Array,
        RecordBatch, StringArray, TimestampSecondArray,
    };
    use teseladb_columns::compute::cast::display::{ArrayFormatter, FormatOptions};
    use teseladb_columns::compute::cast::parse::{Parser, string_to_timestamp_nanos};
    use teseladb_columns::compute::cast::pretty::pretty_format_batches;
    use teseladb_columns::compute::cast::{CastOptions, can_cast_types, cast, cast_with_options};
    use teseladb_columns::schema::{DataType, Field, Schema, TimeUnit};

    fn texts(array: &ArrayRef) -> Vec<Option<String>> {
        let array = array.as_any().downcast_ref::<StringArray>().expect("texts");
        array.iter().map(|text| text.map(str::to_string)).collect()
    }

    #[test]
    fn numbers_become_the_text_a_person_would_write() {
        let whole: ArrayRef = Rc::new(Int32Array::from(vec![Some(-7), None, Some(120)]));
        let floats: ArrayRef = Rc::new(Float64Array::from(vec![1.0, 0.1, -2.5e-7, f64::INFINITY]));

        let whole = cast(&whole, &DataType::Utf8).expect("a number has a text");
        let floats = cast(&floats, &DataType::Utf8).expect("a number has a text");

        assert_eq!(texts(&whole), vec![Some("-7".to_string()), None, Some("120".to_string())]);
        assert_eq!(
            texts(&floats),
            ["1.0", "0.1", "-2.5e-7", "inf"].map(|text| Some(text.to_string())).to_vec()
        );
    }

    #[test]
    fn a_text_that_is_not_a_number_is_null_or_an_error_as_asked() {
        let written: ArrayRef =
            Rc::new(StringArray::from(vec![Some("42"), Some(" 7"), Some("four"), None]));
        let strict = CastOptions { safe: false, ..CastOptions::default() };

        // The white space around a number is let in.
        let lenient = cast(&written, &DataType::Int64).expect("what is not a number is null");
        let refused = cast_with_options(&written, &DataType::Int64, &strict);

        let lenient = lenient.as_any().downcast_ref::<Int64Array>().expect("whole numbers");
        assert_eq!(lenient.iter().collect::<Vec<_>>(), vec![Some(42), Some(7), None, None]);
        assert!(refused.is_err());
    }

    #[test]
    fn a_number_that_does_not_fit_a_narrower_type_is_null_or_an_error() {
        let wide: ArrayRef = Rc::new(Int64Array::from(vec![1, i64::from(i32::MAX) + 1]));
        let strict = CastOptions { safe: false, ..CastOptions::default() };

        let lenient = cast(&wide, &DataType::Int32).expect("what does not fit is null");

        let lenient = lenient.as_any().downcast_ref::<Int32Array>().expect("whole numbers");
        assert_eq!(lenient.iter().collect::<Vec<_>>(), vec![Some(1), None]);
        assert!(cast_with_options(&wide, &DataType::Int32, &strict).is_err());
    }

    #[test]
    fn a_float_becomes_a_decimal_rounded_to_its_scale() {
        let floats: ArrayRef = Rc::new(Float64Array::from(vec![Some(1.005), Some(-2.5), None]));

        let decimals = cast(&floats, &DataType::Decimal128(10, 2)).expect("the values fit");

        let decimals = decimals.as_any().downcast_ref::<Decimal128Array>().expect("decimals");
        assert_eq!(decimals.iter().collect::<Vec<_>>(), vec![Some(100), Some(-250), None]);
        assert_eq!(decimals.value_as_string(1), "-2.50");
    }

    #[test]
    fn a_date_is_read_from_its_text_and_written_back() {
        let written: ArrayRef =
            Rc::new(StringArray::from(vec![Some("2024-02-29"), Some("2023-02-29"), None]));

        let dates = cast(&written, &DataType::Date32).expect("what is not a date is null");
        let back = cast(&dates, &DataType::Utf8).expect("a date has a text");

        let dates = dates.as_any().downcast_ref::<Date32Array>().expect("dates");
        assert_eq!(dates.iter().collect::<Vec<_>>(), vec![Some(19_782), None, None]);
        assert_eq!(texts(&back), vec![Some("2024-02-29".to_string()), None, None]);
    }

    #[test]
    fn an_instant_is_written_in_its_zone() {
        let instants = TimestampSecondArray::from(vec![1_709_208_000]).with_timezone("+02:00");
        let instants: ArrayRef = Rc::new(instants);

        let written = cast(&instants, &DataType::Utf8).expect("an instant has a text");

        assert_eq!(texts(&written), vec![Some("2024-02-29T14:00:00+02:00".to_string())]);
    }

    #[test]
    fn the_casts_there_are_can_be_asked_for() {
        assert!(can_cast_types(&DataType::Utf8, &DataType::Timestamp(TimeUnit::Nanosecond, None)));
        assert!(can_cast_types(&DataType::Int8, &DataType::Decimal128(5, 1)));
        assert!(!can_cast_types(&DataType::Boolean, &DataType::Date32));
    }

    #[test]
    fn a_value_is_read_from_text_by_the_type_it_is_for() {
        assert_eq!(Int64Type::parse("-12"), Some(-12));
        assert_eq!(Int64Type::parse("12.5"), None);
        assert_eq!(Float64Type::parse("1e3"), Some(1000.0));
        assert_eq!(Date32Type::parse("1970-01-02"), Some(1));
        assert_eq!(
            string_to_timestamp_nanos("1970-01-01T00:00:01.5Z").expect("an instant"),
            1_500_000_000
        );
        assert_eq!(string_to_timestamp_nanos("1970-01-01 01:00:00+01:00").expect("an instant"), 0);
        assert!(string_to_timestamp_nanos("yesterday").is_err());
    }

    #[test]
    fn a_formatter_writes_each_value_and_what_it_was_told_for_a_null() {
        let values = Int32Array::from(vec![Some(5), None]);
        let options = FormatOptions::default().with_null("nothing");

        let formatter = ArrayFormatter::try_new(&values, &options).expect("a number has a text");

        assert_eq!(formatter.value(0).to_string(), "5");
        assert_eq!(formatter.value(1).to_string(), "nothing");
    }

    #[test]
    fn a_batch_is_drawn_as_a_table_of_text() {
        let schema = Rc::new(Schema::new(vec![
            Field::new("id", DataType::Int32, false),
            Field::new("name", DataType::Utf8, true),
        ]));
        let ids: ArrayRef = Rc::new(Int32Array::from(vec![1, 20]));
        let names: ArrayRef = Rc::new(StringArray::from(vec![Some("ada"), None]));
        let batch = RecordBatch::try_new(schema, vec![ids, names]).expect("columns of one length");

        let table = pretty_format_batches(&[batch]).expect("every value has a text").to_string();

        let expected = [
            "+----+------+",
            "| id | name |",
            "+----+------+",
            "| 1  | ada  |",
            "| 20 |      |",
            "+----+------+",
        ];
        assert_eq!(table.lines().collect::<Vec<_>>(), expected);
    }
}

mod string {
    use teseladb_columns::array::{Array, BinaryArray, BooleanArray, Int32Array, StringArray};
    use teseladb_columns::compute::string::concat_elements::concat_elements_utf8;
    use teseladb_columns::compute::string::length::{bit_length, length};
    use teseladb_columns::compute::string::like::{
        contains, ends_with, ilike, like, nlike, starts_with,
    };
    use teseladb_columns::compute::string::substring::{substring, substring_by_char};

    fn flags(array: &BooleanArray) -> Vec<Option<bool>> {
        array.iter().collect()
    }

    fn texts(array: &StringArray) -> Vec<Option<&str>> {
        array.iter().collect()
    }

    #[test]
    fn a_text_is_measured_in_bytes_and_in_bits() {
        let values = StringArray::from(vec![Some("año"), None, Some("")]);

        let bytes = length(&values).expect("texts have a length");
        let bits = bit_length(&values).expect("texts have a length");

        let bytes = bytes.as_any().downcast_ref::<Int32Array>().expect("lengths");
        let bits = bits.as_any().downcast_ref::<Int32Array>().expect("lengths");
        assert_eq!(bytes.iter().collect::<Vec<_>>(), vec![Some(4), None, Some(0)]);
        assert_eq!(bits.iter().collect::<Vec<_>>(), vec![Some(32), None, Some(0)]);
    }

    #[test]
    fn a_piece_of_a_text_is_taken_by_bytes_or_by_characters() {
        let values = StringArray::from(vec![Some("teseladb"), None, Some("añil")]);

        let from_one = substring(&values, 1, Some(3)).expect("the cuts fall between characters");
        let last_three = substring_by_char(&values, -3, None).expect("texts");

        let from_one = from_one.as_any().downcast_ref::<StringArray>().expect("texts");
        assert_eq!(texts(from_one), vec![Some("ese"), None, Some("\u{f1}i")]);
        assert_eq!(texts(&last_three), vec![Some("adb"), None, Some("ñil")]);
        assert!(substring(&values, 2, Some(1)).is_err(), "a cut inside the two bytes of a letter");
    }

    #[test]
    fn two_columns_of_text_are_joined_row_by_row() {
        let left = StringArray::from(vec![Some("a"), None, Some("c")]);
        let right = StringArray::from(vec![Some("1"), Some("2"), None]);

        let joined = concat_elements_utf8(&left, &right).expect("one length");

        assert_eq!(texts(&joined), vec![Some("a1"), None, None]);
        assert!(concat_elements_utf8(&left, &StringArray::from(vec!["x"])).is_err());
    }

    #[test]
    fn a_pattern_matches_with_any_run_and_any_one_character() {
        let values = StringArray::from(vec![
            Some("teseladb"),
            Some("tesela"),
            Some("TESELADB"),
            None,
            Some("te\nseladb"),
        ]);
        let one = |pattern: &str| StringArray::new_scalar(pattern);

        assert_eq!(
            flags(&like(&values, &one("tes%db")).expect("a pattern")),
            vec![Some(true), Some(false), Some(false), None, Some(false)]
        );
        assert_eq!(
            flags(&like(&values, &one("t_s%a__")).expect("a pattern")),
            vec![Some(true), Some(false), Some(false), None, Some(false)]
        );
        // A run takes line ends too, and so does the one character.
        assert_eq!(
            flags(&like(&values, &one("te_s%")).expect("a pattern")),
            vec![Some(false), Some(false), Some(false), None, Some(true)]
        );
        assert_eq!(
            flags(&nlike(&values, &one("tesela")).expect("a pattern")),
            vec![Some(true), Some(false), Some(true), None, Some(true)]
        );
    }

    #[test]
    fn a_pattern_without_regard_to_case_folds_letters_beyond_ascii() {
        let values = StringArray::from(vec![Some("STRASSE"), Some("Ñandú"), Some("ΣΟΦΌΣ"), None]);
        let one = |pattern: &str| StringArray::new_scalar(pattern);

        assert_eq!(
            flags(&ilike(&values, &one("str_sse")).expect("a pattern")),
            vec![Some(true), Some(false), Some(false), None]
        );
        assert_eq!(
            flags(&ilike(&values, &one("ñ%Ú")).expect("a pattern")),
            vec![Some(false), Some(true), Some(false), None]
        );
        // The final sigma is the same letter as the other two.
        assert_eq!(
            flags(&ilike(&values, &one("σ_φός")).expect("a pattern")),
            vec![Some(false), Some(false), Some(true), None]
        );
    }

    #[test]
    fn a_wildcard_after_a_backslash_is_itself() {
        let values = StringArray::from(vec![
            Some("100%"),
            Some("100x"),
            Some("a_b"),
            Some("axb"),
            Some("back\\"),
        ]);
        let one = |pattern: &str| StringArray::new_scalar(pattern);

        assert_eq!(
            flags(&like(&values, &one("1%\\%")).expect("a pattern")),
            vec![Some(true), Some(false), Some(false), Some(false), Some(false)]
        );
        assert_eq!(
            flags(&like(&values, &one("a\\_b")).expect("a pattern")),
            vec![Some(false), Some(false), Some(true), Some(false), Some(false)]
        );
        // A backslash at the end of the pattern is a backslash.
        assert_eq!(
            flags(&like(&values, &one("b_ck\\")).expect("a pattern")),
            vec![Some(false), Some(false), Some(false), Some(false), Some(true)]
        );
    }

    #[test]
    fn a_text_is_looked_for_inside_at_the_start_and_at_the_end() {
        let values = StringArray::from(vec![Some("teseladb"), Some("la tesela"), None, Some("")]);
        let one = |text: &str| StringArray::new_scalar(text);

        assert_eq!(
            flags(&contains(&values, &one("sela")).expect("texts")),
            vec![Some(true), Some(true), None, Some(false)]
        );
        assert_eq!(
            flags(&starts_with(&values, &one("tesela")).expect("texts")),
            vec![Some(true), Some(false), None, Some(false)]
        );
        assert_eq!(
            flags(&ends_with(&values, &one("tesela")).expect("texts")),
            vec![Some(false), Some(true), None, Some(false)]
        );
        assert_eq!(
            flags(&contains(&values, &one("")).expect("texts")),
            vec![Some(true), Some(true), None, Some(true)]
        );
    }

    #[test]
    fn bytes_are_looked_for_as_texts_are_and_have_no_patterns() {
        let values = BinaryArray::from(vec![Some(&b"\x00tesela\xff"[..]), Some(&b"tes"[..]), None]);
        let one = |bytes: &'static [u8]| BinaryArray::new_scalar(bytes);

        assert_eq!(
            flags(&contains(&values, &one(b"la\xff")).expect("bytes")),
            vec![Some(true), Some(false), None]
        );
        assert_eq!(
            flags(&starts_with(&values, &one(b"\x00te")).expect("bytes")),
            vec![Some(true), Some(false), None]
        );
        assert_eq!(
            flags(&ends_with(&values, &one(b"es")).expect("bytes")),
            vec![Some(false), Some(true), None]
        );
        assert!(like(&values, &one(b"%sela_")).is_err(), "a pattern is of texts");
    }
}
