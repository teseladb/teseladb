//! Hashes of rows with a hasher the caller gives (025 T043, T212): for every kind of column, rows with equal values
//! get equal hashes and rows with different values different ones, as one column or after another; a call with no
//! column, or one made from inside another on the same thread, is refused — as the original's hashing answers.

use std::collections::hash_map::DefaultHasher;
use std::hash::BuildHasherDefault;
use std::rc::Rc;

use teseladb_columns::array::types::{Int8Type, Int32Type};
use teseladb_columns::array::{
    Array, ArrayRef, BinaryArray, BinaryViewArray, BooleanArray, DictionaryArray,
    FixedSizeBinaryArray, FixedSizeListArray, Float64Array, Int32Array, Int32Builder,
    LargeBinaryArray, LargeListArray, LargeListViewArray, LargeStringArray, ListArray,
    ListViewArray, MapBuilder, NullArray, RunArray, StringArray, StringBuilder, StringViewArray,
    StructArray, UnionArray,
};
use teseladb_columns::buffer::{NullBuffer, ScalarBuffer};
use teseladb_columns::datatypes::{DataType, Field, UnionFields};
use teseladb_sqlplan::common::hash_utils::{
    RandomState, create_hashes, create_hashes_with_hasher, with_hashes, with_hashes_with_hasher,
};

type Fixed = BuildHasherDefault<DefaultHasher>;

/// The hashes of `arrays`, rows of the first.
fn hashes(arrays: &[ArrayRef]) -> Vec<u64> {
    let mut buffer = vec![0; arrays[0].len()];
    create_hashes_with_hasher(arrays, &Fixed::default(), &mut buffer).expect("hashed");
    buffer
}

const LONG: &str = "a text longer than twelve bytes";

/// Columns whose rows 0 and 2 are equal and row 1 differs from both; row 3 is null where the kind has nulls.
fn columns() -> Vec<ArrayRef> {
    let mut map = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    for (key, value) in [("k", 1), ("j", 2), ("k", 1)] {
        map.keys().append_value(key);
        map.values().append_value(value);
        map.append(true).expect("an entry");
    }
    map.append(false).expect("a null map");
    let union_fields = UnionFields::try_new(
        vec![0, 1],
        vec![Field::new("i", DataType::Int32, true), Field::new("s", DataType::Utf8, true)],
    )
    .expect("union fields");
    let union = UnionArray::try_new(
        union_fields,
        ScalarBuffer::from(vec![0i8, 1, 0, 0]),
        None,
        vec![
            Rc::new(Int32Array::from(vec![Some(5), None, Some(5), None])) as ArrayRef,
            Rc::new(StringArray::from(vec![None, Some("x"), None, None])) as ArrayRef,
        ],
    )
    .expect("a union");
    let structs = StructArray::new(
        vec![Field::new("v", DataType::Int32, true)].into(),
        vec![Rc::new(Int32Array::from(vec![1, 2, 1, 9])) as ArrayRef],
        Some(NullBuffer::from(vec![true, true, true, false])),
    );
    let list = vec![Some(vec![Some(1)]), Some(vec![Some(2), None]), Some(vec![Some(1)]), None];
    let fixed_list = vec![Some(vec![Some(1)]), Some(vec![Some(2)]), Some(vec![Some(1)]), None];
    let run: RunArray<Int32Type> =
        vec![Some("a"), Some("b"), Some("a"), None].into_iter().collect();
    let dictionary: DictionaryArray<Int8Type> =
        vec![Some("a"), Some("b"), Some("a"), None].into_iter().collect();
    vec![
        Rc::new(Int32Array::from(vec![Some(1), Some(2), Some(1), None])),
        Rc::new(Int32Array::from(vec![1, 2, 1, 4])),
        Rc::new(Float64Array::from(vec![Some(0.0), Some(1.5), Some(-0.0), None])),
        Rc::new(BooleanArray::from(vec![Some(true), Some(false), Some(true), None])),
        Rc::new(BooleanArray::from(vec![true, false, true, true])),
        Rc::new(StringArray::from(vec![Some("a"), Some("b"), Some("a"), None])),
        Rc::new(LargeStringArray::from(vec![Some("a"), Some("b"), Some("a"), None])),
        Rc::new(StringViewArray::from(vec![Some("a"), Some("b"), Some("a"), None])),
        Rc::new(StringViewArray::from(vec!["a", "b", "a", "c"])),
        Rc::new(StringViewArray::from(vec![Some(LONG), Some("b"), Some(LONG), None])),
        Rc::new(StringViewArray::from(vec![LONG, "b", LONG, "c"])),
        Rc::new(BinaryArray::from(vec![Some(b"a".as_ref()), Some(b"b"), Some(b"a"), None])),
        Rc::new(LargeBinaryArray::from(vec![Some(b"a".as_ref()), Some(b"b"), Some(b"a"), None])),
        Rc::new(BinaryViewArray::from_iter(vec![
            Some(LONG.as_bytes()),
            Some(b"b".as_ref()),
            Some(LONG.as_bytes()),
            None,
        ])),
        Rc::new(BinaryViewArray::from_iter_values(vec![b"a".as_ref(), b"b", b"a", b"c"])),
        Rc::new(
            FixedSizeBinaryArray::try_from_sparse_iter_with_size(
                vec![Some(vec![1u8, 2]), Some(vec![3, 4]), Some(vec![1, 2]), None].into_iter(),
                2,
            )
            .expect("fixed bytes"),
        ),
        Rc::new(dictionary),
        Rc::new(structs),
        Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(list.clone())),
        Rc::new(LargeListArray::from_iter_primitive::<Int32Type, _, _>(list.clone())),
        Rc::new(ListViewArray::from_iter_primitive::<Int32Type, _, _>(list.clone())),
        Rc::new(LargeListViewArray::from_iter_primitive::<Int32Type, _, _>(list)),
        Rc::new(FixedSizeListArray::from_iter_primitive::<Int32Type, _, _>(fixed_list, 1)),
        Rc::new(map.finish()),
        Rc::new(union),
        Rc::new(run),
    ]
}

#[test]
fn equal_rows_hash_equal_and_different_rows_differently() {
    for column in columns() {
        let alone = hashes(std::slice::from_ref(&column));
        assert_eq!(alone[0], alone[2], "{}", column.data_type());
        assert_ne!(alone[0], alone[1], "{}", column.data_type());
        // After a column with one value in every row, the rows compare as the second column's do.
        let same: ArrayRef = Rc::new(Int32Array::from(vec![7; 4]));
        let after = hashes(&[same, Rc::clone(&column)]);
        assert_eq!(after[0], after[2], "{}", column.data_type());
        assert_ne!(after[0], after[1], "{}", column.data_type());
        assert_ne!(after, alone, "{}: the first column counts", column.data_type());
    }
}

#[test]
fn a_column_of_nulls_hashes_every_row_alike_and_keeps_the_others_apart() {
    let nulls: ArrayRef = Rc::new(NullArray::new(3));
    let alone = hashes(std::slice::from_ref(&nulls));
    assert!(alone.iter().all(|h| *h == alone[0]));
    let first: ArrayRef = Rc::new(Int32Array::from(vec![1, 2, 1]));
    let after = hashes(&[first, nulls]);
    assert_eq!(after[0], after[2]);
    assert_ne!(after[0], after[1]);
    let mut empty: Vec<u64> = vec![];
    let none: ArrayRef = Rc::new(NullArray::new(0));
    assert!(
        create_hashes_with_hasher([&none], &Fixed::default(), &mut empty)
            .expect("hashed")
            .is_empty()
    );
}

#[test]
fn hashes_of_a_borrowed_buffer_match_those_given_to_the_callback() {
    let columns = columns();
    for column in &columns {
        let given = with_hashes_with_hasher([column], &Fixed::default(), |h| Ok(h.to_vec()))
            .expect("hashed");
        assert_eq!(given, hashes(std::slice::from_ref(column)), "{}", column.data_type());
    }
    // A buffer grown past its bound is given back smaller: a large call is followed by a small one alike.
    // The bound is 524,288 hashes.
    let large: ArrayRef = Rc::new(Int32Array::from((0..600_000).collect::<Vec<i32>>()));
    let count =
        with_hashes_with_hasher([&large], &Fixed::default(), |h| Ok(h.len())).expect("hashed");
    assert_eq!(count, 600_000);
    let small: ArrayRef = Rc::new(Int32Array::from(vec![1]));
    let one =
        with_hashes_with_hasher([&small], &Fixed::default(), |h| Ok(h.len())).expect("hashed");
    assert_eq!(one, 1);
}

#[test]
fn a_call_with_no_column_or_from_inside_another_is_refused() {
    let none: Vec<ArrayRef> = vec![];
    let error =
        with_hashes_with_hasher(none, &Fixed::default(), |_| Ok(())).expect_err("no column");
    assert!(error.to_string().contains("requires at least one array"), "{error}");

    let column: ArrayRef = Rc::new(Int32Array::from(vec![1, 2]));
    let error = with_hashes_with_hasher([&column], &Fixed::default(), |_| {
        with_hashes_with_hasher([&column], &Fixed::default(), |_| Ok(()))
    })
    .expect_err("a call inside another");
    assert!(error.to_string().contains("cannot be called reentrantly"), "{error}");
}

/// The hashes of `arrays` with the node's keyed state.
fn keyed(arrays: &[ArrayRef]) -> Vec<u64> {
    let mut buffer = vec![0; arrays[0].len()];
    create_hashes(arrays, &RandomState::with_seed(0), &mut buffer).expect("hashed");
    buffer
}

/// Columns whose rows 0 and 2 are equal and row 1 differs, as `columns`, of the rarer layouts: dictionaries whose
/// values hold a null (with and without null keys) and a union of rows of mixed kinds.
fn rarer_columns() -> Vec<ArrayRef> {
    let values: ArrayRef = Rc::new(StringArray::from(vec![Some("a"), Some("b"), None]));
    let keys_with_nulls =
        teseladb_columns::array::Int8Array::from(vec![Some(0), Some(1), Some(0), None, Some(2)]);
    let keys = teseladb_columns::array::Int8Array::from(vec![0, 1, 0, 2, 2]);
    let union_fields = UnionFields::try_new(
        vec![0, 1],
        vec![Field::new("i", DataType::Int32, true), Field::new("s", DataType::Utf8, true)],
    )
    .expect("union fields");
    let mixed = UnionArray::try_new(
        union_fields,
        ScalarBuffer::from(vec![0i8, 1, 0, 1, 0]),
        None,
        vec![
            Rc::new(Int32Array::from(vec![Some(5), None, Some(5), None, Some(6)])) as ArrayRef,
            Rc::new(StringArray::from(vec![None, Some("x"), None, Some("y"), None])) as ArrayRef,
        ],
    )
    .expect("a union");
    vec![
        Rc::new(
            DictionaryArray::<Int8Type>::try_new(keys_with_nulls, Rc::clone(&values))
                .expect("a dictionary"),
        ),
        Rc::new(DictionaryArray::<Int8Type>::try_new(keys, values).expect("a dictionary")),
        Rc::new(mixed),
    ]
}

#[test]
fn the_keyed_state_hashes_equal_rows_alike_for_every_kind_of_column() {
    let mut all = columns();
    all.extend(rarer_columns());
    for column in all {
        let rows = column.len();
        let alone = keyed(std::slice::from_ref(&column));
        assert_eq!(alone[0], alone[2], "{}", column.data_type());
        assert_ne!(alone[0], alone[1], "{}", column.data_type());
        let same: ArrayRef = Rc::new(Int32Array::from(vec![7; rows]));
        let after = keyed(&[same, Rc::clone(&column)]);
        assert_eq!(after[0], after[2], "{}", column.data_type());
        assert_ne!(after[0], after[1], "{}", column.data_type());
        let given =
            with_hashes([&column], &RandomState::with_seed(0), |h| Ok(h.to_vec())).expect("hashed");
        assert_eq!(given, alone, "{}", column.data_type());
    }
    // An empty column hashes nothing, and a buffer grown past its bound is given back smaller.
    let empty: ArrayRef = Rc::new(Int32Array::from(Vec::<i32>::new()));
    let mut none: Vec<u64> = vec![];
    assert!(
        create_hashes([&empty], &RandomState::with_seed(0), &mut none).expect("hashed").is_empty()
    );
    let large: ArrayRef = Rc::new(Int32Array::from((0..600_000).collect::<Vec<i32>>()));
    let count = with_hashes([&large], &RandomState::with_seed(0), |h| Ok(h.len())).expect("hashed");
    assert_eq!(count, 600_000);
}
