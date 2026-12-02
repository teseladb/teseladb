//! Arrays of byte views: the bytes they count with and without nulls, their spare memory given back, and builders
//! made by default.

use teseladb_columns::array::builder::{BinaryViewBuilder, StringViewBuilder};
use teseladb_columns::array::{Array, StringViewArray};

#[test]
fn byte_views_count_their_bytes_give_back_spare_memory_and_start_at_offset_zero() {
    let long = "a payload longer than twelve bytes";
    let mut array = StringViewArray::from_iter_values(["hello", long]);
    assert_eq!(array.total_bytes_len(), 5 + long.len());
    array.shrink_to_fit();
    assert_eq!(array.offset(), 0);
    assert_eq!(array.iter().collect::<Vec<_>>(), [Some("hello"), Some(long)]);
    let with_null = StringViewArray::from_iter(vec![Some("hello"), None, Some(long)]);
    assert_eq!(with_null.total_bytes_len(), 5 + long.len());
}

#[test]
fn view_builders_made_by_default_start_empty() {
    let mut texts = StringViewBuilder::default();
    texts.append_value("x");
    assert_eq!(texts.finish().len(), 1);
    let mut bytes = BinaryViewBuilder::default();
    bytes.append_null();
    let finished = bytes.finish();
    assert_eq!((finished.len(), finished.null_count()), (1, 1));
}
