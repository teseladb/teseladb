//! `string_to_array`, `array_to_string`, `array_position`, `array_positions`, `range` and `generate_series` over the
//! paths their arguments choose.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, Int64Array, ListArray};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::datatypes::{DataType, Field, Int64Type, IntervalMonthDayNano};
use teseladb_sqlfn::scalar::nested::concat::{ArrayConcat, array_concat_inner};
use teseladb_sqlfn::scalar::nested::extract::{array_element_udf, array_slice_udf};
use teseladb_sqlfn::scalar::nested::map::{map, map_udf};
use teseladb_sqlfn::scalar::nested::position::{array_position_udf, array_positions_udf};
use teseladb_sqlfn::scalar::nested::range::{gen_series_udf, range_udf};
use teseladb_sqlfn::scalar::nested::set_ops::{array_intersect_udf, array_union_udf};
use teseladb_sqlfn::scalar::nested::string::{array_to_string_udf, string_to_array_udf};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDFImpl};

use crate::{TEXT_KINDS, assert_error, call, invoke, rows, scalar, texts};

/// The rows of a column of lists, a null list being `None`.
fn list_rows(array: &ArrayRef) -> Vec<Option<Vec<ScalarValue>>> {
    let lists = array.as_list::<i32>();
    (0..lists.len()).map(|row| lists.is_valid(row).then(|| rows(&lists.value(row)))).collect()
}

fn column(array: ArrayRef) -> ColumnarValue {
    ColumnarValue::Array(array)
}

fn text(value: Option<&str>) -> ScalarValue {
    ScalarValue::Utf8(value.map(str::to_string))
}

fn int(value: i64) -> ScalarValue {
    ScalarValue::Int64(Some(value))
}

fn int_lists(values: Vec<Option<Vec<Option<i64>>>>) -> ArrayRef {
    Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(values))
}

fn positions(values: &[Option<u64>]) -> Vec<ScalarValue> {
    values.iter().map(|value| ScalarValue::UInt64(*value)).collect()
}

#[test]
fn replacing_with_values_for_each_row_replaces_the_first_some_or_all() -> Result<()> {
    use teseladb_sqlfn::scalar::nested::replace::{
        array_replace_all_udf, array_replace_n_udf, array_replace_udf,
    };
    let lists = || column(int_lists(vec![ints(&[1, 2, 1]), ints(&[3, 1]), None]));
    let from = || column(Rc::new(Int64Array::from(vec![1, 3, 9])));
    let to = || column(Rc::new(Int64Array::from(vec![7, 8, 9])));
    let list = |values: &[i64]| Some(values.iter().map(|v| int(*v)).collect::<Vec<_>>());
    let first = call(&array_replace_udf(), vec![lists(), from(), to()], 3)?;
    assert_eq!(list_rows(&first), vec![list(&[7, 2, 1]), list(&[8, 1]), None]);
    let max = column(Rc::new(Int64Array::from(vec![2, 1, 1])));
    let some = call(&array_replace_n_udf(), vec![lists(), from(), to(), max], 3)?;
    assert_eq!(list_rows(&some), vec![list(&[7, 2, 7]), list(&[8, 1]), None]);
    let all = call(&array_replace_all_udf(), vec![lists(), from(), to()], 3)?;
    assert_eq!(list_rows(&all), vec![list(&[7, 2, 7]), list(&[8, 1]), None]);
    Ok(())
}

#[test]
fn string_to_array_with_constant_arguments_splits_by_nothing_or_by_each_character() -> Result<()> {
    let split = string_to_array_udf();
    for kind in &TEXT_KINDS {
        let strings =
            column(ScalarValue::iter_to_array(texts(kind, &[Some("ab"), None, Some("")]))?);
        // An empty delimiter keeps each text whole; the part equal to the null text becomes a null.
        let found = call(
            &split,
            vec![strings.clone(), scalar(text(Some(""))), scalar(text(Some("ab")))],
            3,
        )?;
        assert_eq!(
            list_rows(&found),
            vec![Some(texts(kind, &[None])), None, Some(vec![])],
            "empty delimiter {kind}"
        );
        // A null delimiter splits each character apart.
        let found = call(&split, vec![strings, scalar(text(None)), scalar(text(Some("b")))], 3)?;
        assert_eq!(
            list_rows(&found),
            vec![Some(texts(kind, &[Some("a"), None])), None, Some(vec![])],
            "null delimiter {kind}"
        );
    }
    Ok(())
}

#[test]
fn string_to_array_refuses_a_delimiter_or_a_null_text_that_is_not_text() {
    let split = string_to_array_udf();
    let strings = || column(Rc::new(teseladb_columns::array::StringArray::from(vec!["a,b"])));
    assert_error(
        invoke(&split, vec![strings(), scalar(int(1))], 1),
        "unsupported type for string_to_array delimiter",
    );
    assert_error(
        invoke(&split, vec![strings(), scalar(text(Some(","))), scalar(int(1))], 1),
        "unsupported type for string_to_array null_str",
    );
}

#[test]
fn string_to_array_with_a_delimiter_for_each_row_splits_each_row_by_its_own() -> Result<()> {
    let split = string_to_array_udf();
    for kind in &TEXT_KINDS {
        let strings = ScalarValue::iter_to_array(texts(
            kind,
            &[Some("a,b"), Some(""), Some("xy"), None, Some(""), Some("pq")],
        ))?;
        let delimiters = ScalarValue::iter_to_array(texts(
            kind,
            &[Some(","), Some(","), Some(""), Some(","), Some(""), None],
        ))?;
        let null_texts = ScalarValue::iter_to_array(texts(
            kind,
            &[Some("b"), None, Some("xy"), None, None, None],
        ))?;
        let found = call(&split, vec![column(strings), column(delimiters), column(null_texts)], 6)?;
        assert_eq!(
            list_rows(&found),
            vec![
                Some(texts(kind, &[Some("a"), None])),
                Some(vec![]),
                Some(texts(kind, &[None])),
                None,
                Some(vec![]),
                Some(texts(kind, &[Some("p"), Some("q")])),
            ],
            "{kind}"
        );
    }
    // A constant delimiter with a null text for each row also splits row by row.
    let strings = column(Rc::new(teseladb_columns::array::StringArray::from(vec!["a,b"])));
    let null_texts = column(Rc::new(teseladb_columns::array::StringArray::from(vec!["a"])));
    let found = call(&split, vec![strings, scalar(text(Some(","))), null_texts], 1)?;
    assert_eq!(list_rows(&found), vec![Some(vec![text(None), text(Some("b"))])]);
    Ok(())
}

#[test]
fn array_to_string_writes_booleans_and_refuses_a_wrong_count_of_arguments() -> Result<()> {
    let join = array_to_string_udf();
    let booleans = ScalarValue::List(ScalarValue::new_list(
        &[
            ScalarValue::Boolean(Some(true)),
            ScalarValue::Boolean(None),
            ScalarValue::Boolean(Some(false)),
        ],
        &DataType::Boolean,
        true,
    ));
    let found = call(
        &join,
        vec![scalar(booleans.clone()), scalar(text(Some("-"))), scalar(text(Some("N")))],
        1,
    )?;
    assert_eq!(rows(&found), vec![text(Some("true-N-false"))]);
    let found = call(&join, vec![scalar(booleans.clone()), scalar(text(Some("-")))], 1)?;
    assert_eq!(rows(&found), vec![text(Some("true-false"))]);

    assert_error(
        invoke(&join, vec![scalar(booleans.clone())], 1),
        "array_to_string expects two or three arguments",
    );
    let four = vec![
        scalar(booleans),
        scalar(text(Some("-"))),
        scalar(text(Some("N"))),
        scalar(text(Some("M"))),
    ];
    assert_error(invoke(&join, four, 1), "array_to_string expects two or three arguments");
    Ok(())
}

#[test]
fn array_position_with_a_constant_needle_starts_each_row_where_asked() -> Result<()> {
    let position = array_position_udf();
    let haystack = int_lists(vec![
        Some(vec![Some(1), Some(2), Some(1)]),
        Some(vec![Some(1), Some(2), Some(1)]),
    ]);
    let starts = column(Rc::new(Int64Array::from(vec![2, 1])));
    let found = call(&position, vec![column(Rc::clone(&haystack)), scalar(int(1)), starts], 2)?;
    assert_eq!(rows(&found), positions(&[Some(3), Some(1)]));

    // A start before the first element or past the end is refused.
    for (start, message) in [(0, "start_from out of bounds: 0"), (5, "start_from out of bounds: 5")]
    {
        assert_error(
            call(
                &position,
                vec![column(Rc::clone(&haystack)), scalar(int(1)), scalar(int(start))],
                2,
            ),
            message,
        );
    }
    Ok(())
}

#[test]
fn array_position_and_positions_skip_the_elements_of_a_null_list() -> Result<()> {
    let field = Rc::new(Field::new_list_field(DataType::Int64, true));
    let values: ArrayRef = Rc::new(Int64Array::from(vec![7, 7]));
    let haystack: ArrayRef = Rc::new(ListArray::new(
        field,
        OffsetBuffer::new(vec![0_i32, 1, 2].into()),
        values,
        Some(NullBuffer::from(vec![false, true])),
    ));
    let found = call(&array_position_udf(), vec![column(Rc::clone(&haystack)), scalar(int(7))], 2)?;
    assert_eq!(rows(&found), positions(&[None, Some(1)]));
    let found = call(&array_positions_udf(), vec![column(haystack), scalar(int(7))], 2)?;
    assert_eq!(list_rows(&found), vec![None, Some(positions(&[Some(1)]))]);
    Ok(())
}

#[test]
fn array_position_and_positions_of_no_rows_give_no_rows() -> Result<()> {
    let empty = int_lists(vec![]);
    let found = call(&array_position_udf(), vec![column(Rc::clone(&empty)), scalar(int(1))], 0)?;
    assert_eq!(found.len(), 0);
    let found = call(&array_positions_udf(), vec![column(empty), scalar(int(1))], 0)?;
    assert_eq!(list_rows(&found), vec![]);
    Ok(())
}

#[test]
fn array_position_and_positions_with_a_needle_for_each_row() -> Result<()> {
    let haystack = int_lists(vec![None, Some(vec![Some(1), Some(2)])]);
    let needles = || column(Rc::new(Int64Array::from(vec![1, 2])));
    let found = call(&array_position_udf(), vec![column(Rc::clone(&haystack)), needles()], 2)?;
    assert_eq!(rows(&found), positions(&[None, Some(2)]));
    let found = call(&array_positions_udf(), vec![column(haystack), needles()], 2)?;
    assert_eq!(list_rows(&found), vec![None, Some(positions(&[Some(2)]))]);

    // A start before the first element or past the end is refused here too.
    let haystack = int_lists(vec![Some(vec![Some(1), Some(2)])]);
    for (start, message) in [(0, "start_from out of bounds: 0"), (4, "start_from out of bounds: 4")]
    {
        let found = call(
            &array_position_udf(),
            vec![
                column(Rc::clone(&haystack)),
                column(Rc::new(Int64Array::from(vec![2]))),
                column(Rc::new(Int64Array::from(vec![start]))),
            ],
            1,
        );
        assert_error(found, message);
    }
    Ok(())
}

#[test]
fn array_position_and_positions_refuse_a_needle_of_another_type() {
    let haystack = || column(int_lists(vec![Some(vec![Some(1)])]));
    assert_error(
        call(&array_position_udf(), vec![haystack(), scalar(text(Some("1")))], 1),
        "array_position received incompatible types",
    );
    let nulls = column(Rc::new(teseladb_columns::array::NullArray::new(1)));
    assert_error(
        call(&array_positions_udf(), vec![haystack(), nulls], 1),
        "compare_element_to_list received incompatible types",
    );
}

#[test]
fn array_positions_finds_large_lists_inside_a_list() -> Result<()> {
    let large = |values: &[i64]| {
        let values: Vec<ScalarValue> = values.iter().map(|v| int(*v)).collect();
        ScalarValue::LargeList(ScalarValue::new_large_list(&values, &DataType::Int64))
    };
    let item = large(&[]).data_type();
    let haystack =
        ScalarValue::List(ScalarValue::new_list(&[large(&[1, 2]), large(&[3])], &item, true));
    let found = call(
        &array_positions_udf(),
        vec![column(haystack.to_array()?), column(large(&[3]).to_array()?)],
        1,
    )?;
    assert_eq!(list_rows(&found), vec![Some(positions(&[Some(2)]))]);
    Ok(())
}

#[test]
fn array_position_takes_two_or_three_arguments() {
    let position = array_position_udf();
    let haystack = || column(int_lists(vec![Some(vec![Some(1)])]));
    assert_error(
        invoke(&position, vec![haystack()], 1),
        "array_position expects two or three arguments",
    );
    let four = vec![haystack(), scalar(int(1)), scalar(int(1)), scalar(int(1))];
    assert_error(invoke(&position, four, 1), "array_position expects two or three arguments");
}

const DAY_NANOS: i64 = 86_400_000_000_000;
/// The day numbers of the first and the last date there are.
const FIRST_DAY: i32 = -96_465_292;
const LAST_DAY: i32 = 95_026_236;

fn days(count: i32) -> ScalarValue {
    ScalarValue::IntervalMonthDayNano(Some(IntervalMonthDayNano::new(0, count, 0)))
}

fn instant(nanos: i64) -> ScalarValue {
    ScalarValue::TimestampNanosecond(Some(nanos), None)
}

fn instants(values: &[i64]) -> Vec<ScalarValue> {
    values.iter().map(|value| instant(*value)).collect()
}

#[test]
fn a_range_of_timestamps_goes_up_or_down_by_whole_days() -> Result<()> {
    let range = range_udf();
    let found =
        call(&range, vec![scalar(instant(0)), scalar(instant(3 * DAY_NANOS)), scalar(days(1))], 1)?;
    assert_eq!(list_rows(&found), vec![Some(instants(&[0, DAY_NANOS, 2 * DAY_NANOS]))]);
    let found = call(
        &range,
        vec![scalar(instant(3 * DAY_NANOS)), scalar(instant(0)), scalar(days(-1))],
        1,
    )?;
    assert_eq!(list_rows(&found), vec![Some(instants(&[3 * DAY_NANOS, 2 * DAY_NANOS, DAY_NANOS]))]);
    Ok(())
}

#[test]
fn a_range_of_timestamps_is_null_where_its_step_is_null_and_ends_where_time_does() -> Result<()> {
    let starts = column(ScalarValue::iter_to_array(instants(&[0, 0]))?);
    let stops = column(ScalarValue::iter_to_array(instants(&[DAY_NANOS, DAY_NANOS]))?);
    let steps =
        column(ScalarValue::iter_to_array([days(1), ScalarValue::IntervalMonthDayNano(None)])?);
    let found = call(&range_udf(), vec![starts, stops, steps], 2)?;
    assert_eq!(list_rows(&found), vec![Some(instants(&[0])), None]);

    // A step past the last instant there is ends the series before it.
    let found = call(
        &gen_series_udf(),
        vec![scalar(instant(i64::MAX - 1)), scalar(instant(i64::MAX)), scalar(days(1))],
        1,
    )?;
    assert_eq!(list_rows(&found), vec![Some(vec![])]);
    Ok(())
}

#[test]
fn a_range_of_timestamps_refuses_a_zone_it_does_not_know() {
    let zoned =
        |nanos| ScalarValue::TimestampNanosecond(Some(nanos), Some(Rc::from("Nowhere/Zone")));
    let found =
        invoke(&range_udf(), vec![scalar(zoned(0)), scalar(zoned(DAY_NANOS)), scalar(days(1))], 1);
    assert_error(found, "failed to parse timezone Nowhere/Zone");
}

#[test]
fn a_range_of_dates_refuses_a_stop_that_cannot_step_back() {
    let range = range_udf();
    let unknown = invoke(
        &range,
        vec![
            scalar(ScalarValue::Date32(Some(0))),
            scalar(ScalarValue::Date32(Some(i32::MIN))),
            scalar(days(1)),
        ],
        1,
    );
    assert_error(unknown, "-2147483648 (unknown date)");
    let first = invoke(
        &range,
        vec![
            scalar(ScalarValue::Date32(Some(0))),
            scalar(ScalarValue::Date32(Some(FIRST_DAY))),
            scalar(days(1)),
        ],
        1,
    );
    let message = first.expect_err("the day before the first date").to_string();
    assert!(message.contains("-96465292 ("), "{message}");
    assert!(message.contains("overflows"), "{message}");
    assert!(!message.contains("unknown date"), "{message}");
}

#[test]
fn a_series_of_dates_ends_at_the_last_date_there_is() -> Result<()> {
    let found = call(
        &gen_series_udf(),
        vec![
            scalar(ScalarValue::Date32(Some(LAST_DAY))),
            scalar(ScalarValue::Date32(Some(LAST_DAY))),
            scalar(days(1)),
        ],
        1,
    )?;
    assert_eq!(list_rows(&found), vec![Some(vec![ScalarValue::Date32(Some(LAST_DAY))])]);
    Ok(())
}

fn list_of(values: &[ScalarValue], kind: &DataType) -> ColumnarValue {
    scalar(ScalarValue::List(ScalarValue::new_list(values, kind, true)))
}

#[test]
fn a_constant_map_refuses_null_and_repeated_keys() {
    let map = map_udf();
    let values = || list_of(&[int(10), int(20)], &DataType::Int64);
    let null_key = list_of(&[int(1), ScalarValue::Int64(None)], &DataType::Int64);
    assert_error(invoke(&map, vec![null_key, values()], 1), "map key cannot be null");
    let repeated = list_of(&[int(1), int(1)], &DataType::Int64);
    assert_error(
        invoke(&map, vec![repeated, values()], 1),
        "map key must be unique, duplicate key found: 1",
    );
    let null_bytes = list_of(
        &[ScalarValue::Binary(Some(b"a".to_vec())), ScalarValue::Binary(None)],
        &DataType::Binary,
    );
    assert_error(invoke(&map, vec![null_bytes, values()], 1), "map key cannot be null");
}

#[test]
fn a_map_of_columns_keeps_null_rows_and_needs_values_for_each_row() -> Result<()> {
    let map = map_udf();
    let nulls = || int_lists(vec![None, None]);
    let found = call(&map, vec![column(nulls()), column(nulls())], 2)?;
    assert_eq!(found.len(), 2);
    assert_eq!(found.null_count(), 2);

    let keys = int_lists(vec![Some(vec![Some(1)]), Some(vec![Some(2)])]);
    let values = int_lists(vec![Some(vec![Some(10)]), None]);
    assert_error(
        call(&map, vec![column(keys), column(values)], 2),
        "map requires key and value lists to have the same length",
    );
    Ok(())
}

#[test]
fn the_map_expression_calls_the_map_function() {
    use teseladb_sqlplan::expr::Expr;
    let built = map(vec![Expr::Literal(int(1), None)], vec![Expr::Literal(int(2), None)]);
    let Expr::ScalarFunction(function) = built else { panic!("a call of a function") };
    assert_eq!(function.name(), "map");
    assert_eq!(function.args.len(), 2);
}

const PAST_32_BITS: i64 = 3_000_000_000;

fn indexes(values: &[i64]) -> ColumnarValue {
    column(Rc::new(Int64Array::from(values.to_vec())))
}

#[test]
fn array_element_refuses_an_index_past_the_offsets_of_a_list() {
    let lists = column(int_lists(vec![Some(vec![Some(1), Some(2)])]));
    assert_error(
        call(&array_element_udf(), vec![lists, indexes(&[PAST_32_BITS])], 1),
        "array_element got invalid index: 3000000000",
    );
}

#[test]
fn array_slice_refuses_indexes_and_strides_past_the_offsets_of_a_list() {
    let slice = array_slice_udf();
    let lists = || column(int_lists(vec![Some(vec![Some(1), Some(2)])]));
    assert_error(
        invoke(&slice, vec![lists(), indexes(&[1])], 1),
        "array_slice needs three or four arguments",
    );
    for (from, to) in [(PAST_32_BITS, 2), (-PAST_32_BITS, 2), (1, PAST_32_BITS), (1, -PAST_32_BITS)]
    {
        let found = call(&slice, vec![lists(), indexes(&[from]), indexes(&[to])], 1);
        assert_error(found, "array_slice got invalid index");
    }
    let found =
        call(&slice, vec![lists(), indexes(&[1]), indexes(&[2]), indexes(&[PAST_32_BITS])], 1);
    assert_error(found, "array_slice got invalid stride: 3000000000");
}

fn list_type(item: DataType) -> DataType {
    DataType::new_list(item, true)
}

fn one_field_struct() -> DataType {
    DataType::Struct(vec![Field::new("a", DataType::Utf8, true)].into())
}

#[test]
fn array_concat_needs_an_argument_and_types_it_can_unify() -> Result<()> {
    assert_error(array_concat_inner(&[]), "array_concat expects at least one argument");
    let concat = ArrayConcat::new();
    // A null argument takes the type of the result.
    let numbers = list_type(DataType::Int64);
    assert_eq!(
        concat.coerce_types(&[DataType::Null, numbers.clone()])?,
        vec![numbers.clone(), numbers.clone()]
    );
    let refused = [
        vec![numbers.clone(), list_type(one_field_struct())],
        vec![list_type(numbers.clone()), list_type(list_type(one_field_struct()))],
    ];
    for types in refused {
        assert_error(concat.return_type(&types), "Failed to unify argument types of array_concat");
    }
    // A large list among lists of two levels makes every level large.
    let mixed = [DataType::new_large_list(DataType::Int64, true), list_type(numbers)];
    let found = concat.return_type(&mixed)?;
    assert!(matches!(found, DataType::LargeList(_)), "{found}");
    Ok(())
}

fn ints(values: &[i64]) -> Option<Vec<Option<i64>>> {
    Some(values.iter().copied().map(Some).collect())
}

#[test]
fn union_and_intersection_with_a_side_of_nulls_or_no_rows_are_the_distinct_other_side() -> Result<()>
{
    let null_items: ArrayRef = Rc::new(ListArray::new(
        Rc::new(Field::new_list_field(DataType::Null, true)),
        OffsetBuffer::new(vec![0_i32, 1].into()),
        Rc::new(teseladb_columns::array::NullArray::new(1)),
        None,
    ));
    let numbers = || int_lists(vec![ints(&[1, 1, 2])]);
    let distinct = vec![Some(vec![int(1), int(2)])];
    for function in [array_union_udf(), array_intersect_udf()] {
        // Lists of nulls on both sides: the distinct values of the second, a single null.
        let found = call(
            &function,
            vec![column(Rc::clone(&null_items)), column(Rc::clone(&null_items))],
            1,
        )?;
        assert_eq!(list_rows(&found), vec![Some(vec![ScalarValue::Null])], "{}", function.name());
        // The type of the call is the first list's: a list of nulls second gives the first's distinct values.
        let found = call(&function, vec![column(numbers()), column(Rc::clone(&null_items))], 1)?;
        assert_eq!(list_rows(&found), distinct, "{}", function.name());
        let found = call(&function, vec![column(int_lists(vec![])), column(int_lists(vec![]))], 0)?;
        assert_eq!(found.len(), 0);
    }
    Ok(())
}

#[test]
fn intersection_probes_the_longer_side_and_union_reads_only_the_visible_values() -> Result<()> {
    let found = call(
        &array_intersect_udf(),
        vec![column(int_lists(vec![ints(&[2])])), column(int_lists(vec![ints(&[1, 2, 3])]))],
        1,
    )?;
    assert_eq!(list_rows(&found), vec![Some(vec![int(2)])]);

    let sliced = int_lists(vec![ints(&[9]), ints(&[1, 2])]).slice(1, 1);
    let found =
        call(&array_union_udf(), vec![column(sliced), column(int_lists(vec![ints(&[2, 3])]))], 1)?;
    assert_eq!(list_rows(&found), vec![Some(vec![int(1), int(2), int(3)])]);
    Ok(())
}

#[test]
fn union_refuses_a_list_with_a_large_list() {
    let large: ArrayRef =
        Rc::new(teseladb_columns::array::LargeListArray::from_iter_primitive::<Int64Type, _, _>(
            vec![ints(&[1])],
        ));
    let found =
        call(&array_union_udf(), vec![column(int_lists(vec![ints(&[1])])), column(large)], 1);
    assert_error(found, "array_union does not support types");
}
