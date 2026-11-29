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

mod arrays {
    use std::rc::Rc;

    use teseladb_columns::array::builder::{Int64Builder, ListBuilder, StringDictionaryBuilder};
    use teseladb_columns::array::types::Int32Type;
    use teseladb_columns::array::{
        Array, ArrayRef, BinaryArray, BooleanArray, Decimal128Array, FixedSizeBinaryArray,
        Float64Array, Int64Array, RecordBatch, StringArray, StructArray, TimestampMillisecondArray,
    };
    use teseladb_columns::schema::{DataType, Field, Schema, TimeUnit};
    use teseladb_columns::time::NaiveDate;

    #[test]
    fn an_array_of_each_type_of_a_collection_holds_its_values_and_its_nulls() {
        let integers = Int64Array::from(vec![Some(1), None, Some(3)]);
        assert_eq!((integers.len(), integers.null_count(), integers.value(2)), (3, 1, 3));
        assert!(integers.is_null(1) && integers.is_valid(0));

        let doubles = Float64Array::from(vec![1.5, 2.5]);
        assert_eq!((&doubles.values()[..], doubles.null_count()), (&[1.5, 2.5][..], 0));

        let texts = StringArray::from(vec![Some("a"), None, Some("ccc")]);
        assert_eq!((texts.value(0), texts.value(2), texts.is_null(1)), ("a", "ccc", true));
        assert_eq!(texts.value_offsets(), &[0, 1, 1, 4]);

        let flags = BooleanArray::from(vec![Some(true), None, Some(false)]);
        assert_eq!((flags.true_count(), flags.false_count(), flags.null_count()), (1, 1, 1));

        let stamps =
            TimestampMillisecondArray::from(vec![0, 1_709_211_845_123]).with_timezone("UTC");
        assert_eq!(
            stamps.data_type(),
            &DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()))
        );
        let noon = NaiveDate::from_ymd_opt(2024, 2, 29)
            .and_then(|date| date.and_hms_milli_opt(13, 4, 5, 123));
        assert_eq!(stamps.value_as_datetime(1), noon);

        let ids = FixedSizeBinaryArray::try_from_iter([[1_u8; 12], [2; 12]].into_iter())
            .expect("values of one width");
        assert_eq!((ids.value_length(), ids.value(1)), (12, &[2_u8; 12][..]));

        let decimals = Decimal128Array::from(vec![123_456_i128])
            .with_precision_and_scale(34, 2)
            .expect("34 digits");
        assert_eq!(
            (decimals.data_type(), decimals.value_as_string(0)),
            (&DataType::Decimal128(34, 2), "1234.56".to_string())
        );

        let binaries = BinaryArray::from(vec![Some(&b"ab"[..]), None]);
        assert_eq!((binaries.value(0), binaries.is_null(1)), (&b"ab"[..], true));
    }

    #[test]
    fn a_slice_of_an_array_shares_its_values() {
        let whole = Int64Array::from(vec![Some(1), Some(2), None, Some(4)]);
        let part = whole.slice(1, 3);
        assert_eq!((part.len(), part.null_count(), part.value(0)), (3, 1, 2));
        assert_eq!(
            part.values().inner().as_ptr(),
            whole.values().inner().as_ptr().wrapping_add(size_of::<i64>())
        );
        let shared: ArrayRef = Rc::new(whole);
        let again = Rc::clone(&shared);
        assert_eq!((Rc::strong_count(&shared), again.len()), (2, 4));
        assert_eq!(shared.slice(1, 3).to_data(), part.to_data());
    }

    #[test]
    fn a_list_and_a_struct_hold_other_arrays() {
        let mut lists = ListBuilder::new(Int64Builder::new());
        lists.append_value([Some(1), Some(2)]);
        lists.append_null();
        lists.append_value([None, Some(4), Some(5)]);
        let lists = lists.finish();
        assert_eq!((lists.len(), lists.null_count(), lists.value_length(2)), (3, 1, 3));
        assert_eq!(lists.value(0).to_data(), Int64Array::from(vec![1, 2]).to_data());

        let names: ArrayRef = Rc::new(StringArray::from(vec!["Ada", "Alan"]));
        let years: ArrayRef = Rc::new(Int64Array::from(vec![1815, 1912]));
        let people = StructArray::from(vec![
            (Rc::new(Field::new("name", DataType::Utf8, false)), names),
            (Rc::new(Field::new("born", DataType::Int64, false)), Rc::clone(&years)),
        ]);
        assert_eq!((people.len(), people.num_columns()), (2, 2));
        assert!(Rc::ptr_eq(people.column(1), &years));
        assert_eq!(people.column_by_name("name").map(|column| column.len()), Some(2));
    }

    #[test]
    fn a_dictionary_keeps_each_value_once() {
        let mut words = StringDictionaryBuilder::<Int32Type>::new();
        for word in ["red", "green", "red", "red", "green"] {
            words.append(word).expect("a key of 32 bits");
        }
        words.append_null();
        let words = words.finish();
        assert_eq!((words.len(), words.null_count(), words.values().len()), (6, 1, 2));
        assert_eq!(&words.keys().values()[..5], &[0, 1, 0, 0, 1]);
    }

    #[test]
    fn a_batch_is_columns_of_one_length_under_a_schema() {
        let schema = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int64, true),
            Field::new("t", DataType::Utf8, true),
        ]));
        let numbers: ArrayRef = Rc::new(Int64Array::from(vec![1, 2, 3]));
        let texts: ArrayRef = Rc::new(StringArray::from(vec!["a", "b", "c"]));
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![Rc::clone(&numbers), texts])
            .expect("columns of three rows");
        assert_eq!((batch.num_rows(), batch.num_columns()), (3, 2));
        assert!(Rc::ptr_eq(batch.column(0), &numbers));
        assert_eq!(batch.slice(1, 2).num_rows(), 2);
        let short: ArrayRef = Rc::new(StringArray::from(vec!["a"]));
        assert!(RecordBatch::try_new(schema, vec![numbers, short]).is_err());
    }
}
