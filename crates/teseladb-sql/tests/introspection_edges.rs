//! The introspection at its edges (025 FR-024, FR-072): relations without `_id` or of every column type, several
//! databases and their identifiers, every column type of the builder, the announced type of every column type, and
//! the functions given scalars, arrays of the wrong type or no argument.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray,
};
use teseladb_columns::datatypes::{DataType, Field, Schema, TimeUnit};
use teseladb_names::sql_wire_types::oid;
use teseladb_sql::catalog::TableName;
use teseladb_sql::introspection::table::{Cell, Kind, batch, schema};
use teseladb_sql::introspection::{
    CatalogTable, Relation, RelationKind, SessionFacts, Visible, VisibleDatabase, catalog_tables,
    functions, is_catalog_schema, pg_types, schema_of,
};
use teseladb_sql::vars::Vars;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs};

fn relation(name: &str, kind: RelationKind, fields: Vec<Field>) -> Relation {
    Relation { name: name.into(), kind, schema: Rc::new(Schema::new(fields)) }
}

/// `shop` with `events` (keyed, of several column types) and `raw` (no `_id`); `logs` with a view.
fn visible() -> Visible {
    let events = relation(
        "events",
        RelationKind::Table,
        vec![
            Field::new("_id", DataType::Utf8, false),
            Field::new("score", DataType::Float64, true),
            Field::new("at", DataType::Timestamp(TimeUnit::Millisecond, None), true),
            Field::new("day", DataType::Date32, true),
            Field::new("flag", DataType::Boolean, true),
        ],
    );
    let raw = relation("raw", RelationKind::Table, vec![Field::new("x", DataType::Int64, true)]);
    let view = relation(
        "recent",
        RelationKind::View { definition: "{\"viewOn\": \"events\"}".into() },
        vec![Field::new("_id", DataType::Utf8, false)],
    );
    Visible {
        user: "ana".into(),
        current_database: "shop".into(),
        databases: vec![
            VisibleDatabase { name: "shop".into(), relations: vec![events, raw] },
            VisibleDatabase { name: "logs".into(), relations: vec![view] },
        ],
    }
}

fn table(tables: &[CatalogTable], schema: &str, name: &str) -> RecordBatch {
    tables
        .iter()
        .find(|t| t.name == TableName::new(schema, name))
        .unwrap_or_else(|| panic!("{schema}.{name}"))
        .rows
        .clone()
}

fn texts(batch: &RecordBatch, column: &str) -> Vec<Option<String>> {
    let at = batch.schema().index_of(column).expect(column);
    let array = batch.column(at).as_any().downcast_ref::<StringArray>().expect("text");
    array.iter().map(|v| v.map(str::to_owned)).collect()
}

fn ints(batch: &RecordBatch, column: &str) -> Vec<Option<i64>> {
    let at = batch.schema().index_of(column).expect(column);
    batch.column(at).as_any().downcast_ref::<Int64Array>().expect("int").iter().collect()
}

fn bools(batch: &RecordBatch, column: &str) -> Vec<Option<bool>> {
    let at = batch.schema().index_of(column).expect(column);
    batch.column(at).as_any().downcast_ref::<BooleanArray>().expect("bool").iter().collect()
}

fn some(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|v| Some((*v).to_owned())).collect()
}

#[test]
fn the_precision_of_each_column_type_is_the_standards() {
    let tables = catalog_tables(&visible(), &Vars::default());
    let columns = table(&tables, "information_schema", "columns");
    let events: Vec<usize> = texts(&columns, "table_name")
        .iter()
        .enumerate()
        .filter(|(_, t)| t.as_deref() == Some("events"))
        .map(|(at, _)| at)
        .collect();
    let pick = |values: Vec<Option<i64>>| events.iter().map(|&at| values[at]).collect::<Vec<_>>();
    assert_eq!(pick(ints(&columns, "numeric_precision")), [None, Some(53), None, None, None]);
    assert_eq!(pick(ints(&columns, "datetime_precision")), [None, None, Some(3), Some(0), None]);
    assert_eq!(
        pick(ints(&columns, "ordinal_position")),
        [Some(1), Some(2), Some(3), Some(4), Some(5)]
    );
}

#[test]
fn only_a_collection_with_an_id_has_a_primary_key() {
    let tables = catalog_tables(&visible(), &Vars::default());
    let constraints = table(&tables, "information_schema", "table_constraints");
    assert_eq!(texts(&constraints, "table_name"), some(&["events"]));
    assert_eq!(texts(&constraints, "constraint_name"), some(&["events_pkey"]));
    let pg_tables = table(&tables, "pg_catalog", "pg_tables");
    assert_eq!(texts(&pg_tables, "tablename"), some(&["events", "raw"]));
    assert_eq!(bools(&pg_tables, "hasindexes"), [Some(true), Some(false)]);
    let views = table(&tables, "pg_catalog", "pg_views");
    assert_eq!(texts(&views, "schemaname"), some(&["logs"]));
    assert_eq!(texts(&views, "definition"), some(&["{\"viewOn\": \"events\"}"]));
}

#[test]
fn each_database_and_relation_takes_its_identifiers_in_order() {
    let tables = catalog_tables(&visible(), &Vars::default());
    let namespaces = table(&tables, "pg_catalog", "pg_namespace");
    assert_eq!(ints(&namespaces, "oid"), [Some(11), Some(13_000), Some(16_384), Some(16_385)]);
    let databases = table(&tables, "pg_catalog", "pg_database");
    assert_eq!(ints(&databases, "oid"), [Some(16_000), Some(16_001)]);
    let classes = table(&tables, "pg_catalog", "pg_class");
    assert_eq!(texts(&classes, "relname"), some(&["events", "events_pkey", "raw", "recent"]));
    assert_eq!(ints(&classes, "oid"), [Some(100_000), Some(100_001), Some(100_002), Some(100_004)]);
    // A table uses the heap access method (2), its primary key the B-tree one (403), a view none.
    assert_eq!(ints(&classes, "relam"), [Some(2), Some(403), Some(2), Some(0)]);
    assert_eq!(
        ints(&classes, "relnamespace"),
        [Some(16_384), Some(16_384), Some(16_384), Some(16_385)]
    );
    let constraints = table(&tables, "pg_catalog", "pg_constraint");
    assert_eq!(ints(&constraints, "oid"), [Some(200_000)]);
    // The 15 functions of the introspection, `array_recv` and the receive function of each base type.
    let bases = pg_types::TYPES.iter().filter(|t| t.element == 0).count();
    assert_eq!(table(&tables, "pg_catalog", "pg_proc").num_rows(), 15 + 1 + bases);
    assert_eq!(table(&tables, "pg_catalog", "pg_am").num_rows(), 2);
    assert_eq!(table(&tables, "pg_catalog", "pg_type").num_rows(), pg_types::TYPES.len());
    for empty in ["pg_description", "pg_attrdef", "pg_range", "pg_enum"] {
        assert_eq!(table(&tables, "pg_catalog", empty).num_rows(), 0, "{empty}");
    }
    let reltuples = table(&tables, "pg_catalog", "pg_class");
    let at = reltuples.schema().index_of("reltuples").unwrap();
    let floats = reltuples.column(at).as_any().downcast_ref::<Float64Array>().unwrap();
    assert!(floats.iter().all(|v| v == Some(-1.0)));
}

#[test]
fn the_index_column_of_a_text_id_has_the_default_collation_and_of_a_number_none() {
    let numbers =
        relation("counts", RelationKind::Table, vec![Field::new("_id", DataType::Int64, false)]);
    let mut visible = visible();
    visible.databases[0].relations.push(numbers);
    let tables = catalog_tables(&visible, &Vars::default());
    let classes = table(&tables, "pg_catalog", "pg_class");
    let oid_of = |name: &str| {
        let names = texts(&classes, "relname");
        let at = names.iter().position(|n| n.as_deref() == Some(name)).expect(name);
        ints(&classes, "oid")[at].expect("an oid")
    };
    let attributes = table(&tables, "pg_catalog", "pg_attribute");
    let collation_of = |index: i64| {
        let relids = ints(&attributes, "attrelid");
        let at = relids.iter().position(|r| *r == Some(index)).expect("the index's column");
        assert_eq!(texts(&attributes, "attname")[at].as_deref(), Some("_id"));
        ints(&attributes, "attcollation")[at].expect("a collation")
    };
    assert_ne!(collation_of(oid_of("events_pkey")), 0, "a text has the default collation");
    assert_eq!(collation_of(oid_of("counts_pkey")), 0, "a number has none");
}

#[test]
fn the_builder_takes_every_kind_and_leaves_a_cell_of_another_kind_null() {
    let columns = [("t", Kind::Text), ("i", Kind::Int), ("b", Kind::Bool), ("f", Kind::Float)];
    let rows = vec![
        vec!["x".into(), 1_i64.into(), true.into(), Cell::Float(1.5)],
        vec![Cell::Int(2), Cell::Null, String::from("no").into()],
    ];
    let built = batch(&columns, &rows);
    assert_eq!(built.num_rows(), 2);
    assert_eq!(texts(&built, "t"), [Some("x".to_owned()), None]);
    assert_eq!(ints(&built, "i"), [Some(1), None]);
    assert_eq!(bools(&built, "b"), [Some(true), None]);
    let floats = built.column(3).as_any().downcast_ref::<Float64Array>().unwrap();
    assert_eq!(
        (floats.value(0), floats.is_null(1)),
        (1.5, true),
        "a short row is NULL past its end"
    );
    let declared = schema(&columns);
    assert!(declared.fields().iter().all(|f| f.is_nullable()));
    assert_eq!(declared.field(3).data_type(), &DataType::Float64);
    assert_eq!(schema_of(&built), declared);
    assert!(is_catalog_schema("pg_catalog") && is_catalog_schema("information_schema"));
    assert!(!is_catalog_schema("shop"));
}

#[test]
fn every_column_type_is_announced_as_its_protocol_type() {
    let list = |element| DataType::new_list(element, true);
    let row = DataType::Struct(vec![Field::new("a", DataType::Int64, true)].into());
    let cases = [
        (DataType::Boolean, oid::BOOL),
        (DataType::Int8, oid::INT8),
        (DataType::UInt64, oid::INT8),
        (DataType::Float32, oid::FLOAT8),
        (DataType::Decimal128(38, 2), oid::NUMERIC),
        (DataType::Decimal256(60, 2), oid::NUMERIC),
        (DataType::Timestamp(TimeUnit::Microsecond, None), oid::TIMESTAMPTZ),
        (DataType::Date64, oid::DATE),
        (DataType::LargeBinary, oid::BYTEA),
        (row.clone(), oid::JSONB),
        (list(row), oid::JSONB),
        (list(DataType::Boolean), oid::BOOL_ARRAY),
        (list(DataType::Utf8), oid::TEXT_ARRAY),
    ];
    for (data_type, expected) in cases {
        assert_eq!(pg_types::of(&data_type).oid, expected, "{data_type:?}");
    }
    assert_eq!(pg_types::by_oid(i64::from(u32::MAX) + 1), None);
}

fn call(
    vars: &Vars,
    name: &str,
    args: Vec<ColumnarValue>,
    rows: usize,
) -> teseladb_sqlplan::common::Result<ColumnarValue> {
    let facts = SessionFacts { version: "v".into(), backend_pid: 1 };
    let function =
        functions(&visible(), vars, &facts).into_iter().find(|f| f.name() == name).expect(name);
    let return_type = function.return_type(&[]).unwrap_or(DataType::Utf8);
    let args = ScalarFunctionArgs {
        arg_fields: args
            .iter()
            .map(|arg| Rc::new(Field::new("arg", arg.data_type(), true)))
            .collect(),
        args,
        number_rows: rows,
        return_field: Rc::new(Field::new(name, return_type, true)),
        config_options: Rc::new(ConfigOptions::default()),
    };
    function.invoke_with_args(args)
}

#[test]
fn format_type_names_a_scalar_and_refuses_what_is_not_an_identifier() {
    let vars = Vars::default();
    let scalar = |v: ScalarValue| ColumnarValue::Scalar(v);
    let typmod = || scalar(ScalarValue::Int64(Some(-1)));
    let named = call(&vars, "format_type", vec![scalar(ScalarValue::Int64(Some(20))), typmod()], 1);
    assert!(
        matches!(named, Ok(ColumnarValue::Scalar(ScalarValue::Utf8(Some(n)))) if n == "bigint")
    );
    let other =
        call(&vars, "format_type", vec![scalar(ScalarValue::Utf8(Some("x".into()))), typmod()], 1);
    assert!(matches!(other, Ok(ColumnarValue::Scalar(ScalarValue::Utf8(None)))));
    let texts = ColumnarValue::Array(Rc::new(StringArray::from(vec!["a"])));
    assert!(call(&vars, "format_type", vec![texts, typmod()], 1).is_err());
    assert!(call(&vars, "format_type", vec![], 1).is_err());
}

#[test]
fn a_function_of_each_row_given_scalars_gives_a_scalar() {
    let vars = Vars::default();
    let one = ColumnarValue::Scalar(ScalarValue::Int64(Some(1)));
    let visible = call(&vars, "pg_table_is_visible", vec![one], 1);
    assert!(matches!(visible, Ok(ColumnarValue::Scalar(ScalarValue::Boolean(Some(true))))));
    let flag = ColumnarValue::Scalar(ScalarValue::Boolean(Some(true)));
    assert!(matches!(
        call(&vars, "current_schemas", vec![flag], 1),
        Ok(ColumnarValue::Scalar(ScalarValue::List(_)))
    ));
}

#[test]
fn the_current_schema_is_the_sessions_database_when_it_set_one() {
    let vars = Vars::new([("database".to_owned(), "logs".to_owned())]).expect("valid");
    let schema = call(&vars, "current_schema", vec![], 1);
    assert!(matches!(schema, Ok(ColumnarValue::Scalar(ScalarValue::Utf8(Some(s)))) if s == "logs"));
    let database = call(&vars, "current_database", vec![], 1);
    assert!(
        matches!(database, Ok(ColumnarValue::Scalar(ScalarValue::Utf8(Some(s)))) if s == "shop")
    );
}
