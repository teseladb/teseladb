//! The row format (025 T043, T212): columns of other lengths are refused, owned rows compare and hash as their
//! rows, large binaries and list views of empty lists come back as they went, and converters of nested types weigh
//! their parts.

use std::collections::HashSet;
use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, Int32Array, LargeBinaryArray, ListViewArray, StructArray,
};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, Field, Fields};
use teseladb_columns::row::{RowConverter, SortField};

#[test]
fn columns_of_other_lengths_are_refused() {
    let converter =
        RowConverter::new(vec![SortField::new(DataType::Int32), SortField::new(DataType::Int32)])
            .expect("integers");
    let two: ArrayRef = Rc::new(Int32Array::from(vec![1, 2]));
    let three: ArrayRef = Rc::new(Int32Array::from(vec![1, 2, 3]));
    let error = converter.convert_columns(&[two, three]).expect_err("other lengths");
    assert!(error.to_string().contains("must all have the same length"), "{error}");
}

#[test]
fn owned_rows_compare_hash_and_show_their_bytes_as_their_rows() {
    let converter = RowConverter::new(vec![SortField::new(DataType::Int32)]).expect("integers");
    let column: ArrayRef = Rc::new(Int32Array::from(vec![3, 1, 3]));
    let rows = converter.convert_columns(&[column]).expect("rows");
    let (first, second, third) = (rows.row(0).owned(), rows.row(1).owned(), rows.row(2).owned());
    assert!(first == third && first != second);
    assert!(second < first);
    assert_eq!(first.as_ref(), rows.row(0).data());
    let distinct: HashSet<_> = [first, second, third].into_iter().collect();
    assert_eq!(distinct.len(), 2);
}

#[test]
fn large_binaries_and_list_views_of_empty_lists_come_back_as_they_went() {
    let large: ArrayRef = Rc::new(LargeBinaryArray::from(vec![Some(b"ab".as_slice()), None]));
    let converter = RowConverter::new(vec![SortField::new(DataType::LargeBinary)]).expect("bytes");
    let rows = converter.convert_columns(&[Rc::clone(&large)]).expect("rows");
    let back = converter.convert_rows(rows.iter()).expect("columns");
    assert_eq!(back[0].to_data(), large.to_data());

    let field = Rc::new(Field::new_list_field(DataType::Int32, true));
    let values: ArrayRef = Rc::new(Int32Array::from(Vec::<i32>::new()));
    let empty_lists = ListViewArray::new(
        Rc::clone(&field),
        ScalarBuffer::from(vec![0_i32, 0]),
        ScalarBuffer::from(vec![0_i32, 0]),
        Rc::clone(&values),
        None,
    );
    let no_lists = ListViewArray::new(
        Rc::clone(&field),
        ScalarBuffer::from(Vec::<i32>::new()),
        ScalarBuffer::from(Vec::<i32>::new()),
        values,
        None,
    );
    let views = RowConverter::new(vec![SortField::new(empty_lists.data_type().clone())])
        .expect("list views");
    for column in [empty_lists, no_lists] {
        let rows = views.convert_columns(&[Rc::new(column.clone()) as ArrayRef]).expect("rows");
        assert_eq!(rows.num_rows(), column.len());
    }
}

#[test]
fn converters_of_structs_weigh_more_than_their_shape() {
    let fields = Fields::from(vec![Field::new("a", DataType::Int32, true)]);
    let converter =
        RowConverter::new(vec![SortField::new(DataType::Struct(fields.clone()))]).expect("structs");
    let rows = converter
        .convert_columns(&[Rc::new(StructArray::new(
            fields,
            vec![Rc::new(Int32Array::from(vec![1])) as ArrayRef],
            None,
        )) as ArrayRef])
        .expect("rows");
    assert_eq!(rows.num_rows(), 1);
    assert!(converter.size() > 0);
    let descending = SortField::new_with_options(
        DataType::Int32,
        SortOptions { descending: true, nulls_first: false },
    );
    assert!(descending.size() > 0);
}
