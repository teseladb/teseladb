//! Arrays put together from pieces of others (`MutableArrayData`): list views take nulls as empty lists, run ends
//! that pass their type are refused inside and outside a struct, and the deprecated calls do what the checked ones do.

use std::rc::Rc;

use teseladb_columns::array::types::Int16Type;
use teseladb_columns::array::{
    Array, ArrayRef, Int16Array, Int32Array, Int64Array, ListViewArray, RunArray, StringArray,
    StructArray,
};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::data::transform::{Capacities, MutableArrayData};
use teseladb_columns::schema::{DataType, Field, Fields};

#[test]
fn list_views_take_nulls_as_empty_lists_at_offset_zero() {
    let values: ArrayRef = Rc::new(Int32Array::from(vec![1, 2, 3]));
    let field = Rc::new(Field::new_list_field(DataType::Int32, true));
    let offsets = ScalarBuffer::from(vec![0_i32, 1]);
    let sizes = ScalarBuffer::from(vec![1_i32, 2]);
    let view = ListViewArray::new(field, offsets, sizes, values, None);
    let data = view.to_data();
    let mut pieces = MutableArrayData::new(vec![&data], true, 4);
    pieces.try_extend(0, 0, 2).expect("both lists");
    pieces.try_extend_nulls(2).expect("two nulls");
    let whole = ListViewArray::from(pieces.freeze());
    assert_eq!((whole.len(), whole.null_count()), (4, 2));
    assert_eq!(whole.value_offsets(), &[0, 1, 0, 0]);
    assert_eq!(whole.value_sizes(), &[1, 2, 0, 0]);
}

/// A run array of `Int16` run ends `ends`, each run of its own value.
fn runs(ends: &[i16]) -> RunArray<Int16Type> {
    let values = Int64Array::from((0..ends.len() as i64).collect::<Vec<_>>());
    RunArray::<Int16Type>::try_new(&Int16Array::from(ends.to_vec()), &values).expect("runs")
}

#[test]
fn run_ends_past_their_type_are_refused_wherever_the_slice_starts_and_ends() {
    let data = runs(&[10, 20_000]).to_data();
    // A slice that covers the second run whole.
    let mut whole_runs = MutableArrayData::new(vec![&data], true, 2);
    whole_runs.try_extend(0, 0, 20_000).expect("one copy fits");
    let error = whole_runs.try_extend(0, 0, 20_000).unwrap_err();
    assert!(error.to_string().contains("run end overflow"), "{error}");
    // A slice that ends inside the second run.
    let mut cut = MutableArrayData::new(vec![&data], true, 2);
    cut.try_extend(0, 0, 20_000).expect("one copy fits");
    let error = cut.try_extend(0, 5, 19_000).unwrap_err();
    assert!(error.to_string().contains("run end overflow"), "{error}");
}

#[test]
fn a_struct_names_the_column_whose_runs_pass_their_type() {
    let column = runs(&[20_000]);
    let fields = Fields::from(vec![Field::new("r", column.data_type().clone(), true)]);
    let rows =
        StructArray::try_new(fields, vec![Rc::new(column) as ArrayRef], None).expect("a struct");
    let data = rows.to_data();
    let mut pieces = MutableArrayData::new(vec![&data], true, 2);
    pieces.try_extend(0, 0, 20_000).expect("one copy fits");
    let error = pieces.try_extend(0, 0, 20_000).unwrap_err();
    assert!(error.to_string().contains("struct column 0 (\"r\") failed"), "{error}");
    let error = pieces.try_extend_nulls(20_000).unwrap_err();
    assert!(error.to_string().contains("struct column 0 (\"r\") failed"), "{error}");
}

#[test]
#[expect(
    deprecated,
    reason = "the deprecated calls stay public; they must do what the checked ones do"
)]
fn a_struct_sized_without_child_capacities_and_the_deprecated_calls_build_the_same() {
    let texts: ArrayRef = Rc::new(StringArray::from(vec![Some("a"), None, Some("c")]));
    let fields = Fields::from(vec![Field::new("t", DataType::Utf8, true)]);
    let rows = StructArray::try_new(fields, vec![texts], None).expect("a struct");
    let data = rows.to_data();
    let mut pieces =
        MutableArrayData::with_capacities(vec![&data], true, Capacities::Struct(4, None));
    assert!(format!("{pieces:?}").starts_with("MutableArrayData"));
    pieces.extend(0, 0, 3);
    pieces.extend_nulls(1);
    let whole = StructArray::from(pieces.freeze());
    assert_eq!((whole.len(), whole.null_count()), (4, 1));
    let column = whole.column(0).as_any().downcast_ref::<StringArray>().expect("texts");
    assert_eq!(column.iter().collect::<Vec<_>>(), [Some("a"), None, Some("c"), None]);
}

#[test]
fn texts_sized_by_their_bytes_take_their_pieces() {
    for kind in [DataType::Utf8, DataType::LargeUtf8] {
        let texts = teseladb_columns::compute::cast(&StringArray::from(vec!["ab", "cd"]), &kind)
            .expect("a cast of texts");
        let data = texts.to_data();
        let mut pieces =
            MutableArrayData::with_capacities(vec![&data], false, Capacities::Binary(2, Some(4)));
        pieces.try_extend(0, 1, 2).expect("the second");
        pieces.try_extend(0, 0, 1).expect("the first");
        let whole = teseladb_columns::array::make_array(pieces.freeze());
        let back = teseladb_columns::compute::cast(&whole, &DataType::Utf8).expect("texts");
        let back = back.as_any().downcast_ref::<StringArray>().expect("texts");
        assert_eq!(back.iter().collect::<Vec<_>>(), [Some("cd"), Some("ab")], "{kind}");
    }
}
