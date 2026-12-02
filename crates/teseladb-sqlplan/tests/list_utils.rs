//! Helpers over lists, schemas and rows (025 T043, T212): the values and row numbers of every kind of list, null
//! lists emptied, list types coerced, columns projected and rows compared with nulls first or last — as the
//! original's helpers answer.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_columns::array::types::Int32Type;
use teseladb_columns::array::{
    Array, ArrayRef, AsArray, FixedSizeListArray, Int32Array, Int32Builder, Int64Array,
    LargeListArray, LargeListViewArray, ListArray, ListViewArray, MapBuilder, StringBuilder,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::utils::{
    ListCoercion, arrays_into_list_array, coerced_fixed_size_list_to_list,
    coerced_type_with_base_type_only, compare_rows, list_values, list_values_row_number,
    project_schema, remove_list_null_values,
};

fn item(data_type: DataType) -> Rc<Field> {
    Rc::new(Field::new("item", data_type, true))
}

fn lists() -> Vec<Option<Vec<Option<i32>>>> {
    vec![Some(vec![Some(1)]), Some(vec![Some(2), Some(3)]), Some(vec![Some(4), Some(5), Some(6)])]
}

fn ints(array: &ArrayRef) -> Vec<i64> {
    (0..array.len())
        .map(|i| match ScalarValue::try_from_array(array, i).expect("a value") {
            ScalarValue::Int32(Some(v)) => i64::from(v),
            ScalarValue::Int64(Some(v)) => v,
            other => panic!("not an integer: {other:?}"),
        })
        .collect()
}

#[test]
fn each_kind_of_list_numbers_its_values_by_the_row_they_belong_to() {
    let mut map = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    for keys in [1, 2, 3] {
        for k in 0..keys {
            map.keys().append_value(format!("k{k}"));
            map.values().append_value(k);
        }
        map.append(true).expect("a map");
    }
    let arrays: Vec<ArrayRef> = vec![
        Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(lists())),
        Rc::new(LargeListArray::from_iter_primitive::<Int32Type, _, _>(lists())),
        Rc::new(ListViewArray::from_iter_primitive::<Int32Type, _, _>(lists())),
        Rc::new(LargeListViewArray::from_iter_primitive::<Int32Type, _, _>(lists())),
        Rc::new(map.finish()),
    ];
    for array in arrays {
        let numbers = list_values_row_number(array.as_ref()).expect("row numbers");
        // Numbered from zero, as the original numbers them (its comment says from one).
        assert_eq!(ints(&numbers), [0, 1, 1, 2, 2, 2], "{}", array.data_type());
    }
    let fixed = FixedSizeListArray::from_iter_primitive::<Int32Type, _, _>(
        vec![Some(vec![Some(1), Some(2)]), Some(vec![Some(3), Some(4)])],
        2,
    );
    let numbers = list_values_row_number(&fixed).expect("row numbers");
    assert_eq!(ints(&numbers), [0, 0, 1, 1]);
    let error = list_values_row_number(&Int32Array::from(vec![1])).expect_err("not a list");
    assert!(error.to_string().contains("expected list, got Int32"), "{error}");
}

#[test]
fn the_values_of_a_list_are_those_its_rows_reach() {
    let list: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(lists()));
    assert_eq!(ints(&list_values(list.as_ref()).expect("values")), [1, 2, 3, 4, 5, 6]);
    // A slice reaches only its rows' values.
    let sliced = list.slice(1, 1);
    assert_eq!(ints(&list_values(sliced.as_ref()).expect("values")), [2, 3]);
    let large: ArrayRef = Rc::new(LargeListArray::from_iter_primitive::<Int32Type, _, _>(lists()));
    assert_eq!(ints(&list_values(large.slice(2, 1).as_ref()).expect("values")), [4, 5, 6]);
    let fixed = FixedSizeListArray::from_iter_primitive::<Int32Type, _, _>(
        vec![Some(vec![Some(7), Some(8)])],
        2,
    );
    assert_eq!(ints(&list_values(&fixed).expect("values")), [7, 8]);
    let error = list_values(&Int64Array::from(vec![1])).expect_err("not a list");
    assert!(error.to_string().contains("expected list, got Int64"), "{error}");
}

#[test]
fn a_null_list_with_values_under_it_becomes_empty() {
    let field = item(DataType::Int32);
    let values: ArrayRef = Rc::new(Int32Array::from(vec![1, 2, 3, 4]));
    let nulls = Some(NullBuffer::from(vec![true, false, true]));
    let list: ArrayRef = Rc::new(ListArray::new(
        Rc::clone(&field),
        OffsetBuffer::from_lengths([1, 2, 1]),
        Rc::clone(&values),
        nulls.clone(),
    ));
    let cleaned = remove_list_null_values(&list).expect("cleaned");
    let cleaned = cleaned.as_list::<i32>();
    assert_eq!(cleaned.offsets().as_ref(), [0, 1, 1, 2]);
    assert_eq!(ints(cleaned.values()), [1, 4]);
    assert!(cleaned.is_null(1));

    let large: ArrayRef =
        Rc::new(LargeListArray::new(field, OffsetBuffer::from_lengths([1, 2, 1]), values, nulls));
    let cleaned = remove_list_null_values(&large).expect("cleaned");
    assert_eq!(cleaned.as_list::<i64>().offsets().as_ref(), [0, 1, 1, 2]);

    // A list without nulls stays as it was.
    let plain: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(lists()));
    assert_eq!(remove_list_null_values(&plain).expect("kept").as_ref(), plain.as_ref());
    let error = remove_list_null_values(&(Rc::new(Int32Array::from(vec![1])) as ArrayRef))
        .expect_err("not a list");
    assert!(error.to_string().contains("expected List or LargeList, got Int32"), "{error}");
}

#[test]
fn arrays_become_the_rows_of_one_list_and_no_array_is_refused() {
    let list = arrays_into_list_array([
        Rc::new(Int32Array::from(vec![1, 2])) as ArrayRef,
        Rc::new(Int32Array::from(vec![3])) as ArrayRef,
    ])
    .expect("a list");
    assert_eq!(
        list,
        ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(2)]),
            Some(vec![Some(3)]),
        ])
    );
    let error = arrays_into_list_array(Vec::<ArrayRef>::new()).expect_err("no array");
    assert!(error.to_string().contains("Cannot wrap empty array into list array"), "{error}");
}

#[test]
fn a_list_type_takes_a_new_base_type_and_fixed_lists_become_lists_where_asked() {
    let int = item(DataType::Int32);
    let float = |f: &Rc<Field>| Rc::new(Field::new(f.name(), DataType::Float64, f.is_nullable()));
    let to_list = Some(&ListCoercion::FixedSizedListToList);
    let cases = [
        (
            DataType::FixedSizeList(Rc::clone(&int), 3),
            None,
            DataType::FixedSizeList(float(&int), 3),
        ),
        (DataType::FixedSizeList(Rc::clone(&int), 3), to_list, DataType::List(float(&int))),
        (DataType::ListView(Rc::clone(&int)), None, DataType::ListView(float(&int))),
        (DataType::LargeList(Rc::clone(&int)), None, DataType::LargeList(float(&int))),
        (DataType::LargeListView(Rc::clone(&int)), None, DataType::LargeListView(float(&int))),
        (DataType::Utf8, None, DataType::Float64),
    ];
    for (from, coercion, to) in cases {
        assert_eq!(
            coerced_type_with_base_type_only(&from, &DataType::Float64, coercion),
            to,
            "{from}"
        );
    }

    let fixed = DataType::FixedSizeList(Rc::clone(&int), 2);
    let as_list = DataType::List(Rc::new(Field::new("item", DataType::Int32, true)));
    let nested = |outer: fn(Rc<Field>) -> DataType, inner: DataType| {
        outer(Rc::new(Field::new("item", inner, true)))
    };
    for (outer, back) in [
        (
            DataType::ListView as fn(Rc<Field>) -> DataType,
            DataType::ListView as fn(Rc<Field>) -> DataType,
        ),
        (DataType::LargeList, DataType::LargeList),
        (DataType::LargeListView, DataType::LargeListView),
        (DataType::List, DataType::List),
    ] {
        assert_eq!(
            coerced_fixed_size_list_to_list(&nested(outer, fixed.clone())),
            nested(back, as_list.clone())
        );
    }
    assert_eq!(coerced_fixed_size_list_to_list(&DataType::Int8), DataType::Int8);
}

#[test]
fn a_schema_keeps_the_columns_asked_for_or_all_of_them() {
    let schema: SchemaRef = Rc::new(Schema::new(vec![
        Field::new("a", DataType::Int32, true),
        Field::new("b", DataType::Utf8, true),
    ]));
    let projected = project_schema(&schema, Some(&vec![1])).expect("projected");
    assert_eq!(projected.fields().len(), 1);
    assert_eq!(projected.field(0).name(), "b");
    let all = project_schema::<Vec<usize>>(&schema, None).expect("all");
    assert!(Rc::ptr_eq(&all, &schema));
    assert!(project_schema(&schema, Some(&vec![5])).is_err(), "no column 5");
}

#[test]
fn rows_compare_column_by_column_with_nulls_where_the_options_put_them() {
    let int = |v: Option<i32>| ScalarValue::Int32(v);
    let (null, one, two) = (None, Some(1), Some(2));
    let asc_last = SortOptions { descending: false, nulls_first: false };
    let desc_first = SortOptions { descending: true, nulls_first: true };
    let cmp = |x: &[Option<i32>], y: &[Option<i32>], o: &[SortOptions]| {
        let x: Vec<ScalarValue> = x.iter().copied().map(int).collect();
        let y: Vec<ScalarValue> = y.iter().copied().map(int).collect();
        compare_rows(&x, &y, o).expect("compared")
    };
    assert_eq!(cmp(&[null], &[one], &[asc_last]), Ordering::Greater);
    assert_eq!(cmp(&[null], &[one], &[desc_first]), Ordering::Less);
    assert_eq!(cmp(&[one], &[null], &[desc_first]), Ordering::Greater);
    assert_eq!(cmp(&[one], &[null], &[asc_last]), Ordering::Less);
    assert_eq!(cmp(&[one], &[two], &[desc_first]), Ordering::Greater);
    // Two nulls are equal and the next column decides.
    assert_eq!(cmp(&[null, one], &[null, two], &[asc_last, asc_last]), Ordering::Less);
    assert_eq!(cmp(&[one], &[one], &[asc_last]), Ordering::Equal);
}

#[test]
fn small_helpers_answer_their_edge_cases_as_the_original() {
    use teseladb_sqlplan::common::utils::strsim::normalized_levenshtein;
    use teseladb_sqlplan::common::utils::{
        combine_limit, evaluate_partition_ranges, quote_identifier,
    };
    assert_eq!(evaluate_partition_ranges(4, &[]).expect("ranges"), vec![0..4]);
    assert_eq!(quote_identifier(""), "");
    assert_eq!(quote_identifier("a_b"), "a_b");
    assert_eq!(quote_identifier("1a"), "\"1a\"");
    assert!((normalized_levenshtein("", "") - 1.0).abs() < f64::EPSILON);
    assert!(normalized_levenshtein("ab", "").abs() < f64::EPSILON);
    assert!(normalized_levenshtein("", "ab").abs() < f64::EPSILON);
    assert_eq!(combine_limit(2, None, 1, None), (3, None));
    assert_eq!(combine_limit(2, None, 1, Some(5)), (3, Some(3)));
    // A list whose null buffer marks no null keeps its values.
    let list: ArrayRef = Rc::new(ListArray::new(
        Rc::new(Field::new_list_field(DataType::Int32, true)),
        OffsetBuffer::new(vec![0, 1, 2].into()),
        Rc::new(Int32Array::from(vec![1, 2])),
        Some(NullBuffer::new_valid(2)),
    ));
    assert_eq!(remove_list_null_values(&list).expect("values").len(), 2);
}
