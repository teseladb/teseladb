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
    // A column of a type that neither equals nor casts to the table's is refused.
    let structured = Schema::new(vec![
        Field::new(
            "a",
            DataType::Struct(Fields::from(vec![Field::new("x", DataType::Int32, true)])),
            false,
        ),
        Field::new("b", DataType::Utf8, true),
    ]);
    assert!(table.logically_equivalent_names_and_types(&structured).is_err());
    let renamed_plain = Schema::new(vec![
        Field::new("q", DataType::Int32, false),
        Field::new("b", DataType::Utf8, true),
    ]);
    assert!(!table.equivalent_names_and_types(&renamed_plain));
}

fn item(data_type: DataType) -> Rc<Field> {
    Rc::new(Field::new_list_field(data_type, true))
}

#[test]
fn the_tree_of_a_schema_names_every_kind_of_column() -> Result<()> {
    let entries = |data_type| Rc::new(Field::new("entries", data_type, false));
    let kinds = vec![
        DataType::Int8,
        DataType::Int16,
        DataType::UInt8,
        DataType::UInt16,
        DataType::UInt32,
        DataType::UInt64,
        DataType::Float32,
        DataType::Timestamp(teseladb_columns::datatypes::TimeUnit::Second, None),
        DataType::Interval(teseladb_columns::datatypes::IntervalUnit::DayTime),
        DataType::Dictionary(Box::new(DataType::Int8), Box::new(DataType::Utf8)),
        DataType::LargeList(item(DataType::Int32)),
        DataType::Map(entries(DataType::Int32), false),
        DataType::Binary,
    ];
    let fields: Vec<Field> = kinds
        .iter()
        .enumerate()
        .map(|(i, t)| Field::new(format!("c{i}"), t.clone(), true))
        .collect();
    let tree = DFSchema::try_from(Schema::new(fields))?.tree_string().to_string();
    for wanted in [
        "c0: int8",
        "c1: int16",
        "c2: uint8",
        "c3: uint16",
        "c4: uint32",
        "c5: uint64",
        "c6: float32",
        "c7: timestamp",
        "c8: interval",
        "c9: utf8",
        "c10: large list",
        "c11: map",
        "c12: binary",
    ] {
        assert!(tree.contains(wanted), "{wanted} in\n{tree}");
    }
    assert!(!tree.ends_with('\n'));
    Ok(())
}

#[test]
fn types_are_equal_logically_or_semantically_through_their_layouts() {
    let run_ends = DataType::RunEndEncoded(
        Rc::new(Field::new("run_ends", DataType::Int32, false)),
        Rc::new(Field::new("values", DataType::Utf8, true)),
    );
    assert!(DFSchema::datatype_is_logically_equal(&run_ends, &DataType::Utf8));
    assert!(DFSchema::datatype_is_logically_equal(&DataType::Utf8, &run_ends));
    assert!(DFSchema::datatype_is_logically_equal(&DataType::Utf8View, &DataType::Utf8));
    let renamed_item = |data_type: DataType| Rc::new(Field::new("element", data_type, true));
    for (one, other) in [
        (
            DataType::LargeList(item(DataType::Int32)),
            DataType::LargeList(renamed_item(DataType::Int32)),
        ),
        (
            DataType::LargeListView(item(DataType::Int32)),
            DataType::LargeListView(renamed_item(DataType::Int32)),
        ),
        (
            DataType::FixedSizeList(item(DataType::Int32), 2),
            DataType::FixedSizeList(renamed_item(DataType::Int32), 2),
        ),
    ] {
        assert!(DFSchema::datatype_is_logically_equal(&one, &other), "{one}");
        assert!(DFSchema::datatype_is_semantically_equal(&one, &other), "{one}");
    }
}

#[test]
fn a_field_is_found_by_its_table_and_functional_dependencies_must_fit_the_columns() -> Result<()> {
    use teseladb_sqlplan::common::{Constraint, Constraints, FunctionalDependencies};
    let schema = qualified()?;
    let table = TableReference::bare("t");
    assert_eq!(schema.field_with_name(Some(&table), "a")?.name(), "a");
    let beyond = FunctionalDependencies::new_from_constraints(
        Some(&Constraints::new_unverified(vec![Constraint::PrimaryKey(vec![5])])),
        6,
    );
    assert!(schema.with_functional_dependencies(beyond).is_err());
    let renamed = DFSchema::try_from_qualified_schema(
        "t",
        &Schema::new(vec![
            Field::new("z", DataType::Int32, false),
            Field::new("b", DataType::Utf8, true),
        ]),
    )?;
    assert!(qualified()?.has_equivalent_names_and_types(&renamed).is_err());
    Ok(())
}
