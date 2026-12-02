//! Edges of fields and schemas (025 T043, T212), as the original's schema answers them: a dictionary field prints
//! its id, merging equal metadata or unions whose same field has another type id, a field with another name is not
//! contained, and leaves of large lists kept or left out.

use std::rc::Rc;

use teseladb_columns::schema::{DataType, Field, Fields, UnionFields, UnionMode};

#[test]
#[expect(deprecated, reason = "the dictionary id is what is printed")]
fn a_dictionary_field_prints_its_id() {
    let dictionary = DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8));
    let field = Field::new_dict("d", dictionary, true, 7, false);
    assert!(format!("{field:?}").contains("dict_id: 7"), "{field:?}");
}

#[test]
fn merging_a_field_keeps_metadata_of_equal_values() {
    let with = |value: &str| Field::new("a", DataType::Int32, true).with_metadata([("k", value)]);
    let mut field = with("v");
    field.try_merge(&with("v")).expect("the same value");
    assert_eq!(field.metadata().len(), 1);
    assert!(field.try_merge(&with("w")).is_err());
}

#[test]
fn merging_unions_refuses_a_field_under_another_type_id() {
    let union = |id: i8| {
        Field::new_union(
            "u",
            vec![id],
            vec![Field::new("a", DataType::Int32, true)],
            UnionMode::Sparse,
        )
    };
    let mut field = union(0);
    let error = field.try_merge(&union(1)).expect_err("another type id");
    assert!(error.to_string().contains("type_id"), "{error}");
    field.try_merge(&union(0)).expect("the same type id");
    let fields = UnionFields::try_new(vec![0], vec![Field::new("a", DataType::Int32, true)])
        .expect("fields");
    assert_eq!(field.data_type(), &DataType::Union(fields, UnionMode::Sparse));
}

#[test]
fn a_field_of_another_name_is_not_contained() {
    let a = Field::new("a", DataType::Int32, true);
    assert!(!a.contains(&Field::new("b", DataType::Int32, true)));
    assert!(a.contains(&Field::new("a", DataType::Int32, false)));
}

#[test]
fn leaves_of_large_lists_are_kept_or_left_out_with_their_list() {
    let fields = Fields::from(vec![
        Field::new_large_list("l", Rc::new(Field::new_list_field(DataType::Int32, true)), true),
        Field::new("i", DataType::Int32, true),
    ]);
    let only_list = fields.filter_leaves(|leaf, _| leaf == 0);
    assert_eq!(only_list.len(), 1);
    assert_eq!(only_list[0].name(), "l");
    let only_int = fields.filter_leaves(|leaf, _| leaf == 1);
    assert_eq!(only_int.len(), 1);
    assert_eq!(only_int[0].name(), "i");
}
