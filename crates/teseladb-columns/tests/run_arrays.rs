//! Run-end encoded columns and their typed views (025 T043, T212): the field of the run ends, physical indices out
//! of range refused with their index, a typed view that answers as the column it views, and spare capacity given
//! back — as the original's run arrays answer.

use teseladb_columns::array::{Array, RunArray, StringArray};
use teseladb_columns::datatypes::{DataType, Int32Type};

fn runs() -> RunArray<Int32Type> {
    vec![Some("a"), Some("a"), None, Some("b"), Some("b"), Some("b")].into_iter().collect()
}

#[test]
fn a_run_array_names_its_run_ends_and_refuses_indices_past_its_end() {
    let array = runs();
    assert_eq!(array.run_ends_field().data_type(), &DataType::Int32);
    assert_eq!(array.get_physical_indices(&[0_u32, 2, 5]).expect("in range"), vec![0, 1, 2]);
    let error = array.get_physical_indices(&[1_u32, 9]).expect_err("past the end").to_string();
    assert!(error.contains("Logical index 9 is out of bounds"), "{error}");
    let empty = array.slice(0, 0);
    assert!(!empty.is_nullable());
    let mut boxed: Box<dyn Array> = Box::new(array);
    boxed.shrink_to_fit();
    assert_eq!(boxed.len(), 6);
}

#[test]
fn a_typed_view_answers_as_the_column_it_views() {
    let array = runs();
    let typed = array.downcast::<StringArray>().expect("texts");
    let copy = typed;
    let view: &dyn Array = &copy;
    assert_eq!(view.len(), 6);
    assert_eq!(view.to_data(), array.to_data());
    assert_eq!(view.slice(1, 3).len(), 3);
    assert_eq!(view.logical_null_count(), array.logical_null_count());
    assert_eq!(view.logical_null_count(), 1);
    assert_eq!(view.get_buffer_memory_size(), array.get_buffer_memory_size());
    assert_eq!(view.get_array_memory_size(), array.get_array_memory_size());
    assert!(format!("{copy:?}").starts_with("TypedRunArray("));
    let data = copy.into_data();
    assert_eq!(data.len(), 6);
    let values: Vec<Option<&str>> = copy.into_iter().collect();
    assert_eq!(values[2], None);
}
