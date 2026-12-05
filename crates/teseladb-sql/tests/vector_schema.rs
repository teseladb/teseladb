//! The vector type of SQL (026 FR-050, contracts/sql-vector.md, 025 contracts/schema-catalog.md): a field of BSON
//! vectors (binary subtype 9) or of arrays of numbers of one length is `VECTOR(n)`, a fixed-size list of Float32,
//! with the dimensions of its vector index or of `sqlSetSchema`.

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sql::infer::sample_schema;
use teseladb_sql::schema::{SchemaError, Source, SqlSchema, index_vector_dimensions};
use teseladb_sql::types::vector_type;

fn doc(pairs: Vec<(&str, Value)>) -> Document {
    let mut document = Document::new();
    for (key, value) in pairs {
        document.insert(key, value);
    }
    document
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

/// A BSON vector of float32 components.
fn float32_vector(components: &[f32]) -> Value {
    let mut bytes = vec![0x27, 0];
    components.iter().for_each(|c| bytes.extend_from_slice(&c.to_le_bytes()));
    Value::Binary { subtype: 9, bytes }
}

/// The definition of a `vectorSearch` index with these fields.
fn index(fields: Vec<Document>) -> Document {
    doc(vec![("fields", Value::Array(fields.into_iter().map(Value::Document).collect()))])
}

fn vector_field(path: &str, dimensions: Value) -> Document {
    doc(vec![
        ("type", Value::String("vector".into())),
        ("path", Value::String(path.into())),
        ("numDimensions", dimensions),
        ("similarity", Value::String("cosine".into())),
    ])
}

#[test]
fn vector_n_is_a_fixed_size_list_of_float32() {
    let DataType::FixedSizeList(element, 3) = vector_type(3) else {
        panic!("VECTOR(3) is not a fixed-size list of three: {}", vector_type(3));
    };
    assert_eq!(element.data_type(), &DataType::Float32);
}

#[test]
fn the_dimensions_of_a_vector_index_come_from_its_vector_fields() {
    let definition = index(vec![
        vector_field("embedding", Value::Int32(3)),
        vector_field("other", Value::Int64(768)),
        vector_field("nested.vec", Value::Double(4.0)),
        doc(vec![("type", Value::String("filter".into())), ("path", Value::String("x".into()))]),
        // An automatic embedding keeps its vectors out of the document: its path holds the text.
        doc(vec![
            ("type", Value::String("autoEmbed".into())),
            ("path", Value::String("text".into())),
            ("numDimensions", Value::Int32(256)),
        ]),
    ]);
    assert_eq!(
        index_vector_dimensions(&definition),
        vec![("embedding".to_owned(), 3), ("other".to_owned(), 768), ("nested.vec".to_owned(), 4)]
    );
    assert!(index_vector_dimensions(&Document::new()).is_empty());
}

#[test]
fn a_field_of_arrays_of_numbers_or_bson_vectors_takes_the_dimensions_of_its_index() {
    let samples = vec![
        doc(vec![
            ("numbers", Value::Array(vec![Value::Int32(1), Value::Int32(2), Value::Int32(3)])),
            ("bson", float32_vector(&[0.5, 1.5, 2.5])),
            ("name", Value::String("a".into())),
        ]),
        doc(vec![
            ("numbers", Value::Array(vec![Value::Double(1.5), Value::Int64(2), Value::Int32(3)])),
            ("bson", float32_vector(&[1.0, 2.0, 3.0])),
        ]),
    ];
    let schema = sample_schema(&samples).with_vector_dimensions(&[
        ("numbers".to_owned(), 3),
        ("bson".to_owned(), 3),
        ("absent".to_owned(), 2),
    ]);
    assert_eq!(field(&schema, "numbers").map(Field::data_type), Some(&vector_type(3)));
    assert_eq!(field(&schema, "bson").map(Field::data_type), Some(&vector_type(3)));
    // A path of the index the sample did not see is a column too: its documents may hold none yet.
    assert_eq!(field(&schema, "absent").map(Field::data_type), Some(&vector_type(2)));
    assert_eq!(field(&schema, "name").map(Field::data_type), Some(&DataType::Utf8));
}

#[test]
fn a_nested_path_of_the_index_types_the_field_of_its_subdocument() {
    let samples = vec![doc(vec![(
        "nested",
        Value::Document(doc(vec![("vec", float32_vector(&[1.0, 2.0]))])),
    )])];
    let schema = sample_schema(&samples).with_vector_dimensions(&[("nested.vec".to_owned(), 2)]);
    let DataType::Struct(fields) = field(&schema, "nested").expect("nested").data_type() else {
        panic!("nested is not a struct");
    };
    assert_eq!(fields[0].data_type(), &vector_type(2));
}

#[test]
fn sql_set_schema_declares_vector_n_with_its_dimensions() {
    let declared = json_schema(vec![
        (
            "embedding",
            Value::Document(doc(vec![
                ("bsonType", Value::String("binData".into())),
                ("vector", Value::Int32(4)),
            ])),
        ),
        (
            "numbers",
            Value::Document(doc(vec![
                ("bsonType", Value::String("array".into())),
                ("vector", Value::Int64(2)),
            ])),
        ),
    ]);
    let schema = SqlSchema::from_json_schema(&declared, Source::Declared).expect("a schema");
    assert_eq!(field(&schema, "embedding").map(Field::data_type), Some(&vector_type(4)));
    assert_eq!(field(&schema, "numbers").map(Field::data_type), Some(&vector_type(2)));
    // The declared dimensions stand over those of an index.
    let schema = schema.with_vector_dimensions(&[("embedding".to_owned(), 8)]);
    assert_eq!(field(&schema, "embedding").map(Field::data_type), Some(&vector_type(4)));
}

#[test]
fn a_declared_vector_of_another_type_or_without_dimensions_is_refused() {
    let refused = |property: Document| {
        let declared = json_schema(vec![("v", Value::Document(property))]);
        SqlSchema::from_json_schema(&declared, Source::Declared).unwrap_err()
    };
    let with = |bson_type: &str, vector: Value| {
        doc(vec![("bsonType", Value::String(bson_type.into())), ("vector", vector)])
    };
    for property in [
        with("string", Value::Int32(3)),
        with("binData", Value::Int32(0)),
        with("binData", Value::Int32(-2)),
        with("binData", Value::String("3".into())),
        with("array", Value::Double(2.5)),
    ] {
        assert!(matches!(refused(property.clone()), SchemaError::BadValue(_)), "{property:?}");
    }
}
