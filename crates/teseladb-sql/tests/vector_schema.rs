//! The vector type of SQL (026 FR-050, contracts/sql-vector.md, 025 contracts/schema-catalog.md): a field of BSON
//! vectors (binary subtype 9) or of arrays of numbers of one length is `VECTOR(n)`, a fixed-size list of Float32,
//! with the dimensions of its vector index or of `sqlSetSchema`. Without either, a field of BSON vectors is `VECTOR`,
//! a list of Float32 whose rows each have their length. A text converts to a vector with `CAST(… AS VECTOR(n))`.

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sql::catalog::{StatementCatalog, TableName, record_of, schema_of};
use teseladb_sql::infer::sample_schema;
use teseladb_sql::schema::{SchemaError, Source, SqlSchema, index_vector_dimensions};
use teseladb_sql::types::{variable_vector_type, vector_type};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::sql::planner::SqlToRel;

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

#[test]
fn a_sampled_field_of_bson_vectors_without_dimensions_is_a_vector_of_any_length() {
    let samples = vec![
        doc(vec![("v", float32_vector(&[1.0, 2.0]))]),
        doc(vec![("v", float32_vector(&[1.0, 2.0, 3.0]))]),
        doc(vec![("v", Value::Null)]),
        doc(vec![("plain", Value::Binary { subtype: 0, bytes: vec![1] })]),
        doc(vec![("numbers", Value::Array(vec![Value::Int32(1), Value::Int32(2)]))]),
    ];
    let schema = sample_schema(&samples);
    assert_eq!(field(&schema, "v").map(Field::data_type), Some(&variable_vector_type()));
    assert_eq!(field(&schema, "plain").map(Field::data_type), Some(&DataType::Binary));
    // An array of numbers stays the list 025 samples.
    assert_eq!(
        field(&schema, "numbers").map(Field::data_type),
        Some(&DataType::new_list(DataType::Int64, true))
    );
    // A field of BSON vectors and of other binaries has no column.
    let mixed = sample_schema(&[
        doc(vec![("v", float32_vector(&[1.0]))]),
        doc(vec![("v", Value::Binary { subtype: 0, bytes: vec![1] })]),
    ]);
    assert_eq!(field(&mixed, "v"), None);
}

#[test]
fn sql_set_schema_declares_vector_without_dimensions() {
    let declared = json_schema(vec![(
        "v",
        Value::Document(doc(vec![
            ("bsonType", Value::String("binData".into())),
            ("vector", Value::Boolean(true)),
        ])),
    )]);
    let schema = SqlSchema::from_json_schema(&declared, Source::Declared).expect("a schema");
    assert_eq!(field(&schema, "v").map(Field::data_type), Some(&variable_vector_type()));
    let refused = json_schema(vec![(
        "v",
        Value::Document(doc(vec![
            ("bsonType", Value::String("binData".into())),
            ("vector", Value::Boolean(false)),
        ])),
    )]);
    assert!(SqlSchema::from_json_schema(&refused, Source::Declared).is_err());
}

#[test]
fn the_catalog_keeps_both_vector_types_as_their_json_schema() {
    let schema = SqlSchema::new(
        vec![
            Field::new("fixed", vector_type(5), true),
            Field::new("variable", variable_vector_type(), true),
            Field::new("name", DataType::Utf8, true),
        ],
        Source::Sampled,
    );
    let record = record_of(&schema).expect("a record");
    let kept = Document::from_stored(record.json_schema.clone()).expect("BSON");
    let Some(Value::Document(properties)) = kept.get("properties") else { panic!("properties") };
    let Some(Value::Document(fixed)) = properties.get("fixed") else { panic!("fixed") };
    assert_eq!(fixed.get("bsonType"), Some(&Value::String("binData".into())));
    assert_eq!(fixed.get("vector"), Some(&Value::Int32(5)));
    let Some(Value::Document(variable)) = properties.get("variable") else { panic!("variable") };
    assert_eq!(variable.get("vector"), Some(&Value::Boolean(true)));
    let back = schema_of(&record, 3).expect("the schema back");
    assert_eq!(back.columns, schema.columns);
}

/// The type of the one column of `SELECT <expr>`, planned over the catalogue of a statement.
fn planned_type(expr: &str) -> Result<DataType, String> {
    let catalog = StatementCatalog::new("shop").with_table(
        TableName::new("shop", "t"),
        &Schema::new(vec![Field::new("a", DataType::Int64, true)]),
    );
    let statement = Parser::parse_sql(&Dialect, &format!("SELECT {expr}"))
        .map_err(|e| e.to_string())?
        .remove(0);
    let plan =
        SqlToRel::new(&catalog).sql_statement_to_plan(statement).map_err(|e| e.to_string())?;
    Ok(plan.schema().field(0).data_type().clone())
}

#[test]
fn a_text_casts_to_vector_n_and_to_vector() {
    assert_eq!(planned_type("CAST('[1, 2]' AS VECTOR(2))"), Ok(vector_type(2)));
    assert_eq!(planned_type("CAST('[1, 2]' AS vector(2))"), Ok(vector_type(2)));
    assert_eq!(planned_type("CAST('[1, 2, 3]' AS VECTOR)"), Ok(variable_vector_type()));
    for refused in
        ["CAST('[1]' AS VECTOR(0))", "CAST('[1]' AS VECTOR(-1))", "CAST('[1]' AS VECTOR(a))"]
    {
        assert!(planned_type(refused).is_err(), "{refused}");
    }
}
