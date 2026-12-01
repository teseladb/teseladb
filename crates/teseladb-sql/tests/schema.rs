//! The SQL schema of a collection (025 FR-019, FR-020, contracts/schema-catalog.md): its three origins in their
//! order, the types of the validator, the rule of the sample, the table of types, one proposal for two statements
//! at once and a new sample when a column is missing, once a minute at most.

use teseladb_bson::types as bson;
use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Fields, TimeUnit};
use teseladb_sql::catalog::{RESAMPLE_INTERVAL_MS, TableName, proposal_id, should_resample};
use teseladb_sql::infer::sample_schema;
use teseladb_sql::schema::{DOC_COLUMN, ID_COLUMN, SchemaError, Source, SqlSchema, choose};
use teseladb_sql::types::column_type;

fn doc(pairs: Vec<(&str, Value)>) -> Document {
    let mut document = Document::new();
    for (key, value) in pairs {
        document.insert(key, value);
    }
    document
}

fn property(bson_type: &str) -> Value {
    Value::Document(doc(vec![("bsonType", Value::String(bson_type.into()))]))
}

fn json_schema(properties: Vec<(&str, Value)>) -> Document {
    doc(vec![
        ("bsonType", Value::String("object".into())),
        ("properties", Value::Document(doc(properties))),
    ])
}

fn field<'a>(schema: &'a SqlSchema, name: &str) -> Option<&'a Field> {
    schema.columns.iter().find(|f| f.name() == name)
}

#[test]
fn each_type_of_a_document_has_its_column_type() {
    let timestamp = DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()));
    for (code, expected) in [
        (bson::INT32, Some(DataType::Int64)),
        (bson::INT64, Some(DataType::Int64)),
        (bson::DOUBLE, Some(DataType::Float64)),
        (bson::STRING, Some(DataType::Utf8)),
        (bson::BOOLEAN, Some(DataType::Boolean)),
        (bson::DATE_TIME, Some(timestamp)),
        (bson::OBJECT_ID, Some(DataType::FixedSizeBinary(12))),
        (bson::DECIMAL128, Some(DataType::Utf8)),
        (bson::BINARY, Some(DataType::Binary)),
        (bson::TIMESTAMP, None),
        (bson::REGEX, None),
        (bson::JAVASCRIPT, None),
        (bson::MIN_KEY, None),
        (bson::MAX_KEY, None),
        (bson::SYMBOL, None),
        (bson::DB_POINTER, None),
    ] {
        assert_eq!(column_type(code), expected, "type {code:#x}");
    }
}

#[test]
fn a_decimal_s_scale_goes_from_zero_to_its_precision() {
    let decimal = |scale: i32| {
        let total = doc(vec![
            ("bsonType", Value::String("decimal".into())),
            ("scale", Value::Int32(scale)),
        ]);
        SqlSchema::from_json_schema(
            &json_schema(vec![("total", Value::Document(total))]),
            Source::Declared,
        )
    };
    for scale in [0, 38] {
        let schema = decimal(scale).unwrap();
        let expected = DataType::Decimal128(38, i8::try_from(scale).unwrap());
        assert_eq!(field(&schema, "total").map(Field::data_type), Some(&expected));
    }
    // The archive's files cannot write a negative scale nor one over the precision.
    for scale in [-1, 39, 127] {
        let refused = decimal(scale);
        assert!(matches!(refused, Err(SchemaError::BadValue(_))), "scale {scale}: {refused:?}");
    }
}

#[test]
fn the_validator_gives_each_property_its_type() -> Result<(), SchemaError> {
    let address = json_schema(vec![("city", property("string"))]);
    let lines = doc(vec![
        ("bsonType", Value::String("array".into())),
        ("items", Value::Document(doc(vec![("bsonType", Value::String("int".into()))]))),
    ]);
    let total =
        doc(vec![("bsonType", Value::String("decimal".into())), ("scale", Value::Int32(2))]);
    let schema = SqlSchema::from_json_schema(
        &json_schema(vec![
            ("name", property("string")),
            ("price", property("decimal")),
            ("total", Value::Document(total)),
            ("address", Value::Document(address)),
            ("lines", Value::Document(lines)),
            ("when", property("date")),
        ]),
        Source::Validator,
    )?;
    assert_eq!(schema.source, Source::Validator);
    assert_eq!(field(&schema, "name").map(Field::data_type), Some(&DataType::Utf8));
    assert_eq!(
        field(&schema, "price").map(Field::data_type),
        Some(&DataType::Utf8),
        "a decimal without scale"
    );
    assert_eq!(field(&schema, "total").map(Field::data_type), Some(&DataType::Decimal128(38, 2)));
    assert_eq!(
        field(&schema, "address").map(Field::data_type),
        Some(&DataType::Struct(Fields::from(vec![Field::new("city", DataType::Utf8, true)])))
    );
    assert_eq!(
        field(&schema, "lines").map(Field::data_type),
        Some(&DataType::new_list(DataType::Int64, true))
    );
    // A property with several types follows the rule of the sample.
    let several = doc(vec![(
        "bsonType",
        Value::Array(vec![Value::String("int".into()), Value::String("double".into())]),
    )]);
    let mixed = SqlSchema::from_json_schema(
        &json_schema(vec![("n", Value::Document(several))]),
        Source::Validator,
    )?;
    assert_eq!(field(&mixed, "n").map(Field::data_type), Some(&DataType::Float64));
    // A type the table does not have is refused when it is declared.
    let unknown = SqlSchema::from_json_schema(
        &json_schema(vec![("x", property("pokemon"))]),
        Source::Declared,
    );
    assert!(matches!(unknown, Err(SchemaError::BadValue(_))), "{unknown:?}");
    Ok(())
}

#[test]
fn a_sampled_field_takes_the_type_all_its_values_have() {
    let samples = vec![
        doc(vec![
            ("n", Value::Int32(1)),
            ("x", Value::Int32(1)),
            ("t", Value::String("a".into())),
            ("s", Value::String("a".into())),
            ("only_null", Value::Null),
            ("sub", Value::Document(doc(vec![("k", Value::Boolean(true))]))),
            ("list", Value::Array(vec![Value::Int64(1), Value::Int32(2)])),
        ]),
        doc(vec![
            ("n", Value::Int64(2)),
            ("x", Value::Double(1.5)),
            ("t", Value::Int32(7)),
            ("s", Value::Boolean(true)),
            ("only_null", Value::Null),
        ]),
    ];
    let schema = sample_schema(&samples);
    assert_eq!(schema.source, Source::Sampled);
    assert_eq!(field(&schema, "n").map(Field::data_type), Some(&DataType::Int64));
    assert_eq!(
        field(&schema, "x").map(Field::data_type),
        Some(&DataType::Float64),
        "numbers of several types"
    );
    assert_eq!(
        field(&schema, "t").map(Field::data_type),
        Some(&DataType::Utf8),
        "texts and numbers"
    );
    assert_eq!(field(&schema, "s"), None, "texts and flags: read only through _doc");
    assert_eq!(field(&schema, "only_null"), None, "no value to take a type from");
    assert_eq!(
        field(&schema, "sub").map(Field::data_type),
        Some(&DataType::Struct(Fields::from(vec![Field::new("k", DataType::Boolean, true)])))
    );
    assert_eq!(
        field(&schema, "list").map(Field::data_type),
        Some(&DataType::new_list(DataType::Int64, true))
    );
}

#[test]
fn every_table_has_its_id_and_its_document() {
    let sampled =
        sample_schema(&[doc(vec![("_id", Value::ObjectId([1; 12])), ("a", Value::Int32(1))])]);
    let table = sampled.table_schema();
    let names: Vec<&str> = table.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, vec![ID_COLUMN, "a", DOC_COLUMN]);
    assert_eq!(
        table.field(0).data_type(),
        &DataType::FixedSizeBinary(12),
        "_id with the type of its values"
    );
    assert_eq!(table.field(2).data_type(), &DataType::Binary, "the whole document as BSON");
    // Without an _id among the sampled fields the column is still there.
    let no_id = sample_schema(&[doc(vec![("a", Value::Int32(1))])]).table_schema();
    assert_eq!(no_id.field(0).name(), ID_COLUMN);
}

#[test]
fn the_declared_schema_comes_first_then_the_validator_then_the_sample() -> Result<(), SchemaError> {
    let declared =
        SqlSchema::from_json_schema(&json_schema(vec![("a", property("int"))]), Source::Declared)?;
    let validator = SqlSchema::from_json_schema(
        &json_schema(vec![("a", property("string"))]),
        Source::Validator,
    )?;
    let sampled = sample_schema(&[doc(vec![("a", Value::Double(1.0))])]);
    let pick = |d: Option<&SqlSchema>, v: Option<&SqlSchema>, s: Option<&SqlSchema>| {
        choose(d.cloned(), v.cloned(), s.cloned()).map(|schema| schema.source)
    };
    assert_eq!(pick(Some(&declared), Some(&validator), Some(&sampled)), Some(Source::Declared));
    assert_eq!(pick(None, Some(&validator), Some(&sampled)), Some(Source::Validator));
    assert_eq!(pick(None, None, Some(&sampled)), Some(Source::Sampled));
    assert_eq!(pick(None, None, None), None);
    Ok(())
}

#[test]
fn two_statements_at_once_propose_one_record() {
    // The proposal is idempotent: its identifier comes from the collection and the version it expects to find.
    assert_eq!(proposal_id("c-42", 3), proposal_id("c-42", 3));
    assert_ne!(proposal_id("c-42", 3), proposal_id("c-42", 4));
    assert_ne!(proposal_id("c-42", 3), proposal_id("c-43", 3));
}

#[test]
fn a_missing_column_samples_again_once_a_minute_at_most() {
    let sampled_at = 1_000_000;
    assert!(!should_resample(Some(sampled_at), sampled_at + 1, false), "no missing column");
    assert!(
        !should_resample(Some(sampled_at), sampled_at + RESAMPLE_INTERVAL_MS - 1, true),
        "within the minute"
    );
    assert!(should_resample(Some(sampled_at), sampled_at + RESAMPLE_INTERVAL_MS, true));
    assert!(should_resample(None, sampled_at, true), "never sampled");
    assert_eq!(RESAMPLE_INTERVAL_MS, 60_000);
}

#[test]
fn a_table_is_a_collection_of_a_database_or_of_the_session_s() {
    assert_eq!(
        TableName::resolve(&["shop", "orders"], "other"),
        Some(TableName::new("shop", "orders"))
    );
    assert_eq!(TableName::resolve(&["orders"], "shop"), Some(TableName::new("shop", "orders")));
    assert_eq!(
        TableName::resolve(&["Orders"], "shop"),
        Some(TableName::new("shop", "Orders")),
        "case is kept"
    );
    assert_eq!(TableName::resolve(&["a", "b", "c"], "shop"), None);
    assert_eq!(TableName::new("shop", "orders").namespace(), "shop.orders");
}

fn several(names: &[&str]) -> Value {
    let names = names.iter().map(|name| Value::String((*name).into())).collect();
    Value::Document(doc(vec![("bsonType", Value::Array(names))]))
}

#[test]
fn a_validator_property_that_may_be_null_takes_the_type_of_its_other_values()
-> Result<(), SchemaError> {
    let schema = SqlSchema::from_json_schema(
        &json_schema(vec![
            ("name", several(&["string", "null"])),
            ("n", several(&["int", "long", "null"])),
            ("x", several(&["decimal", "int"])),
            ("d", several(&["decimal", "string"])),
            ("only_null", property("null")),
            ("code", property("javascriptWithScope")),
        ]),
        Source::Validator,
    )?;
    assert_eq!(field(&schema, "name").map(Field::data_type), Some(&DataType::Utf8));
    assert_eq!(field(&schema, "n").map(Field::data_type), Some(&DataType::Int64));
    assert_eq!(
        field(&schema, "x").map(Field::data_type),
        Some(&DataType::Float64),
        "a decimal among numbers, as a sample takes it"
    );
    assert_eq!(field(&schema, "d").map(Field::data_type), Some(&DataType::Utf8));
    assert_eq!(field(&schema, "only_null"), None, "no type to take");
    assert_eq!(field(&schema, "code"), None, "code with scope is read through _doc");
    Ok(())
}

fn decimal(text: &str) -> Value {
    Value::Decimal128(text.parse::<teseladb_bson::Decimal128>().expect("a decimal"))
}

#[test]
fn a_sampled_field_of_documents_and_scalars_or_of_arrays_and_scalars_has_no_column() {
    let samples = vec![
        doc(vec![
            ("mixed_doc", Value::Document(doc(vec![("k", Value::Int32(1))]))),
            ("mixed_list", Value::Array(vec![Value::Int32(1)])),
            ("doc_and_list", Value::Document(doc(vec![("k", Value::Int32(1))]))),
        ]),
        doc(vec![
            ("mixed_doc", Value::Int32(2)),
            ("mixed_list", Value::String("x".into())),
            ("doc_and_list", Value::Array(vec![Value::Int32(1)])),
        ]),
    ];
    let schema = sample_schema(&samples);
    assert_eq!(field(&schema, "mixed_doc"), None);
    assert_eq!(field(&schema, "mixed_list"), None);
    assert_eq!(field(&schema, "doc_and_list"), None);
}

#[test]
fn a_sampled_field_with_a_value_of_no_column_type_has_no_column() {
    let samples = vec![
        doc(vec![("t", Value::Timestamp { time: 1, increment: 1 })]),
        doc(vec![("t", Value::Int32(1))]),
    ];
    assert_eq!(field(&sample_schema(&samples), "t"), None);
    let only = sample_schema(&[doc(vec![("r", Value::Timestamp { time: 1, increment: 1 })])]);
    assert_eq!(field(&only, "r"), None);
}

#[test]
fn an_array_of_nulls_or_with_no_elements_has_no_column_and_a_list_of_lists_nests() {
    let samples = vec![doc(vec![
        ("nulls", Value::Array(vec![Value::Null, Value::Undefined])),
        ("empty", Value::Array(Vec::new())),
        ("nested", Value::Array(vec![Value::Array(vec![Value::Double(1.5)])])),
    ])];
    let schema = sample_schema(&samples);
    assert_eq!(field(&schema, "nulls"), None);
    assert_eq!(field(&schema, "empty"), None);
    let inner = DataType::new_list(DataType::Float64, true);
    assert_eq!(
        field(&schema, "nested").map(Field::data_type),
        Some(&DataType::new_list(inner, true))
    );
}

#[test]
fn the_fields_of_a_sampled_subdocument_without_a_column_are_left_out_of_its_struct() {
    let samples = vec![
        doc(vec![(
            "sub",
            Value::Document(doc(vec![("a", Value::Int32(1)), ("b", Value::Boolean(true))])),
        )]),
        doc(vec![(
            "sub",
            Value::Document(doc(vec![("b", Value::String("x".into())), ("c", Value::Null)])),
        )]),
    ];
    let schema = sample_schema(&samples);
    assert_eq!(
        field(&schema, "sub").map(Field::data_type),
        Some(&DataType::Struct(Fields::from(vec![Field::new("a", DataType::Int64, true)]))),
        "b mixes a flag and a text; c has no value"
    );
}

#[test]
fn a_sampled_decimal_is_a_text_alone_or_with_texts_a_double_with_numbers_and_nothing_with_flags() {
    let field_of = |values: Vec<Value>| {
        let samples: Vec<Document> = values.into_iter().map(|v| doc(vec![("d", v)])).collect();
        field(&sample_schema(&samples), "d").map(|f| f.data_type().clone())
    };
    assert_eq!(field_of(vec![decimal("1.5")]), Some(DataType::Utf8));
    assert_eq!(field_of(vec![decimal("1.5"), Value::Int64(2)]), Some(DataType::Float64));
    assert_eq!(
        field_of(vec![decimal("1.5"), Value::String("a".into()), Value::Int32(3)]),
        Some(DataType::Utf8)
    );
    assert_eq!(field_of(vec![decimal("1.5"), Value::Boolean(true)]), None);
}

#[test]
fn an_empty_sample_has_only_the_id_and_the_document() {
    let table = sample_schema(&[]).table_schema();
    let names: Vec<&str> = table.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, vec![ID_COLUMN, DOC_COLUMN]);
}

#[test]
fn dates_and_numbers_have_no_common_column() {
    let samples = vec![doc(vec![("w", Value::DateTime(0))]), doc(vec![("w", Value::Int32(1))])];
    assert_eq!(field(&sample_schema(&samples), "w"), None, "a date is no number nor a text");
}

#[test]
fn each_source_has_the_name_sql_get_schema_answers() {
    let names: Vec<&str> =
        [Source::Declared, Source::Validator, Source::Sampled].map(Source::name).to_vec();
    assert_eq!(names, vec!["declared", "validator", "sampled"]);
}

#[test]
fn a_schema_without_properties_has_no_columns() {
    let schema = SqlSchema::from_json_schema(
        &doc(vec![("bsonType", Value::String("object".into()))]),
        Source::Declared,
    )
    .unwrap();
    assert!(schema.columns.is_empty());
}

#[test]
fn properties_that_are_not_documents_are_refused_with_bad_value() {
    let not_a_document = doc(vec![("properties", Value::Int32(1))]);
    let error = SqlSchema::from_json_schema(&not_a_document, Source::Declared).unwrap_err();
    assert_eq!(error, SchemaError::BadValue("properties is not a document".to_owned()));
    assert_eq!(error.to_string(), "properties is not a document");
    let property_not_a_document = json_schema(vec![("total", Value::Int32(1))]);
    let error =
        SqlSchema::from_json_schema(&property_not_a_document, Source::Validator).unwrap_err();
    assert_eq!(error.to_string(), "the property total is not a document");
}
