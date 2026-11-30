//! The tables of a statement over the catalogue of the cluster (025 FR-018, FR-019, T057): a collection with a
//! schema record is its table at the record's version; one without a record says what to propose, the validator's
//! schema when it has one, and the version it expects; a schema becomes the record the catalogue keeps and back; the
//! planner sees the tables and the functions of the node, with names that keep their case.

use teseladb_bson::Document;
use teseladb_columns::datatypes::{DataType, Field, Fields, TimeUnit};
use teseladb_meta::catalog::{Catalog, CatalogCommand, Namespace, SqlSchemaSource};
use teseladb_sql::catalog::{Lookup, StatementCatalog, TableName, look_up, record_of, schema_of};
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::sql::planner::SqlToRel;

fn options(validator: Option<Document>) -> Vec<u8> {
    let mut options = Document::new();
    if let Some(schema) = validator {
        options.insert("validator", Document::new().with("$jsonSchema", schema));
    }
    options.to_bytes().expect("options")
}

fn json_schema(field: &str, bson_type: &str) -> Document {
    Document::new().with("bsonType", "object").with(
        "properties",
        Document::new().with(field, Document::new().with("bsonType", bson_type)),
    )
}

fn catalog_with(validator: Option<Document>) -> (Catalog, u32) {
    let mut catalog = Catalog::default();
    let create = CatalogCommand::Create {
        ns: Namespace { db: "shop".into(), coll: "orders".into() },
        uuid: [1; 16],
        options: options(validator),
        if_absent: false,
    };
    let entry = catalog.apply(1, &create).expect("create").expect("entry");
    (catalog, entry.id)
}

fn orders() -> TableName {
    TableName::new("shop", "orders")
}

#[test]
fn a_collection_with_a_record_is_its_table_at_the_records_version() {
    let (mut catalog, id) = catalog_with(None);
    let schema = SqlSchema::new(vec![Field::new("total", DataType::Int64, true)], Source::Declared);
    let set = CatalogCommand::SetSqlSchema {
        collection: id,
        expected_version: 0,
        schema: Some(record_of(&schema).expect("record")),
    };
    catalog.apply(2, &set).expect("set");
    let Lookup::Found { schema: found, version, .. } =
        look_up(&catalog, &orders()).expect("lookup")
    else {
        panic!("found expected");
    };
    assert_eq!(version, 1);
    assert_eq!(found.columns, schema.columns);
    assert_eq!(found.source, Source::Declared);
}

#[test]
fn a_collection_without_a_record_says_what_to_propose() {
    let (catalog, id) = catalog_with(Some(json_schema("country", "string")));
    let Lookup::Missing { collection, expected_version, validator } =
        look_up(&catalog, &orders()).unwrap()
    else {
        panic!("missing expected");
    };
    assert_eq!((collection, expected_version), (id, 0));
    let validator = validator.expect("the validator's schema");
    assert_eq!(validator.source, Source::Validator);
    assert_eq!(validator.columns, vec![Field::new("country", DataType::Utf8, true)]);
    // Without validator the caller takes a sample.
    let (catalog, _) = catalog_with(None);
    assert!(matches!(look_up(&catalog, &orders()), Ok(Lookup::Missing { validator: None, .. })));
}

#[test]
fn a_record_taken_away_is_missing_at_its_new_version() {
    let (mut catalog, id) = catalog_with(None);
    let schema = SqlSchema::new(vec![Field::new("a", DataType::Utf8, true)], Source::Sampled);
    let record = record_of(&schema).unwrap();
    catalog
        .apply(
            2,
            &CatalogCommand::SetSqlSchema {
                collection: id,
                expected_version: 0,
                schema: Some(record),
            },
        )
        .unwrap();
    catalog
        .apply(
            3,
            &CatalogCommand::SetSqlSchema { collection: id, expected_version: 1, schema: None },
        )
        .unwrap();
    assert!(matches!(
        look_up(&catalog, &orders()),
        Ok(Lookup::Missing { expected_version: 2, .. })
    ));
}

#[test]
fn a_table_that_does_not_exist_is_not_found() {
    let (catalog, _) = catalog_with(None);
    assert!(matches!(look_up(&catalog, &TableName::new("shop", "Orders")), Ok(Lookup::NotFound)));
    assert!(matches!(look_up(&catalog, &TableName::new("other", "orders")), Ok(Lookup::NotFound)));
}

#[test]
fn every_column_type_goes_to_the_record_and_back() {
    let address = Fields::from(vec![
        Field::new("city", DataType::Utf8, true),
        Field::new("zip", DataType::Int64, true),
    ]);
    let columns = vec![
        Field::new("_id", DataType::FixedSizeBinary(12), true),
        Field::new("n", DataType::Int64, true),
        Field::new("x", DataType::Float64, true),
        Field::new("s", DataType::Utf8, true),
        Field::new("b", DataType::Boolean, true),
        Field::new("at", DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())), true),
        Field::new("bin", DataType::Binary, true),
        Field::new("price", DataType::Decimal128(38, 2), true),
        Field::new("address", DataType::Struct(address), true),
        Field::new("tags", DataType::new_list(DataType::Utf8, true), true),
    ];
    for source in [Source::Declared, Source::Validator, Source::Sampled] {
        let schema = SqlSchema { sampled_at: Some(7), ..SqlSchema::new(columns.clone(), source) };
        let record = record_of(&schema).expect("record");
        let expected = match source {
            Source::Declared => SqlSchemaSource::Declared,
            Source::Validator => SqlSchemaSource::Validator,
            Source::Sampled => SqlSchemaSource::Sampled,
        };
        assert_eq!(record.source, expected);
        let back = schema_of(&record, 4).expect("schema");
        assert_eq!(back.columns, columns);
        assert_eq!((back.source, back.version, back.sampled_at), (source, 4, Some(7)));
    }
}

#[test]
fn a_column_type_the_table_of_types_does_not_have_has_no_record() {
    let schema = SqlSchema::new(vec![Field::new("t", DataType::Int8, true)], Source::Sampled);
    assert!(record_of(&schema).is_err());
}

#[test]
fn the_planner_sees_the_tables_and_the_functions_with_names_that_keep_their_case() {
    let schema = SqlSchema::new(
        vec![
            Field::new("Country", DataType::Utf8, true),
            Field::new("total", DataType::Int64, true),
        ],
        Source::Declared,
    );
    let catalog = StatementCatalog::new("shop").with_table(orders(), &schema.table_schema());
    let plan = |sql: &str| {
        let statement = Parser::parse_sql(&Dialect, sql).expect("parse").remove(0);
        SqlToRel::new(&catalog).sql_statement_to_plan(statement)
    };
    let text = plan("SELECT \"Country\", count(*), substring(Country FROM 1 FOR 2) FROM orders GROUP BY Country")
        .expect("plan")
        .display_indent()
        .to_string();
    assert!(text.contains("TableScan: orders"), "{text}");
    assert!(text.contains("count(Int64(1))"), "{text}");
    // `country` is another column, and another database is another table.
    assert!(plan("SELECT country FROM orders").is_err());
    assert!(plan("SELECT total FROM other.orders").is_err());
    assert!(plan("SELECT total FROM shop.orders").is_ok());
}
