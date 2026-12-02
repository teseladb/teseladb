//! Pattern and text matches between columns, scalars and dictionaries (025 T043, T212): each operation names
//! itself in its refusal, arrays of other lengths are refused, matches of two columns go row by row whatever side
//! is a dictionary or a scalar, and views of bytes match as bytes do — as the original's kernels answer.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BinaryViewArray, BooleanArray, DictionaryArray, Int32Array, Scalar,
    StringArray,
};
use teseladb_columns::compute::string::like::{
    contains, ends_with, eq_ignore_ascii_case, ilike, like, nilike, nlike, starts_with,
};
use teseladb_columns::datatypes::Int32Type;

type Kernel = fn(
    &dyn teseladb_columns::array::Datum,
    &dyn teseladb_columns::array::Datum,
) -> Result<BooleanArray, teseladb_columns::error::ArrowError>;

fn flags(result: &BooleanArray) -> Vec<Option<bool>> {
    result.iter().collect()
}

fn texts(values: &[Option<&str>]) -> StringArray {
    StringArray::from(values.to_vec())
}

fn dict(values: &[&str]) -> DictionaryArray<Int32Type> {
    values.iter().copied().collect()
}

#[test]
fn each_operation_names_itself_when_its_inputs_are_no_texts() {
    let ints = Int32Array::from(vec![1, 2]);
    let kernels: [(Kernel, &str); 8] = [
        (like, "LIKE"),
        (nlike, "NLIKE"),
        (ilike, "ILIKE"),
        (nilike, "NILIKE"),
        (contains, "CONTAINS"),
        (eq_ignore_ascii_case, "EQ_IGNORE_ASCII_CASE"),
        (starts_with, "STARTS_WITH"),
        (ends_with, "ENDS_WITH"),
    ];
    for (kernel, name) in kernels {
        let error = kernel(&ints, &ints).expect_err("integers are no texts").to_string();
        assert!(error.contains(&format!(" {name} ")), "{error}");
    }
    let error = like(&texts(&[Some("a")]), &texts(&[Some("a"), Some("b")]))
        .expect_err("other lengths")
        .to_string();
    assert!(error.contains("different lengths"), "{error}");
}

#[test]
fn two_columns_match_row_by_row() {
    let left = texts(&[Some("Hello"), Some("world"), None, Some("ABC")]);
    let right = texts(&[Some("ell"), Some("x"), Some("a"), Some("abc")]);
    assert_eq!(
        flags(&contains(&left, &right).expect("texts")),
        [Some(true), Some(false), None, Some(false)]
    );
    assert_eq!(
        flags(&eq_ignore_ascii_case(&left, &right).expect("texts")),
        [Some(false), Some(false), None, Some(true)]
    );
    let one = Scalar::new(texts(&[Some("hello")]));
    assert_eq!(
        flags(&eq_ignore_ascii_case(&left, &one).expect("texts")),
        [Some(true), Some(false), None, Some(false)]
    );
}

#[test]
fn dictionaries_on_either_side_match_as_their_values() {
    let values = ["apple", "banana", "avocado"];
    let patterns = ["a%", "%an%", "b%"];
    let expected = [Some(true), Some(true), Some(false)];
    let plain_values = texts(&values.map(Some));
    let plain_patterns = texts(&patterns.map(Some));
    let dict_values = dict(&values);
    let dict_patterns = dict(&patterns);
    // Column against column, with a dictionary on one side or both.
    assert_eq!(flags(&like(&dict_values, &plain_patterns).expect("like")), expected);
    assert_eq!(flags(&like(&plain_values, &dict_patterns).expect("like")), expected);
    assert_eq!(flags(&like(&dict_values, &dict_patterns).expect("like")), expected);
    // A scalar on the left against a column of patterns.
    let apple_dict = Scalar::new(dict(&["apple"]));
    let apple = Scalar::new(texts(&[Some("apple")]));
    let want = [Some(true), Some(false), Some(false)];
    assert_eq!(flags(&like(&apple_dict, &plain_patterns).expect("like")), want);
    assert_eq!(flags(&like(&apple, &dict_patterns).expect("like")), want);
    assert_eq!(flags(&like(&apple_dict, &dict_patterns).expect("like")), want);
    // A dictionary scalar whose value is null gives nulls.
    let null_keys = Int32Array::from(vec![None::<i32>]);
    let null_value: ArrayRef = Rc::new(texts(&[Some("x")]));
    let null_dict = DictionaryArray::<Int32Type>::try_new(null_keys, null_value).expect("a dict");
    let result = like(&plain_values, &Scalar::new(null_dict)).expect("like");
    assert_eq!(result.null_count(), 3);
}

#[test]
fn views_of_bytes_match_as_bytes() {
    let values =
        BinaryViewArray::from(vec![&b"teseladb"[..], b"tables", b"a long value past twelve bytes"]);
    let start = Scalar::new(BinaryViewArray::from(vec![&b"tes"[..]]));
    assert_eq!(
        flags(&starts_with(&values, &start).expect("bytes")),
        [Some(true), Some(false), Some(false)]
    );
    let end = Scalar::new(BinaryViewArray::from(vec![&b"bytes"[..]]));
    assert_eq!(
        flags(&ends_with(&values, &end).expect("bytes")),
        [Some(false), Some(false), Some(true)]
    );
    let part = Scalar::new(BinaryViewArray::from(vec![&b"ble"[..]]));
    assert_eq!(
        flags(&contains(&values, &part).expect("bytes")),
        [Some(false), Some(true), Some(false)]
    );
}
