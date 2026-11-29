//! Tests of the schema and the arrays as the node uses them: fields and schemas shared within one thread, the
//! types a collection's fields take (025 FR-020) and the arrays that hold their values.

use std::rc::Rc;

use teseladb_columns::schema::{ArrowError, DataType, Field, FieldRef, Fields, Schema, TimeUnit};

/// The types the fields of a collection take, as FR-020 lists them.
fn collection_types() -> Vec<DataType> {
    let nested = Fields::from(vec![
        Field::new("street", DataType::Utf8, true),
        Field::new("zip", DataType::Int64, true),
    ]);
    vec![
        DataType::Int64,
        DataType::Float64,
        DataType::Utf8,
        DataType::Boolean,
        DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())),
        DataType::FixedSizeBinary(12),
        DataType::Decimal128(34, 6),
        DataType::Struct(nested),
        DataType::List(Rc::new(Field::new_list_field(DataType::Float64, true))),
        DataType::Binary,
    ]
}

#[test]
fn a_schema_shares_its_fields_without_copying_them() {
    let id: FieldRef = Rc::new(Field::new("_id", DataType::FixedSizeBinary(12), false));
    let schema = Schema::new(vec![id.clone(), Rc::new(Field::new("name", DataType::Utf8, true))]);
    assert!(Rc::ptr_eq(&schema.fields()[0], &id));
    assert_eq!(Rc::strong_count(&id), 2);
    let projected = schema.project(&[0]).expect("the first field is there");
    assert!(Rc::ptr_eq(&projected.fields()[0], &id));
    assert_eq!(Rc::strong_count(&id), 3);
}

#[test]
fn a_field_is_found_by_its_name_or_said_to_be_missing() {
    let schema = Schema::new(vec![
        Field::new("_id", DataType::FixedSizeBinary(12), false),
        Field::new("n", DataType::Int64, true),
    ]);
    assert_eq!(schema.index_of("n").ok(), Some(1));
    assert_eq!(schema.field_with_name("_id").map(|f| f.is_nullable()).ok(), Some(false));
    match schema.index_of("missing") {
        Err(ArrowError::SchemaError(message)) => {
            assert!(
                message.contains("missing") && message.contains("_id") && message.contains("n"),
                "{message}"
            )
        }
        other => panic!("a field that is not there was found: {other:?}"),
    }
}

#[test]
fn every_type_of_a_collection_is_written_and_read_back() {
    for data_type in collection_types() {
        let written = data_type.to_string();
        assert_eq!(written.parse::<DataType>().ok(), Some(data_type), "{written}");
    }
}

#[test]
fn the_types_of_a_collection_say_what_they_are() {
    let types = collection_types();
    assert!(
        types[0].is_integer()
            && types[1].is_floating()
            && types[0].is_numeric()
            && !types[2].is_numeric()
    );
    assert!(
        types[4].is_temporal()
            && types[7].is_nested()
            && types[8].is_nested()
            && !types[9].is_nested()
    );
    assert_eq!(types[5].primitive_width(), None);
    assert_eq!((types[0].primitive_width(), types[6].primitive_width()), (Some(8), Some(16)));
}

#[test]
fn two_schemas_merge_when_their_fields_agree() {
    let one = Schema::new(vec![Field::new("a", DataType::Int64, false)]);
    let other = Schema::new(vec![
        Field::new("a", DataType::Int64, true),
        Field::new("b", DataType::Utf8, true),
    ]);
    let merged = Schema::try_merge([one.clone(), other]).expect("the fields agree");
    assert_eq!(merged.fields().len(), 2);
    assert!(merged.field(0).is_nullable());
    let clash = Schema::new(vec![Field::new("a", DataType::Utf8, false)]);
    assert!(matches!(Schema::try_merge([one, clash]), Err(ArrowError::SchemaError(_))));
}

mod data {
    use teseladb_columns::buffer::{Buffer, NullBuffer};
    use teseladb_columns::data::ArrayData;
    use teseladb_columns::data::transform::MutableArrayData;
    use teseladb_columns::schema::{ArrowError, DataType};

    fn integers(values: &[i64], valid: Option<&[bool]>) -> ArrayData {
        ArrayData::builder(DataType::Int64)
            .len(values.len())
            .add_buffer(Buffer::from_slice_ref(values))
            .nulls(valid.map(|valid| NullBuffer::from(valid.to_vec())))
            .build()
            .expect("as many values as the length says")
    }

    #[test]
    fn the_data_of_an_array_is_checked_when_it_is_built() {
        let values = Buffer::from_slice_ref([1_i64, 2, 3]);
        let data = ArrayData::try_new(DataType::Int64, 3, None, 0, vec![values.clone()], vec![])
            .expect("three values of eight bytes");
        assert_eq!((data.len(), data.null_count()), (3, 0));
        let short = ArrayData::try_new(DataType::Int64, 4, None, 0, vec![values], vec![]);
        assert!(matches!(short, Err(ArrowError::InvalidArgumentError(_))), "{short:?}");
    }

    #[test]
    fn a_slice_of_data_shares_the_buffers_of_the_whole() {
        let data = integers(&[1, 2, 3], None);
        let part = data.slice(1, 2);
        assert_eq!(part.buffers()[0].as_ptr(), data.buffers()[0].as_ptr());
        assert_eq!((part.offset(), part.len()), (1, 2));
        assert_eq!(part, integers(&[2, 3], None));
        assert_ne!(part, data);
    }

    #[test]
    fn data_is_put_together_from_pieces_of_other_data() {
        let one = integers(&[1, 2, 3], Some(&[true, false, true]));
        let other = integers(&[10, 20], None);
        let mut pieces = MutableArrayData::new(vec![&one, &other], true, 4);
        pieces.try_extend(0, 1, 3).expect("two values of the first");
        pieces.try_extend(1, 0, 1).expect("one value of the second");
        pieces.try_extend_nulls(1).expect("one null");
        let whole = pieces.freeze();
        assert_eq!((whole.len(), whole.null_count()), (4, 2));
        assert_eq!(whole, integers(&[0, 3, 10, 0], Some(&[false, true, true, false])));
    }
}
