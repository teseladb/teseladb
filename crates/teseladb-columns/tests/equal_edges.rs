//! Logical equality of two arrays (025 T043, T212), as the original's `ArrayData` equality answers it: equal types,
//! lengths and null masks first, then the values of the rows that are not null, by kind of array.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, FixedSizeBinaryArray, Int32Array, LargeListArray, LargeStringArray, ListArray,
    ListViewArray, StringArray, StringViewArray, UnionArray,
};
use teseladb_columns::buffer::{NullBuffer, ScalarBuffer};
use teseladb_columns::datatypes::{DataType, Field, Int32Type, UnionFields};

fn same(left: &dyn Array, right: &dyn Array) -> bool {
    left.to_data() == right.to_data()
}

fn lists(rows: Vec<Option<Vec<Option<i32>>>>) -> ListArray {
    ListArray::from_iter_primitive::<Int32Type, _, _>(rows)
}

#[test]
fn equal_null_counts_in_other_places_make_two_arrays_different() {
    let left = Int32Array::from(vec![Some(1), None]);
    let right = Int32Array::from(vec![None, Some(1)]);
    assert!(!same(&left, &right));
    assert!(same(&left, &Int32Array::from(vec![Some(1), None])));
}

#[test]
fn primitives_with_nulls_compare_their_valid_runs_or_their_valid_slots() {
    // few nulls: compared by runs of valid slots
    let few = Int32Array::from(vec![Some(1), None, Some(3), Some(4), Some(5)]);
    assert!(same(&few, &Int32Array::from(vec![Some(1), None, Some(3), Some(4), Some(5)])));
    assert!(!same(&few, &Int32Array::from(vec![Some(1), None, Some(3), Some(9), Some(5)])));
    // many nulls: compared slot by slot
    let many = Int32Array::from(vec![None, None, Some(1)]);
    assert!(same(&many, &Int32Array::from(vec![None, None, Some(1)])));
    assert!(!same(&many, &Int32Array::from(vec![None, None, Some(2)])));
    // slices of different offsets
    let long = Int32Array::from(vec![Some(7), Some(1), None, Some(3), Some(4), Some(5)]);
    assert!(same(&few, &long.slice(1, 5)));
}

#[test]
fn fixed_size_binaries_with_nulls_compare_their_valid_values() {
    let make = |rows: Vec<Option<[u8; 2]>>| {
        FixedSizeBinaryArray::try_from_sparse_iter_with_size(rows.into_iter(), 2).expect("binaries")
    };
    let few = make(vec![Some([1, 2]), None, Some([3, 4]), Some([5, 6]), Some([7, 8])]);
    assert!(same(&few, &make(vec![Some([1, 2]), None, Some([3, 4]), Some([5, 6]), Some([7, 8])])));
    assert!(!same(&few, &make(vec![Some([1, 2]), None, Some([3, 4]), Some([5, 0]), Some([7, 8])])));
    let many = make(vec![None, None, Some([1, 2])]);
    assert!(same(&many, &make(vec![None, None, Some([1, 2])])));
    assert!(!same(&many, &make(vec![None, None, Some([1, 3])])));
}

#[test]
fn texts_with_nulls_compare_lengths_and_bytes_of_their_valid_rows() {
    let left = StringArray::from(vec![Some(""), None, Some("ab")]);
    assert!(!same(&left, &StringArray::from(vec![Some("a"), None, Some("ab")])));
    assert!(!same(&left, &StringArray::from(vec![Some(""), None, Some("ac")])));
    assert!(same(&left, &StringArray::from(vec![Some(""), None, Some("ab")])));
    let large = LargeStringArray::from(vec![Some("x"), None]);
    assert!(same(&large, &LargeStringArray::from(vec![Some("x"), None])));
    assert!(!same(&large, &LargeStringArray::from(vec![Some("y"), None])));
}

#[test]
fn text_views_compare_length_and_prefix_then_the_inline_or_stored_bytes() {
    let one = |s: &str| StringViewArray::from(vec![s]);
    // the length or the prefix differ
    assert!(!same(&one("ab"), &one("ac")));
    assert!(!same(&one("ab"), &one("abc")));
    // inline values of the same prefix that differ after it
    assert!(!same(&one("abcdX"), &one("abcdY")));
    assert!(same(&one("abcdX"), &one("abcdX")));
    // stored values of the same prefix that differ after it
    assert!(!same(&one("abcdefghijklmnopq"), &one("abcdefghijklmnopz")));
    assert!(same(&one("abcdefghijklmnopq"), &one("abcdefghijklmnopq")));
    // a null row is equal whatever it holds
    let nulls = StringViewArray::from(vec![None, Some("abcdefghijklmnopq")]);
    assert!(same(&nulls, &StringViewArray::from(vec![None, Some("abcdefghijklmnopq")])));
}

#[test]
fn lists_compare_the_lengths_of_their_rows_not_only_their_whole_values() {
    let split = |a: Vec<i32>, b: Vec<i32>| {
        lists(vec![
            Some(a.into_iter().map(Some).collect()),
            Some(b.into_iter().map(Some).collect()),
        ])
    };
    // the same values split into rows of other lengths
    assert!(!same(&split(vec![1, 2], vec![3]), &split(vec![1], vec![2, 3])));
    assert!(same(&split(vec![1, 2], vec![3]), &split(vec![1, 2], vec![3])));
    // with nulls: a valid row of another length, or other values
    let with_null = |row: Vec<i32>| lists(vec![Some(row.into_iter().map(Some).collect()), None]);
    assert!(!same(&with_null(vec![1, 2]), &with_null(vec![1])));
    assert!(!same(&with_null(vec![1, 2]), &with_null(vec![1, 3])));
    assert!(same(&with_null(vec![1, 2]), &with_null(vec![1, 2])));
    // rows sliced away from their start compare by their lengths
    let long = lists(vec![Some(vec![Some(9)]), Some(vec![Some(1), Some(2)]), Some(vec![Some(3)])]);
    assert!(same(&long.slice(1, 2), &split(vec![1, 2], vec![3])));
    assert!(!same(&long.slice(1, 2), &split(vec![1], vec![2, 3])));
    let large =
        LargeListArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(1)]), None]);
    assert!(same(&large, &large.clone()));
}

#[test]
fn list_views_compare_sizes_then_values_with_and_without_nulls() {
    let views = |rows: Vec<Option<Vec<Option<i32>>>>| {
        ListViewArray::from_iter_primitive::<Int32Type, _, _>(rows)
    };
    let row = |v: Vec<i32>| Some(v.into_iter().map(Some).collect::<Vec<_>>());
    assert!(!same(
        &views(vec![row(vec![1, 2]), row(vec![3])]),
        &views(vec![row(vec![1]), row(vec![2, 3])])
    ));
    assert!(!same(&views(vec![row(vec![1, 2])]), &views(vec![row(vec![1, 3])])));
    assert!(same(&views(vec![row(vec![1, 2])]), &views(vec![row(vec![1, 2])])));
    assert!(!same(&views(vec![row(vec![1, 2]), None]), &views(vec![row(vec![1]), None])));
    assert!(!same(&views(vec![row(vec![1, 2]), None]), &views(vec![row(vec![1, 3]), None])));
    assert!(same(&views(vec![row(vec![1, 2]), None]), &views(vec![row(vec![1, 2]), None])));
}

#[test]
fn unions_of_other_fields_are_different() {
    let union = |name: &str| -> ArrayRef {
        let fields = UnionFields::try_new(vec![0], vec![Field::new(name, DataType::Int32, true)])
            .expect("fields");
        Rc::new(
            UnionArray::try_new(
                fields,
                ScalarBuffer::from(vec![0i8]),
                None,
                vec![Rc::new(Int32Array::from(vec![1])) as ArrayRef],
            )
            .expect("a union"),
        )
    };
    assert!(!same(union("a").as_ref(), union("b").as_ref()));
    assert!(same(union("a").as_ref(), union("a").as_ref()));
}

#[test]
fn a_null_mask_with_no_nulls_equals_no_mask() {
    let masked =
        Int32Array::new(ScalarBuffer::from(vec![1, 2]), Some(NullBuffer::from(vec![true, true])));
    assert!(same(&masked, &Int32Array::from(vec![1, 2])));
}
