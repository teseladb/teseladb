//! The schema of a node of the plan (025 T043): its columns qualified one by one, stripped of their table or
//! moved to another, compared with a schema of the columns by name, by type and by what may be cast, and read as an
//! expression's schema through a shared pointer.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Fields, Schema, SchemaRef};
use teseladb_sqlplan::common::{
    Column, DFSchema, ExprSchema, Result, SchemaExt, TableReference, ToDFSchema,
};

fn plain() -> Schema {
    Schema::new(vec![
        Field::new("a", DataType::Int32, false),
        Field::new("b", DataType::Utf8, true),
    ])
}

fn qualified() -> Result<DFSchema> {
    DFSchema::try_from_qualified_schema("t", &plain())
}

#[test]
fn a_schema_is_the_columns_schema_it_holds() -> Result<()> {
    let schema = qualified()?;
    let by_ref: &SchemaRef = schema.as_ref();
    assert!(Rc::ptr_eq(by_ref, schema.inner()));
    let of_columns: &Schema = schema.as_ref();
    assert_eq!(of_columns.fields().len(), 2);
    let inner = Rc::clone(schema.inner());
    assert!(Rc::ptr_eq(&SchemaRef::from(schema), &inner));
    Ok(())
}

#[test]
fn each_column_takes_its_own_table() -> Result<()> {
    let schema = qualified()?;
    let mixed =
        schema.with_field_specific_qualified_schema(vec![Some(TableReference::bare("x")), None])?;
    assert_eq!(mixed.field_names(), ["x.a", "b"]);
    assert_eq!(mixed.fields_with_qualified(&TableReference::bare("x")).len(), 1);
    assert!(mixed.fields_with_qualified(&TableReference::bare("t")).is_empty());
    assert!(schema.with_field_specific_qualified_schema(vec![None]).is_err(), "one for each");
    Ok(())
}

#[test]
fn the_tables_of_the_columns_are_stripped_or_replaced() -> Result<()> {
    assert_eq!(qualified()?.field_names(), ["t.a", "t.b"]);
    assert_eq!(qualified()?.strip_qualifiers().field_names(), ["a", "b"]);
    assert_eq!(qualified()?.replace_qualifier("u").field_names(), ["u.a", "u.b"]);
    Ok(())
}

#[test]
fn the_names_are_matched_with_a_plain_schema() -> Result<()> {
    let schema = qualified()?;
    assert!(schema.matches_arrow_schema(&plain()));
    let renamed = Schema::new(vec![
        Field::new("a", DataType::Int32, false),
        Field::new("c", DataType::Utf8, true),
    ]);
    assert!(!schema.matches_arrow_schema(&renamed));
    Ok(())
}

#[test]
fn plain_schemas_and_fields_become_schemas_of_the_plan() -> Result<()> {
    let from_ref = Rc::new(plain()).to_dfschema()?;
    assert_eq!(from_ref.field_names(), ["a", "b"]);
    let from_fields = vec![Field::new("z", DataType::Int64, true)].to_dfschema()?;
    assert_eq!(from_fields.field_names(), ["z"]);
    Ok(())
}

#[test]
fn a_shared_schema_answers_as_an_expression_schema() -> Result<()> {
    let shared = Rc::new(qualified()?);
    let a = Column::new(Some("t"), "a");
    assert_eq!(shared.data_type_and_nullable(&a)?, (&DataType::Int32, false));
    assert!(ExprSchema::metadata(&shared, &a)?.is_empty());
    assert!(ExprSchema::nullable(&shared, &Column::new_unqualified("b"))?);
    assert_eq!(ExprSchema::data_type(&shared, &a)?, &DataType::Int32);
    assert!(shared.data_type_and_nullable(&Column::new_unqualified("zz")).is_err());
    let plain_schema = qualified()?;
    assert!(ExprSchema::metadata(&plain_schema, &a)?.is_empty());
    assert_eq!(plain_schema.data_type_and_nullable(&a)?, (&DataType::Int32, false));
    Ok(())
}

fn with_struct(inner: Vec<Field>) -> Schema {
    Schema::new(vec![Field::new("s", DataType::Struct(Fields::from(inner)), true)])
}

#[test]
fn plain_schemas_are_compared_by_names_and_types() {
    let same_but_nullability = Schema::new(vec![
        Field::new("a", DataType::Int32, true),
        Field::new("b", DataType::Utf8, false),
    ]);
    assert!(plain().equivalent_names_and_types(&same_but_nullability));
    let other_type = Schema::new(vec![
        Field::new("a", DataType::Int64, false),
        Field::new("b", DataType::Utf8, true),
    ]);
    assert!(!plain().equivalent_names_and_types(&other_type));
    assert!(!plain().equivalent_names_and_types(&Schema::new(vec![Field::new(
        "a",
        DataType::Int32,
        false
    )])));

    let one = with_struct(vec![Field::new("x", DataType::Int32, true)]);
    let same = with_struct(vec![Field::new("x", DataType::Int32, false)]);
    let renamed = with_struct(vec![Field::new("y", DataType::Int32, true)]);
    assert!(one.equivalent_names_and_types(&same), "inside a struct too, nullability aside");
    assert!(!one.equivalent_names_and_types(&renamed));
}

#[test]
fn an_insert_takes_columns_that_cast_to_the_table() {
    let table = plain();
    assert!(table.logically_equivalent_names_and_types(&plain()).is_ok());
    let castable = Schema::new(vec![
        Field::new("a", DataType::Int64, false),
        Field::new("b", DataType::Utf8, true),
    ]);
    assert!(table.logically_equivalent_names_and_types(&castable).is_ok(), "Int64 casts to Int32");
    let renamed = Schema::new(vec![
        Field::new("q", DataType::Int32, false),
        Field::new("b", DataType::Utf8, true),
    ]);
    assert!(table.logically_equivalent_names_and_types(&renamed).is_err());
    let shorter = Schema::new(vec![Field::new("a", DataType::Int32, false)]);
    let error = table.logically_equivalent_names_and_types(&shorter).expect_err("lengths differ");
    assert!(error.to_string().contains("same schema length"), "{error}");
}
