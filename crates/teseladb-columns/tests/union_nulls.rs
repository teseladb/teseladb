//! The nulls of a union column (025 T043, T212): a row is null when the value its child holds for it is null,
//! whatever mix of children with no nulls, some nulls or only nulls the union has, sparse or dense, over chunks of
//! rows and their remainder — as the original's union arrays compute their logical nulls. A union also prints its
//! buffers and children and releases spare capacity.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Int32Array, UnionArray};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::datatypes::{DataType, Field, UnionFields};

const ROWS: usize = 150;

/// A child of `ROWS` integers whose nulls are where `null` says.
fn child(null: impl Fn(usize) -> bool) -> ArrayRef {
    Rc::new(Int32Array::from(
        (0..ROWS)
            .map(|r| (!null(r)).then_some(i32::try_from(r).expect("few rows")))
            .collect::<Vec<_>>(),
    ))
}

fn fields(count: usize) -> UnionFields {
    let ids: Vec<i8> = (0..count).map(|i| i8::try_from(i).expect("few children")).collect();
    let fields: Vec<Field> =
        (0..count).map(|i| Field::new(format!("c{i}"), DataType::Int32, true)).collect();
    UnionFields::try_new(ids, fields).expect("union fields")
}

fn sparse(children: Vec<ArrayRef>, type_of: impl Fn(usize) -> i8) -> UnionArray {
    let ids: Vec<i8> = (0..ROWS).map(type_of).collect();
    UnionArray::try_new(fields(children.len()), ScalarBuffer::from(ids), None, children)
        .expect("a sparse union")
}

/// Whether each row's own child value is null.
fn expected(union: &UnionArray) -> Vec<bool> {
    (0..union.len())
        .map(|row| union.child(union.type_id(row)).is_null(union.value_offset(row)))
        .collect()
}

fn logical(union: &UnionArray) -> Vec<bool> {
    let nulls = union.logical_nulls();
    (0..union.len()).map(|row| nulls.as_ref().is_some_and(|n| n.is_null(row))).collect()
}

#[test]
fn a_sparse_union_is_null_where_its_rows_children_are_null() {
    let none = || child(|_| false);
    let some = || child(|r| r % 2 == 0);
    let others = || child(|r| r % 5 == 1);
    let all = || child(|_| true);
    let mixes: Vec<Vec<ArrayRef>> = vec![
        vec![none(), some(), all()],
        vec![some(), others(), some()],
        vec![none(), none(), some()],
        vec![all(), none(), none()],
        vec![all(), all(), all()],
        vec![some(), all(), none(), others()],
        vec![none(), none(), none()],
    ];
    for children in mixes {
        let count = children.len();
        for pattern in [
            Box::new(move |r: usize| i8::try_from(r % count).expect("an id"))
                as Box<dyn Fn(usize) -> i8>,
            Box::new(|r: usize| if r < 70 { 0 } else { 1 }),
            Box::new(|_| 0),
        ] {
            let union = sparse(children.clone(), pattern);
            assert_eq!(logical(&union), expected(&union));
        }
    }
}

#[test]
fn a_dense_union_is_null_where_its_rows_values_are_null() {
    let first: ArrayRef = Rc::new(Int32Array::from(vec![Some(1), None, Some(3)]));
    let second: ArrayRef = Rc::new(Int32Array::from(vec![None, Some(5)]));
    let union = UnionArray::try_new(
        fields(2),
        ScalarBuffer::from(vec![0_i8, 1, 0, 1, 0]),
        Some(ScalarBuffer::from(vec![0_i32, 0, 1, 1, 2])),
        vec![first, second],
    )
    .expect("a dense union");
    assert_eq!(logical(&union), expected(&union));
    assert!(union.get_buffer_memory_size() > 0);
    assert!(union.get_array_memory_size() >= union.get_buffer_memory_size());
    let shown = format!("{union:?}");
    assert!(shown.starts_with("UnionArray(Dense)"), "{shown}");
    assert!(
        shown.contains("-- offsets buffer:") && shown.contains("-- child 1: \"c1\""),
        "{shown}"
    );
    let mut boxed: Box<dyn Array> = Box::new(union);
    boxed.shrink_to_fit();
    assert_eq!(boxed.len(), 5);
}

#[test]
fn a_sparse_union_prints_its_kind_and_children() {
    let union = sparse(vec![child(|_| false), child(|r| r % 3 == 0)], |r| i8::from(r % 2 == 1));
    let shown = format!("{union:?}");
    assert!(shown.starts_with("UnionArray(Sparse)"), "{shown}");
    assert!(!shown.contains("-- offsets buffer:"), "{shown}");
    let mut boxed: Box<dyn Array> = Box::new(union);
    boxed.shrink_to_fit();
    assert_eq!(boxed.len(), ROWS);
}
