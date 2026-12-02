//! The introspection of the BI tools (025 FR-024, FR-072, FR-079, T177): the tables of `information_schema` and of
//! the protocol's catalogue hold what the user can list, only the databases of the user's tenant, only the user in
//! the list of roles and only the session's variables; the statements the tools send to connect, list and describe
//! plan over them.
//!
//! The statements of the traces (T176: the BI protocol's terminal client 18.7, Grafana 12.2.1 and Metabase
//! v0.65.7.4, captured on 30-11-2026 against the protocol's own server with the same data) run in
//! `the_statements_of_the_traces_give_what_the_tools_expect`, each with the answer the node owes the tool.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Decimal128Array, Float64Array, Int64Array,
    ListArray, RecordBatch, StringArray, StructArray, TimestampMillisecondArray,
};
use teseladb_columns::datatypes::{DataType, Field, Fields, Schema, TimeUnit};
use teseladb_columns::record_batch::RecordBatchOptions;
use teseladb_columns::util::display::{ArrayFormatter, FormatOptions};
use teseladb_meta::catalog::{Catalog, CatalogCommand, Namespace};
use teseladb_sql::catalog::{StatementCatalog, TableName, record_of};
use teseladb_sql::introspection::{CatalogTable, Visible, catalog_tables, register, visible};
use teseladb_sql::introspection::{SessionFacts, functions};
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::vars::Vars;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::Driver;
use teseladb_sqlexec::operator::{Operator, StatementEnv};
use teseladb_sqlexec::physical_expr::create_physical_expr;
use teseladb_sqlexec::physical_planner::{
    ScanFactory, ScanSpec, create_physical_plan_without_ranges,
};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::SqlError;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDF};
use teseladb_sqlplan::optimizer::evaluator::set_physical_expr_creator;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerConfig, OptimizerContext};

fn create(catalog: &mut Catalog, index: u64, db: &str, coll: &str, options: Document) -> u32 {
    let create = CatalogCommand::Create {
        ns: Namespace { db: db.into(), coll: coll.into() },
        uuid: [index as u8; 16],
        options: options.to_bytes().unwrap(),
        if_absent: false,
    };
    catalog.apply(index, &create).expect("create").expect("an entry").id
}

/// `shop` with a collection and a view, and two databases the user cannot list: another tenant's and one without
/// the privilege.
fn cluster() -> Catalog {
    let mut catalog = Catalog::default();
    let orders = create(&mut catalog, 1, "shop", "orders", Document::new());
    let schema = SqlSchema::new(
        vec![
            Field::new("total", DataType::Int64, true),
            Field::new("amount", DataType::Decimal128(38, 2), true),
            Field::new("country", DataType::Utf8, true),
        ],
        Source::Declared,
    );
    let set = CatalogCommand::SetSqlSchema {
        collection: orders,
        expected_version: 0,
        schema: Some(record_of(&schema).unwrap()),
    };
    catalog.apply(2, &set).unwrap();
    let pipeline = vec![Value::Document(
        Document::new()
            .with("$match", Document::new().with("total", Document::new().with("$gt", 5))),
    )];
    let view = Document::new().with("viewOn", "orders").with("pipeline", pipeline);
    create(&mut catalog, 3, "shop", "big_orders", view);
    create(&mut catalog, 4, "rivals", "plans", Document::new());
    create(&mut catalog, 5, "shop_admin", "keys", Document::new());
    catalog
}

fn listed(catalog: &Catalog) -> Visible {
    visible(catalog, "ana", "shop", |db, _| db == "shop").expect("visible")
}

fn tables() -> Vec<CatalogTable> {
    let mut vars = Vars::default();
    vars.set("application_name", "a BI tool").unwrap();
    catalog_tables(&listed(&cluster()), &vars)
}

fn table(tables: &[CatalogTable], schema: &str, name: &str) -> RecordBatch {
    tables
        .iter()
        .find(|t| t.name == TableName::new(schema, name))
        .unwrap_or_else(|| panic!("{schema}.{name}"))
        .rows
        .clone()
}

fn texts(batch: &RecordBatch, column: &str) -> Vec<String> {
    let at = batch.schema().index_of(column).expect(column);
    let array = batch.column(at).as_any().downcast_ref::<StringArray>().expect("text");
    (0..array.len()).map(|row| array.value(row).to_owned()).collect()
}

fn ints(batch: &RecordBatch, column: &str) -> Vec<Option<i64>> {
    let at = batch.schema().index_of(column).expect(column);
    batch.column(at).as_any().downcast_ref::<Int64Array>().expect("int").iter().collect()
}

#[test]
fn the_tables_and_views_are_those_the_user_can_list() {
    let tables = tables();
    let listed = table(&tables, "information_schema", "tables");
    assert_eq!(texts(&listed, "table_schema"), vec!["shop", "shop"]);
    assert_eq!(texts(&listed, "table_name"), vec!["big_orders", "orders"]);
    assert_eq!(texts(&listed, "table_type"), vec!["VIEW", "BASE TABLE"]);
    let views = table(&tables, "information_schema", "views");
    let definition = &texts(&views, "view_definition")[0];
    assert!(definition.contains("\"viewOn\"") && definition.contains("$match"), "{definition}");
    let schemata = texts(&table(&tables, "information_schema", "schemata"), "schema_name");
    assert_eq!(schemata, vec!["pg_catalog", "information_schema", "shop"]);
    let classes = table(&tables, "pg_catalog", "pg_class");
    assert_eq!(texts(&classes, "relname"), vec!["big_orders", "orders", "orders_pkey"]);
    assert_eq!(texts(&classes, "relkind"), vec!["v", "r", "i"]);
}

#[test]
fn the_columns_have_the_types_the_protocol_announces() {
    let tables = tables();
    let columns = table(&tables, "information_schema", "columns");
    let orders: Vec<usize> = texts(&columns, "table_name")
        .iter()
        .enumerate()
        .filter(|(_, t)| *t == "orders")
        .map(|(at, _)| at)
        .collect();
    let pick =
        |values: Vec<String>| orders.iter().map(|&at| values[at].clone()).collect::<Vec<_>>();
    assert_eq!(
        pick(texts(&columns, "column_name")),
        vec!["_id", "total", "amount", "country", "_doc"]
    );
    assert_eq!(
        pick(texts(&columns, "data_type")),
        vec!["text", "bigint", "numeric", "text", "bytea"]
    );
    assert_eq!(pick(texts(&columns, "udt_name")), vec!["text", "int8", "numeric", "text", "bytea"]);
    assert_eq!(pick(texts(&columns, "is_nullable"))[0], "NO", "_id is never NULL");
    let scales = ints(&columns, "numeric_scale");
    assert_eq!(scales[orders[2]], Some(2));
    let attributes = table(&tables, "pg_catalog", "pg_attribute");
    // The view first (only `_id` and `_doc` without a schema), then the collection, then its primary key's index,
    // whose one column is `_id`.
    assert_eq!(
        ints(&attributes, "atttypid"),
        [Some(25), Some(17), Some(25), Some(20), Some(1700), Some(25), Some(17), Some(25)]
    );
    assert_eq!(ints(&attributes, "attlen")[7], Some(-1), "text has no fixed length");
}

#[test]
fn the_id_is_the_primary_key_of_each_collection() {
    let tables = tables();
    let constraints = table(&tables, "information_schema", "table_constraints");
    assert_eq!(texts(&constraints, "table_name"), vec!["orders"]);
    assert_eq!(texts(&constraints, "constraint_type"), vec!["PRIMARY KEY"]);
    let keys = table(&tables, "information_schema", "key_column_usage");
    assert_eq!(texts(&keys, "column_name"), vec!["_id"]);
    let index = table(&tables, "pg_catalog", "pg_index");
    let primary = index.column(3).as_any().downcast_ref::<BooleanArray>().unwrap();
    assert!(primary.value(0));
    // The key's columns are a list of numbers, as the tools read them with `= ANY(conkey)`.
    let constraints = table(&tables, "pg_catalog", "pg_constraint");
    let at = constraints.schema().index_of("conkey").unwrap();
    let keys = constraints.column(at).as_any().downcast_ref::<ListArray>().expect("a list");
    let first = keys.value(0);
    let first = first.as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!(first.values().to_vec(), vec![1_i64]);
}

#[test]
fn only_the_databases_of_the_users_tenant_the_user_and_the_sessions_variables() {
    let tables = tables();
    let databases = texts(&table(&tables, "pg_catalog", "pg_database"), "datname");
    assert_eq!(databases, vec!["shop"]);
    let namespaces = texts(&table(&tables, "pg_catalog", "pg_namespace"), "nspname");
    assert!(!namespaces.iter().any(|n| n == "rivals" || n == "shop_admin"), "{namespaces:?}");
    assert_eq!(texts(&table(&tables, "pg_catalog", "pg_roles"), "rolname"), vec!["ana"]);
    let settings = table(&tables, "pg_catalog", "pg_settings");
    // Every setting `SHOW` answers, the protocol's fixed ones too, as the protocol's view lists them; the session's own
    // value of `application_name` comes first.
    let names = texts(&settings, "name");
    for name in [
        "application_name",
        "statement_timeout",
        "timezone",
        "standard_conforming_strings",
        "server_version",
    ] {
        assert!(names.iter().any(|n| n == name), "{name} missing from pg_settings: {names:?}");
    }
    assert_eq!(names[0], "application_name");
    assert_eq!(texts(&settings, "setting")[0], "a BI tool");
    let tables_of_everyone = visible(&cluster(), "root", "shop", |_, _| true).unwrap();
    assert_eq!(tables_of_everyone.databases.len(), 3, "the filter is the only thing that hides");
}

fn session_functions() -> Vec<Rc<ScalarUDF>> {
    let facts = SessionFacts { version: version_text(), backend_pid: 4242 };
    functions(&listed(&cluster()), &Vars::default(), &facts)
}

/// What the node answers to `version()`: the protocol's name, the version it announces and its own.
fn version_text() -> String {
    format!("{} 16.0 (TeselaDB 0.3.0)", teseladb_names::SQL_WIRE_PROTOCOL)
}

fn call(name: &str, args: Vec<ColumnarValue>, rows: usize) -> ColumnarValue {
    let function = session_functions().into_iter().find(|f| f.name() == name).expect(name);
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
    function.invoke_with_args(args).expect(name)
}

fn scalar(value: ColumnarValue) -> ScalarValue {
    match value {
        ColumnarValue::Scalar(value) => value,
        ColumnarValue::Array(array) => panic!("a scalar expected, got {array:?}"),
    }
}

#[test]
fn the_version_starts_with_the_protocols_name_and_the_setting_keeps_the_announced_number() {
    // The connectors read `<protocol name> <major>.<minor>` from `version()` and fail to connect without it; the
    // setting `server_version` is the announced version alone, as the start of the session announces it.
    let text = |v: &str| ScalarValue::Utf8(Some(v.to_owned()));
    let version = scalar(call("version", vec![], 1));
    let ScalarValue::Utf8(Some(version)) = version else { panic!("a text") };
    let mut words = version.split(' ');
    assert_eq!(words.next(), Some(teseladb_names::SQL_WIRE_PROTOCOL));
    assert_eq!(words.next(), Some(teseladb_names::sql_wire_types::ANNOUNCED_SERVER_VERSION));
    let setting = |name: &str| {
        scalar(call(
            "current_setting",
            vec![ColumnarValue::Scalar(ScalarValue::Utf8(Some(name.to_owned())))],
            1,
        ))
    };
    assert_eq!(
        setting("server_version"),
        text(teseladb_names::sql_wire_types::ANNOUNCED_SERVER_VERSION)
    );
    assert_eq!(setting("server_version_num"), text("160000"));
}

#[test]
fn the_functions_of_the_catalogue_give_the_sessions_values() {
    let text = |v: &str| ScalarValue::Utf8(Some(v.to_owned()));
    assert_eq!(scalar(call("version", vec![], 1)), text(&version_text()));
    assert_eq!(scalar(call("current_database", vec![], 1)), text("shop"));
    assert_eq!(scalar(call("current_schema", vec![], 1)), text("shop"));
    assert_eq!(scalar(call("current_user", vec![], 1)), text("ana"));
    assert_eq!(scalar(call("pg_backend_pid", vec![], 1)), ScalarValue::Int64(Some(4242)));
    let oids = ColumnarValue::Array(Rc::new(Int64Array::from(vec![Some(20), Some(1184), Some(7)])));
    let typmods = ColumnarValue::Scalar(ScalarValue::Int64(Some(-1)));
    let ColumnarValue::Array(names) = call("format_type", vec![oids, typmods], 3) else {
        panic!("an array of names");
    };
    let names = names.as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(names.value(0), "bigint");
    assert_eq!(names.value(1), "timestamp with time zone");
    assert!(names.is_null(2), "an unknown type has no name");
    let classes = ColumnarValue::Array(Rc::new(Int64Array::from(vec![1_i64, 2])));
    let ColumnarValue::Array(visible) = call("pg_table_is_visible", vec![classes], 2) else {
        panic!("one answer per row");
    };
    assert_eq!(visible.len(), 2);
    let encoding = ColumnarValue::Scalar(ScalarValue::Int64(Some(6)));
    assert_eq!(scalar(call("pg_encoding_to_char", vec![encoding], 1)), text("UTF8"));
}

#[test]
fn the_statements_of_the_tools_plan_over_the_catalogue() {
    let tables = tables();
    let mut session = Session::new(Vars::default());
    let statements = [
        // Connecting and listing databases.
        "SELECT d.datname, d.encoding FROM pg_catalog.pg_database d ORDER BY 1",
        "SELECT rolname, rolsuper FROM pg_roles",
        "SELECT name, setting FROM pg_settings WHERE name = 'timezone'",
        // Listing schemas and tables.
        "SELECT n.nspname FROM pg_catalog.pg_namespace n WHERE n.nspname <> 'pg_catalog' ORDER BY 1",
        "SELECT n.nspname, c.relname, c.relkind FROM pg_catalog.pg_class c \
         LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'v') ORDER BY 1, 2",
        "SELECT table_schema, table_name, table_type FROM information_schema.tables \
         WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY table_schema, table_name",
        "SELECT schemaname, tablename FROM pg_tables UNION ALL SELECT schemaname, viewname FROM pg_views",
        // Describing a table.
        "SELECT column_name, data_type, is_nullable FROM information_schema.columns \
         WHERE table_schema = 'shop' AND table_name = 'orders' ORDER BY ordinal_position",
        "SELECT a.attname, t.typname, a.attnotnull FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid \
         WHERE a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
        "SELECT kcu.column_name FROM information_schema.table_constraints tc \
         JOIN information_schema.key_column_usage kcu ON tc.constraint_name = kcu.constraint_name \
         WHERE tc.constraint_type = 'PRIMARY KEY'",
        "SELECT i.indisprimary, c.relname FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid",
        "SELECT description FROM pg_description WHERE objoid = 100000",
        "SELECT oid, typname, typelem, typarray FROM pg_type WHERE typtype IN ('b', 'e')",
        "SELECT * FROM pg_enum, pg_range, pg_attrdef, pg_am, pg_proc LIMIT 0",
        "SELECT * FROM information_schema.views",
        // The functions of the catalogue.
        "SELECT version(), current_database(), current_schema(), current_user, pg_backend_pid()",
        "SELECT current_schemas(true)",
        "SELECT c.relname FROM pg_catalog.pg_class c WHERE pg_catalog.pg_table_is_visible(c.oid)",
        "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod) FROM pg_attribute a",
        "SELECT pg_encoding_to_char(d.encoding) FROM pg_database d",
        "SELECT obj_description(c.oid, 'pg_class'), col_description(c.oid, 1) FROM pg_class c",
        "SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef",
        "SELECT has_schema_privilege('shop', 'USAGE'), has_table_privilege('shop.orders', 'SELECT')",
    ];
    for sql in statements {
        let statement = session.analyse(sql).expect(sql).remove(0);
        let catalog = register(StatementCatalog::new("shop"), &tables, session_functions());
        match session.run(&statement, &catalog, &[]) {
            Ok(Answer::Plan(_)) => {}
            other => panic!("{sql}: {other:?}"),
        }
    }
}

#[test]
fn the_catalogue_announces_a_column_as_the_port_announces_it() {
    use teseladb_names::sql_wire_types::oid;
    use teseladb_sql::introspection::pg_types;

    let list = |element| DataType::new_list(element, true);
    let cases = [
        (DataType::Int32, oid::INT8),
        (DataType::Float64, oid::FLOAT8),
        (DataType::FixedSizeBinary(12), oid::TEXT),
        (DataType::FixedSizeBinary(16), oid::BYTEA),
        (list(DataType::Int64), oid::INT8_ARRAY),
        // A list of dates or of timestamps has its array type, as the port announces it (it was text before the
        // table was shared).
        (list(DataType::Date32), oid::DATE_ARRAY),
        (list(DataType::Binary), oid::BYTEA_ARRAY),
        // A list of lists is one document, as the port sends it.
        (list(list(DataType::Int64)), oid::JSONB),
        (DataType::Utf8View, oid::TEXT),
    ];
    for (data_type, expected) in cases {
        assert_eq!(pg_types::of(&data_type).oid, expected, "{data_type:?}");
    }
    assert_eq!(pg_types::by_oid(-1), None);
    assert_eq!(pg_types::by_oid(i64::from(oid::DATE_ARRAY)).map(|t| t.element), Some(oid::DATE));
}

// The statements of the traces (T176) over the data of their capture (`seed.sql` of the compat repository): a
// database `shop` with the collections `customers` and `orders` and the view `big_orders` (orders over 100), seen by
// the user `tdb`, and another tenant's database the user cannot list.

/// 2026-11-01T00:00:00Z in milliseconds: the seed's orders count back from it, five hours each.
const SEED_INSTANT_MS: i64 = 1_793_491_200_000;
/// 2026-01-01T00:00:00Z in milliseconds: the seed's customers count from it, a day each.
const SEED_DAY_MS: i64 = 1_767_225_600_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
/// The countries of the seed, by `k % 4`.
const COUNTRIES: [&str; 4] = ["ES", "PT", "FR", "DE"];
/// The identifiers the node gives the relations of `shop`, in the order of their names (FIRST_RELATION_OID, two
/// each): the statements of the traces carry the protocol server's own, replaced by these.
const BIG_ORDERS_OID: &str = "100000";
const ORDERS_OID: &str = "100004";

fn date_type() -> DataType {
    DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()))
}

fn address_fields() -> Fields {
    Fields::from(vec![
        Field::new("city", DataType::Utf8, true),
        Field::new("zip", DataType::Utf8, true),
    ])
}

fn order_columns() -> Vec<Field> {
    vec![
        Field::new("_id", DataType::Utf8, false),
        Field::new("customer", DataType::Utf8, true),
        Field::new("country", DataType::Utf8, true),
        Field::new("total", DataType::Decimal128(38, 2), true),
        Field::new("items", DataType::Int64, true),
        Field::new("weight", DataType::Float64, true),
        Field::new("paid", DataType::Boolean, true),
        Field::new("created", date_type(), true),
        Field::new("address", DataType::Struct(address_fields()), true),
    ]
}

fn customer_columns() -> Vec<Field> {
    vec![
        Field::new("_id", DataType::Utf8, false),
        Field::new("name", DataType::Utf8, true),
        Field::new("country", DataType::Utf8, true),
        Field::new("since", date_type(), true),
    ]
}

fn declare(catalog: &mut Catalog, index: u64, collection: u32, columns: Vec<Field>) {
    let schema = SqlSchema::new(columns, Source::Declared);
    let set = CatalogCommand::SetSqlSchema {
        collection,
        expected_version: 0,
        schema: Some(record_of(&schema).unwrap()),
    };
    catalog.apply(index, &set).unwrap();
}

fn traced_cluster() -> Catalog {
    let mut catalog = Catalog::default();
    let customers = create(&mut catalog, 1, "shop", "customers", Document::new());
    declare(&mut catalog, 2, customers, customer_columns());
    let orders = create(&mut catalog, 3, "shop", "orders", Document::new());
    declare(&mut catalog, 4, orders, order_columns());
    let pipeline = vec![Value::Document(
        Document::new()
            .with("$match", Document::new().with("total", Document::new().with("$gt", 100))),
    )];
    let view = Document::new().with("viewOn", "orders").with("pipeline", pipeline);
    let big_orders = create(&mut catalog, 5, "shop", "big_orders", view);
    declare(&mut catalog, 6, big_orders, order_columns());
    create(&mut catalog, 7, "rivals", "plans", Document::new());
    catalog
}

fn table_schema_of(columns: Vec<Field>) -> Rc<Schema> {
    Rc::new(SqlSchema::new(columns, Source::Declared).table_schema())
}

fn empty_docs(rows: usize) -> ArrayRef {
    Rc::new(BinaryArray::from_iter_values((0..rows).map(|_| b"")))
}

/// The orders `k` of the seed that `keep` keeps, as the table of the node reads them.
fn orders_batch(keep: impl Fn(i64) -> bool) -> RecordBatch {
    let ks: Vec<i64> = (1..=200).filter(|&k| keep(k)).collect();
    let text = |f: &dyn Fn(i64) -> String| -> ArrayRef {
        Rc::new(StringArray::from_iter_values(ks.iter().map(|&k| f(k))))
    };
    let city = StringArray::from_iter_values(ks.iter().map(|k| format!("city {}", k % 6)));
    let zip = StringArray::from_iter_values(ks.iter().map(|k| format!("{:05}", k * 13 % 100_000)));
    let address = StructArray::try_new(
        address_fields(),
        vec![Rc::new(city) as ArrayRef, Rc::new(zip) as ArrayRef],
        None,
    )
    .unwrap();
    let totals = Decimal128Array::from_iter_values(ks.iter().map(|&k| order_cents(k)))
        .with_precision_and_scale(38, 2)
        .unwrap();
    let columns: Vec<ArrayRef> = vec![
        text(&|k| format!("o{k}")),
        text(&|k| format!("c{}", 1 + k % 20)),
        text(&|k| COUNTRIES[(k % 4) as usize].to_owned()),
        Rc::new(totals),
        Rc::new(Int64Array::from_iter_values(ks.iter().map(|k| 1 + k % 7))),
        Rc::new(Float64Array::from_iter(
            ks.iter().map(|&k| if k % 5 == 0 { None } else { Some(k as f64 * 0.5) }),
        )),
        Rc::new(BooleanArray::from_iter(ks.iter().map(|k| Some(k % 3 != 0)))),
        Rc::new(
            TimestampMillisecondArray::from_iter_values(
                ks.iter().map(|k| SEED_INSTANT_MS - k * 5 * HOUR_MS),
            )
            .with_timezone("UTC"),
        ),
        Rc::new(address),
        empty_docs(ks.len()),
    ];
    RecordBatch::try_new(table_schema_of(order_columns()), columns).unwrap()
}

/// The total of order `k` in cents: `(k * 37 % 500) + 0.25 * (k % 4)`.
fn order_cents(k: i64) -> i128 {
    i128::from((k * 37 % 500) * 100 + 25 * (k % 4))
}

fn customers_batch() -> RecordBatch {
    let ks: Vec<i64> = (1..=20).collect();
    let columns: Vec<ArrayRef> = vec![
        Rc::new(StringArray::from_iter_values(ks.iter().map(|k| format!("c{k}")))),
        Rc::new(StringArray::from_iter_values(ks.iter().map(|k| format!("customer {k}")))),
        Rc::new(StringArray::from_iter_values(ks.iter().map(|&k| COUNTRIES[(k % 4) as usize]))),
        Rc::new(
            TimestampMillisecondArray::from_iter_values(
                ks.iter().map(|k| SEED_DAY_MS + k * DAY_MS),
            )
            .with_timezone("UTC"),
        ),
        empty_docs(ks.len()),
    ];
    RecordBatch::try_new(table_schema_of(customer_columns()), columns).unwrap()
}

/// The rows of every table a traced statement may read: the collections, the view and the introspection's.
fn traced_rows(introspection: &[CatalogTable]) -> BTreeMap<TableName, RecordBatch> {
    let mut rows = BTreeMap::new();
    rows.insert(TableName::new("shop", "orders"), orders_batch(|_| true));
    rows.insert(TableName::new("shop", "big_orders"), orders_batch(|k| order_cents(k) > 10_000));
    rows.insert(TableName::new("shop", "customers"), customers_batch());
    for table in introspection {
        rows.insert(table.name.clone(), table.rows.clone());
    }
    rows
}

/// The scans of a traced statement: each reads its table's rows, a name without schema being one of `shop` or of
/// the protocol's catalogue.
struct TracedScans<'a>(&'a BTreeMap<TableName, RecordBatch>);

impl ScanFactory for TracedScans<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> teseladb_sqlplan::common::Result<Box<dyn Operator>> {
        let table = spec.table.table();
        let batch = self
            .0
            .get(&TableName::new(spec.table.schema().unwrap_or("shop"), table))
            .or_else(|| self.0.get(&TableName::new("pg_catalog", table)))
            .ok_or_else(|| SqlError::Plan(format!("no rows for {}", spec.table)))?;
        let columns = match &spec.projection {
            Some(columns) => columns.iter().map(|&c| Rc::clone(batch.column(c))).collect(),
            None => batch.columns().to_vec(),
        };
        // A table read only for its rows projects no column: the batch keeps its row count, as the node's scans do.
        let batch = RecordBatch::try_new_with_options(
            Rc::clone(&spec.schema),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(batch.num_rows())),
        )?;
        Ok(Box::new(BatchSource::new(Rc::clone(&spec.schema), vec![batch])))
    }
}

/// What a traced statement gave.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// Its columns and its rows, as text (`t` and `f` for booleans, `None` for NULL).
    Rows(Vec<String>, Vec<Vec<Option<String>>>),
    /// A `SET` done.
    Set,
    /// Accepted without an effect (a transaction's statement).
    Accepted,
    /// A text without a statement.
    Empty,
}

fn text_of(array: &ArrayRef, row: usize) -> Option<String> {
    // A column of type Null (`NULL AS role`) has no null buffer: every value is NULL all the same.
    if array.is_null(row) || *array.data_type() == DataType::Null {
        return None;
    }
    if let Some(booleans) = array.as_any().downcast_ref::<BooleanArray>() {
        return Some(if booleans.value(row) { "t" } else { "f" }.to_owned());
    }
    let options = FormatOptions::default();
    let formatter = ArrayFormatter::try_new(array.as_ref(), &options).expect("a formatter");
    Some(formatter.value(row).to_string())
}

fn rows_of(batches: &[RecordBatch]) -> Vec<Vec<Option<String>>> {
    batches
        .iter()
        .flat_map(|batch| {
            (0..batch.num_rows())
                .map(|row| batch.columns().iter().map(|c| text_of(c, row)).collect())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The rows of `plan`, run as the node runs a statement: analysed, optimized, made physical and driven.
fn execute(
    plan: LogicalPlan,
    rows: &BTreeMap<TableName, RecordBatch>,
) -> teseladb_sqlplan::common::Result<Outcome> {
    let names = plan.schema().fields().iter().map(|f| f.name().clone()).collect();
    set_physical_expr_creator(Some(create_physical_expr));
    let config = OptimizerContext::new().with_skip_failing_rules(false);
    let plan = Analyzer::new().execute_and_check(plan, &config.options(), |_, _| {})?;
    let plan = Optimizer::new().optimize(plan, &config, |_, _| {})?;
    let physical = create_physical_plan_without_ranges(&plan)?;
    let mut root = physical.instantiate(&mut TracedScans(rows))?;
    let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX));
    let batches = Driver::new(&env, Budget::unlimited).run(&mut root)?;
    Ok(Outcome::Rows(names, rows_of(&batches)))
}

/// Runs `sql` with `params` in `session` over the traced cluster, as the node runs a statement of the BI port.
fn run_traced(session: &mut Session, sql: &str, params: &[Value]) -> Result<Outcome, String> {
    let mut statements = session.analyse(sql).map_err(|e| e.to_string())?;
    if statements.is_empty() {
        return Ok(Outcome::Empty);
    }
    let statement = statements.remove(0);
    let cluster = traced_cluster();
    let listed =
        visible(&cluster, "tdb", "shop", |db, _| db == "shop").map_err(|e| e.to_string())?;
    let vars = session.vars().clone();
    let tables = catalog_tables(&listed, &vars);
    let rows = traced_rows(&tables);
    let facts = SessionFacts { version: version_text(), backend_pid: 7 };
    let mut catalog = StatementCatalog::new("shop");
    for collection in ["orders", "big_orders", "customers"] {
        let name = TableName::new("shop", collection);
        catalog = catalog.with_table(name.clone(), &rows[&name].schema());
    }
    let catalog = register(catalog, &tables, functions(&listed, &vars, &facts));
    let answer = session.run(&statement, &catalog, params).map_err(|e| e.to_string())?;
    match answer {
        Answer::Plan(plan) => execute(plan, &rows).map_err(|e| e.to_string()),
        Answer::Rows(batch) => {
            let names = batch.schema().fields().iter().map(|f| f.name().clone()).collect();
            Ok(Outcome::Rows(names, rows_of(&[batch])))
        }
        Answer::Set => Ok(Outcome::Set),
        Answer::Accepted(_) | Answer::Cleaned => Ok(Outcome::Accepted),
    }
}

/// A parameter of a traced statement, as the BI port hands it to the session.
#[derive(Debug, Clone, Copy)]
enum Param {
    Int(i64),
    Text(&'static str),
}

/// What the tool expects from a traced statement.
#[derive(Debug, Clone, Copy)]
enum Expect {
    /// These rows in this order.
    Rows(&'static [&'static [Option<&'static str>]]),
    /// These rows in any order (the statement has no `ORDER BY`).
    AnyOrder(&'static [&'static [Option<&'static str>]]),
    /// So many rows (data whose text form the tool reads as it comes).
    Count(usize),
    /// At least these rows, among others (a list of the node's types or relations, which grows).
    Includes(&'static [&'static [Option<&'static str>]]),
    /// A `SET` done.
    Set,
    /// Accepted without an effect.
    Accepted,
    /// Nothing to run.
    Empty,
}

/// A statement of a trace and what the node owes the tool for it.
struct Traced {
    tool: &'static str,
    sql: &'static str,
    params: &'static [Param],
    /// The names of the columns the tool reads by name; `None` where it reads by position (an expression without
    /// an alias, whose name differs between servers).
    columns: &'static [Option<&'static str>],
    expect: Expect,
}

const T: Option<&str> = Some("t");
const F: Option<&str> = Some("f");
const N: Option<&str> = None;
const E: Option<&str> = Some("");

/// The columns of the protocol's terminal client's `\d orders` and the server's `format_type`, in order.
const ORDERS_ATTRIBUTES: &[&[Option<&str>]] = &[
    &[Some("_id"), Some("text"), N, T, N, E, E],
    &[Some("customer"), Some("text"), N, F, N, E, E],
    &[Some("country"), Some("text"), N, F, N, E, E],
    &[Some("total"), Some("numeric"), N, F, N, E, E],
    &[Some("items"), Some("bigint"), N, F, N, E, E],
    &[Some("weight"), Some("double precision"), N, F, N, E, E],
    &[Some("paid"), Some("boolean"), N, F, N, E, E],
    &[Some("created"), Some("timestamp with time zone"), N, F, N, E, E],
    &[Some("address"), Some("jsonb"), N, F, N, E, E],
    &[Some("_doc"), Some("bytea"), N, T, N, E, E],
];

const ORDERS_COLUMNS: &[&[Option<&str>]] = &[
    &[Some("_id"), Some("text")],
    &[Some("customer"), Some("text")],
    &[Some("country"), Some("text")],
    &[Some("total"), Some("numeric")],
    &[Some("items"), Some("bigint")],
    &[Some("weight"), Some("double precision")],
    &[Some("paid"), Some("boolean")],
    &[Some("created"), Some("timestamp with time zone")],
    &[Some("address"), Some("jsonb")],
    &[Some("_doc"), Some("bytea")],
];

const BY_COUNTRY_OVER_100: &[&[Option<&str>]] = &[
    &[Some("DE"), Some("41")],
    &[Some("ES"), Some("41")],
    &[Some("FR"), Some("40")],
    &[Some("PT"), Some("41")],
];

/// Metabase's columns of a table (`sync_schema`), with its parameters for one table.
const METABASE_COLUMNS: &str = r#"SELECT "c"."column_name" AS "name", CASE WHEN "c"."udt_schema" IN ('public', 'pg_catalog') THEN FORMAT('%s', "c"."udt_name") ELSE FORMAT('"%s"."%s"', "c"."udt_schema", "c"."udt_name") END AS "database-type", "c"."ordinal_position" - 1 AS "database-position", "c"."table_schema" AS "table-schema", "c"."table_name" AS "table-name", "pk"."column_name" IS NOT NULL AS "pk?", COL_DESCRIPTION(CAST(CAST(FORMAT('%I.%I', CAST("c"."table_schema" AS TEXT), CAST("c"."table_name" AS TEXT)) AS REGCLASS) AS OID), "c"."ordinal_position") AS "field-comment", (("column_default" IS NULL) OR (LOWER("column_default") = 'null')) AND ("is_nullable" = 'NO') AND NOT ((("column_default" IS NOT NULL) AND ("column_default" LIKE '%nextval(%')) OR ("is_identity" <> 'NO')) AS "database-required", "column_default" AS "database-default", (("column_default" IS NOT NULL) AND ("column_default" LIKE '%nextval(%')) OR ("is_identity" <> 'NO') AS "database-is-auto-increment", "is_generated" = $1 AS "database-is-generated", "is_nullable" = 'YES' AS "database-is-nullable" FROM "information_schema"."columns" AS "c" LEFT JOIN (SELECT "tc"."table_schema", "tc"."table_name", "kc"."column_name" FROM "information_schema"."table_constraints" AS "tc" INNER JOIN "information_schema"."key_column_usage" AS "kc" ON ("tc"."constraint_name" = "kc"."constraint_name") AND ("tc"."table_schema" = "kc"."table_schema") AND ("tc"."table_name" = "kc"."table_name") WHERE "tc"."constraint_type" = 'PRIMARY KEY') AS "pk" ON ("c"."table_schema" = "pk"."table_schema") AND ("c"."table_name" = "pk"."table_name") AND ("c"."column_name" = "pk"."column_name") WHERE c.table_schema !~ '^information_schema|catalog_history|pg_' AND ("c"."table_schema" IN ($2)) AND ("c"."table_name" IN ($3)) UNION ALL SELECT "pa"."attname" AS "name", CASE WHEN "ptn"."nspname" IN ('public', 'pg_catalog') THEN FORMAT('%s', "pt"."typname") ELSE FORMAT('"%s"."%s"', "ptn"."nspname", "pt"."typname") END AS "database-type", "pa"."attnum" - 1 AS "database-position", "pn"."nspname" AS "table-schema", "pc"."relname" AS "table-name", FALSE AS "pk?", NULL AS "field-comment", FALSE AS "database-required", NULL AS "database-default", FALSE AS "database-is-auto-increment", FALSE AS "database-is-generated", FALSE AS "database-is-nullable" FROM "pg_catalog"."pg_class" AS "pc" INNER JOIN "pg_catalog"."pg_namespace" AS "pn" ON "pn"."oid" = "pc"."relnamespace" INNER JOIN "pg_catalog"."pg_attribute" AS "pa" ON "pa"."attrelid" = "pc"."oid" INNER JOIN "pg_catalog"."pg_type" AS "pt" ON "pt"."oid" = "pa"."atttypid" INNER JOIN "pg_catalog"."pg_namespace" AS "ptn" ON "ptn"."oid" = "pt"."typnamespace" WHERE ("pc"."relkind" = 'm') AND ("pa"."attnum" >= 1) AND ("pn"."nspname" IN ($4)) AND ("pc"."relname" IN ($5)) ORDER BY "table-schema" ASC, "table-name" ASC, "database-position" ASC"#;

const METABASE_COLUMN_NAMES: &[Option<&str>] = &[
    Some("name"),
    Some("database-type"),
    Some("database-position"),
    Some("table-schema"),
    Some("table-name"),
    Some("pk?"),
    Some("field-comment"),
    Some("database-required"),
    Some("database-default"),
    Some("database-is-auto-increment"),
    Some("database-is-generated"),
    Some("database-is-nullable"),
];

/// Metabase's primary key of a table (the driver's `getPrimaryKeys`).
const METABASE_PRIMARY_KEY: &str = r#"SELECT        result.TABLE_CAT AS "TABLE_CAT",        result.TABLE_SCHEM AS "TABLE_SCHEM",        result.TABLE_NAME AS "TABLE_NAME",        result.COLUMN_NAME AS "COLUMN_NAME",        result.KEY_SEQ AS "KEY_SEQ",        result.PK_NAME AS "PK_NAME"FROM      (SELECT current_database() AS TABLE_CAT, n.nspname AS TABLE_SCHEM,   ct.relname AS TABLE_NAME, a.attname AS COLUMN_NAME,   (information_schema._pg_expandarray(con.conkey)).n AS KEY_SEQ, con.conname AS PK_NAME,   information_schema._pg_expandarray(con.conkey) AS KEYS, a.attnum AS A_ATTNUM FROM pg_catalog.pg_constraint con   JOIN pg_catalog.pg_class ct ON (con.conrelid = ct.oid)   JOIN pg_catalog.pg_namespace n ON (ct.relnamespace = n.oid)   JOIN pg_catalog.pg_attribute a ON (a.attrelid = ct.oid) WHERE con.contype = 'p'  AND n.nspname = $1 AND ct.relname = $2 ) result where  result.A_ATTNUM = (result.KEYS).x  ORDER BY result.table_name, result.pk_name, result.key_seq"#;

const METABASE_PRIMARY_KEY_NAMES: &[Option<&str>] = &[
    Some("TABLE_CAT"),
    Some("TABLE_SCHEM"),
    Some("TABLE_NAME"),
    Some("COLUMN_NAME"),
    Some("KEY_SEQ"),
    Some("PK_NAME"),
];

const METABASE_NOT_NULL_NAMES: &[Option<&str>] =
    &[Some("oid"), Some("attnum"), Some("attname"), Some("relname"), Some("nspname"), N, N];

/// Every distinct statement of the three traces, in the order the tools sent them. The relation identifiers the
/// protocol's server gave (16397 orders, 16411 big_orders, 16386 customers) are the node's here, because the tools
/// send back the identifier the previous statement answered.
const TRACED: &[Traced] = &[
    // The terminal client: `\l`.
    Traced {
        tool: "psql",
        sql: r#"SELECT
  d.datname as "Name",
  pg_catalog.pg_get_userbyid(d.datdba) as "Owner",
  pg_catalog.pg_encoding_to_char(d.encoding) as "Encoding",
  CASE d.datlocprovider WHEN 'b' THEN 'builtin' WHEN 'c' THEN 'libc' WHEN 'i' THEN 'icu' END AS "Locale Provider",
  d.datcollate as "Collate",
  d.datctype as "Ctype",
  d.datlocale as "Locale",
  d.daticurules as "ICU Rules",
  CASE WHEN pg_catalog.array_length(d.datacl, 1) = 0 THEN '(none)' ELSE pg_catalog.array_to_string(d.datacl, E'\n') END AS "Access privileges"
FROM pg_catalog.pg_database d
ORDER BY 1;"#,
        params: &[],
        columns: &[
            Some("Name"),
            Some("Owner"),
            Some("Encoding"),
            Some("Locale Provider"),
            Some("Collate"),
            Some("Ctype"),
            Some("Locale"),
            Some("ICU Rules"),
            Some("Access privileges"),
        ],
        // Only the databases of the user's tenant (FR-079).
        expect: Expect::Rows(&[&[
            Some("shop"),
            Some("tdb"),
            Some("UTF8"),
            Some("libc"),
            Some("C"),
            Some("C"),
            N,
            N,
            N,
        ]]),
    },
    // `\dn`.
    Traced {
        tool: "psql",
        sql: r#"SELECT n.nspname AS "Name",
  pg_catalog.pg_get_userbyid(n.nspowner) AS "Owner"
FROM pg_catalog.pg_namespace n
WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
ORDER BY 1;"#,
        params: &[],
        columns: &[Some("Name"), Some("Owner")],
        expect: Expect::Rows(&[&[Some("shop"), Some("tdb")]]),
    },
    // `\dt`.
    Traced {
        tool: "psql",
        sql: r#"SELECT n.nspname as "Schema",
  c.relname as "Name",
  CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' WHEN 'i' THEN 'index' WHEN 'S' THEN 'sequence' WHEN 't' THEN 'TOAST table' WHEN 'f' THEN 'foreign table' WHEN 'p' THEN 'partitioned table' WHEN 'I' THEN 'partitioned index' END as "Type",
  pg_catalog.pg_get_userbyid(c.relowner) as "Owner"
FROM pg_catalog.pg_class c
     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
     LEFT JOIN pg_catalog.pg_am am ON am.oid = c.relam
WHERE c.relkind IN ('r','p','')
      AND n.nspname <> 'pg_catalog'
      AND n.nspname !~ '^pg_toast'
      AND n.nspname <> 'information_schema'
  AND pg_catalog.pg_table_is_visible(c.oid)
ORDER BY 1,2;"#,
        params: &[],
        columns: &[Some("Schema"), Some("Name"), Some("Type"), Some("Owner")],
        expect: Expect::Rows(&[
            &[Some("shop"), Some("customers"), Some("table"), Some("tdb")],
            &[Some("shop"), Some("orders"), Some("table"), Some("tdb")],
        ]),
    },
    // `\d orders`: the relation by its name.
    Traced {
        tool: "psql",
        sql: r#"SELECT c.oid,
  n.nspname,
  c.relname
FROM pg_catalog.pg_class c
     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE c.relname OPERATOR(pg_catalog.~) '^(orders)$' COLLATE pg_catalog.default
  AND pg_catalog.pg_table_is_visible(c.oid)
ORDER BY 2, 3;"#,
        params: &[],
        columns: &[Some("oid"), Some("nspname"), Some("relname")],
        expect: Expect::Rows(&[&[Some(ORDERS_OID), Some("shop"), Some("orders")]]),
    },
    // `\d orders`: what the relation is.
    Traced {
        tool: "psql",
        sql: r#"SELECT c.relchecks, c.relkind, c.relhasindex, c.relhasrules, c.relhastriggers, c.relrowsecurity, c.relforcerowsecurity, false AS relhasoids, c.relispartition, '', c.reltablespace, CASE WHEN c.reloftype = 0 THEN '' ELSE c.reloftype::pg_catalog.regtype::pg_catalog.text END, c.relpersistence, c.relreplident, am.amname
FROM pg_catalog.pg_class c
 LEFT JOIN pg_catalog.pg_class tc ON (c.reltoastrelid = tc.oid)
LEFT JOIN pg_catalog.pg_am am ON (c.relam = am.oid)
WHERE c.oid = '100004';"#,
        params: &[],
        columns: &[
            Some("relchecks"),
            Some("relkind"),
            Some("relhasindex"),
            Some("relhasrules"),
            Some("relhastriggers"),
            Some("relrowsecurity"),
            Some("relforcerowsecurity"),
            Some("relhasoids"),
            Some("relispartition"),
            N,
            Some("reltablespace"),
            N,
            Some("relpersistence"),
            Some("relreplident"),
            Some("amname"),
        ],
        expect: Expect::Rows(&[&[
            Some("0"),
            Some("r"),
            T,
            F,
            F,
            F,
            F,
            F,
            F,
            E,
            Some("0"),
            E,
            Some("p"),
            Some("d"),
            Some("heap"),
        ]]),
    },
    // `\d orders`: its columns.
    Traced {
        tool: "psql",
        sql: r#"SELECT a.attname,
  pg_catalog.format_type(a.atttypid, a.atttypmod),
  (SELECT pg_catalog.pg_get_expr(d.adbin, d.adrelid, true)
   FROM pg_catalog.pg_attrdef d
   WHERE d.adrelid = a.attrelid AND d.adnum = a.attnum AND a.atthasdef),
  a.attnotnull,
  (SELECT c.collname FROM pg_catalog.pg_collation c, pg_catalog.pg_type t
   WHERE c.oid = a.attcollation AND t.oid = a.atttypid AND a.attcollation <> t.typcollation) AS attcollation,
  a.attidentity,
  a.attgenerated
FROM pg_catalog.pg_attribute a
WHERE a.attrelid = '100004' AND a.attnum > 0 AND NOT a.attisdropped
ORDER BY a.attnum;"#,
        params: &[],
        columns: &[
            Some("attname"),
            N,
            N,
            Some("attnotnull"),
            Some("attcollation"),
            Some("attidentity"),
            Some("attgenerated"),
        ],
        expect: Expect::Rows(ORDERS_ATTRIBUTES),
    },
    // `\d orders`: its indexes.
    Traced {
        tool: "psql",
        sql: r#"SELECT c2.relname, i.indisprimary, i.indisunique, i.indisclustered, i.indisvalid, pg_catalog.pg_get_indexdef(i.indexrelid, 0, true),
  pg_catalog.pg_get_constraintdef(con.oid, true), contype, condeferrable, condeferred, i.indisreplident, c2.reltablespace, con.conperiod
FROM pg_catalog.pg_class c, pg_catalog.pg_class c2, pg_catalog.pg_index i
  LEFT JOIN pg_catalog.pg_constraint con ON (conrelid = i.indrelid AND conindid = i.indexrelid AND contype IN ('p','u','x'))
WHERE c.oid = '100004' AND c.oid = i.indrelid AND i.indexrelid = c2.oid
ORDER BY i.indisprimary DESC, c2.relname;"#,
        params: &[],
        columns: &[
            Some("relname"),
            Some("indisprimary"),
            Some("indisunique"),
            Some("indisclustered"),
            Some("indisvalid"),
            N,
            N,
            Some("contype"),
            Some("condeferrable"),
            Some("condeferred"),
            Some("indisreplident"),
            Some("reltablespace"),
            Some("conperiod"),
        ],
        expect: Expect::Rows(&[&[
            Some("orders_pkey"),
            T,
            T,
            F,
            T,
            Some("CREATE UNIQUE INDEX orders_pkey ON orders USING btree (_id)"),
            Some("PRIMARY KEY (_id)"),
            Some("p"),
            F,
            F,
            F,
            Some("0"),
            F,
        ]]),
    },
    // `\d orders`: foreign keys from it.
    Traced {
        tool: "psql",
        sql: r#"SELECT true as sametable, conname,
  pg_catalog.pg_get_constraintdef(r.oid, true) as condef,
  conrelid::pg_catalog.regclass AS ontable
FROM pg_catalog.pg_constraint r
WHERE r.conrelid = '100004' AND r.contype = 'f'
     AND conparentid = 0
ORDER BY conname"#,
        params: &[],
        columns: &[Some("sametable"), Some("conname"), Some("condef"), Some("ontable")],
        expect: Expect::Rows(&[]),
    },
    // `\d orders`: foreign keys to it.
    Traced {
        tool: "psql",
        sql: r#"SELECT conname, conrelid::pg_catalog.regclass AS ontable,
       pg_catalog.pg_get_constraintdef(oid, true) AS condef
  FROM pg_catalog.pg_constraint c
 WHERE confrelid IN (SELECT pg_catalog.pg_partition_ancestors('100004')
                     UNION ALL VALUES ('100004'::pg_catalog.regclass))
       AND contype = 'f' AND conparentid = 0
ORDER BY conname;"#,
        params: &[],
        columns: &[Some("conname"), Some("ontable"), Some("condef")],
        expect: Expect::Rows(&[]),
    },
    // `\d orders`: row security policies.
    Traced {
        tool: "psql",
        sql: r#"SELECT pol.polname, pol.polpermissive,
  CASE WHEN pol.polroles = '{0}' THEN NULL ELSE pg_catalog.array_to_string(array(select rolname from pg_catalog.pg_roles where oid = any (pol.polroles) order by 1),',') END,
  pg_catalog.pg_get_expr(pol.polqual, pol.polrelid),
  pg_catalog.pg_get_expr(pol.polwithcheck, pol.polrelid),
  CASE pol.polcmd
    WHEN 'r' THEN 'SELECT'
    WHEN 'a' THEN 'INSERT'
    WHEN 'w' THEN 'UPDATE'
    WHEN 'd' THEN 'DELETE'
    END AS cmd
FROM pg_catalog.pg_policy pol
WHERE pol.polrelid = '100004' ORDER BY 1;"#,
        params: &[],
        columns: &[Some("polname"), Some("polpermissive"), N, N, N, Some("cmd")],
        expect: Expect::Rows(&[]),
    },
    // `\d orders`: extended statistics.
    Traced {
        tool: "psql",
        sql: r#"SELECT oid, stxrelid::pg_catalog.regclass, stxnamespace::pg_catalog.regnamespace::pg_catalog.text AS nsp, stxname,
pg_catalog.pg_get_statisticsobjdef_columns(oid) AS columns,
  'd' = any(stxkind) AS ndist_enabled,
  'f' = any(stxkind) AS deps_enabled,
  'm' = any(stxkind) AS mcv_enabled,
stxstattarget
FROM pg_catalog.pg_statistic_ext
WHERE stxrelid = '100004'
ORDER BY nsp, stxname;"#,
        params: &[],
        columns: &[
            Some("oid"),
            N,
            Some("nsp"),
            Some("stxname"),
            Some("columns"),
            Some("ndist_enabled"),
            Some("deps_enabled"),
            Some("mcv_enabled"),
            Some("stxstattarget"),
        ],
        expect: Expect::Rows(&[]),
    },
    // `\d orders`: publications.
    Traced {
        tool: "psql",
        sql: r#"SELECT pubname
     , NULL
     , NULL
FROM pg_catalog.pg_publication p
     JOIN pg_catalog.pg_publication_namespace pn ON p.oid = pn.pnpubid
     JOIN pg_catalog.pg_class pc ON pc.relnamespace = pn.pnnspid
WHERE pc.oid ='100004' and pg_catalog.pg_relation_is_publishable('100004')
UNION
SELECT pubname
     , pg_get_expr(pr.prqual, c.oid)
     , (CASE WHEN pr.prattrs IS NOT NULL THEN
         (SELECT string_agg(attname, ', ')
           FROM pg_catalog.generate_series(0, pg_catalog.array_upper(pr.prattrs::pg_catalog.int2[], 1)) s,
                pg_catalog.pg_attribute
          WHERE attrelid = pr.prrelid AND attnum = prattrs[s])
        ELSE NULL END) FROM pg_catalog.pg_publication p
     JOIN pg_catalog.pg_publication_rel pr ON p.oid = pr.prpubid
     JOIN pg_catalog.pg_class c ON c.oid = pr.prrelid
WHERE pr.prrelid = '100004'
UNION
SELECT pubname
     , NULL
     , NULL
FROM pg_catalog.pg_publication p
WHERE p.puballtables AND pg_catalog.pg_relation_is_publishable('100004')
ORDER BY 1;"#,
        params: &[],
        columns: &[Some("pubname"), N, N],
        expect: Expect::Rows(&[]),
    },
    // `\d orders`: the tables it inherits from.
    Traced {
        tool: "psql",
        sql: r#"SELECT c.oid::pg_catalog.regclass
FROM pg_catalog.pg_class c, pg_catalog.pg_inherits i
WHERE c.oid = i.inhparent AND i.inhrelid = '100004'
  AND c.relkind != 'p' AND c.relkind != 'I'
ORDER BY inhseqno;"#,
        params: &[],
        columns: &[N],
        expect: Expect::Rows(&[]),
    },
    // `\d orders`: its partitions.
    Traced {
        tool: "psql",
        sql: r#"SELECT c.oid::pg_catalog.regclass, c.relkind, inhdetachpending, pg_catalog.pg_get_expr(c.relpartbound, c.oid)
FROM pg_catalog.pg_class c, pg_catalog.pg_inherits i
WHERE c.oid = i.inhrelid AND i.inhparent = '100004'
ORDER BY pg_catalog.pg_get_expr(c.relpartbound, c.oid) = 'DEFAULT', c.oid::pg_catalog.regclass::pg_catalog.text;"#,
        params: &[],
        columns: &[N, Some("relkind"), Some("inhdetachpending"), N],
        expect: Expect::Rows(&[]),
    },
    Traced {
        tool: "psql",
        sql: "SELECT country, count(*) AS n, sum(total) AS total FROM orders GROUP BY country ORDER BY country;",
        params: &[],
        columns: &[Some("country"), Some("n"), Some("total")],
        expect: Expect::Rows(&[
            &[Some("DE"), Some("50"), Some("12887.50")],
            &[Some("ES"), Some("50"), Some("12700.00")],
            &[Some("FR"), Some("50"), Some("12525.00")],
            &[Some("PT"), Some("50"), Some("12662.50")],
        ]),
    },
    // `\bind 5 \g`: the extended protocol, its parameter sent as text and announced as `text`.
    Traced {
        tool: "psql",
        sql: "SELECT _id, total FROM orders WHERE items > $1 ORDER BY _id LIMIT 3 ",
        params: &[Param::Int(5)],
        columns: &[Some("_id"), Some("total")],
        expect: Expect::Rows(&[
            &[Some("o103"), Some("311.75")],
            &[Some("o104"), Some("348.00")],
            &[Some("o110"), Some("70.50")],
        ]),
    },
    // Grafana: the health check of the data source.
    Traced { tool: "grafana", sql: ";", params: &[], columns: &[], expect: Expect::Empty },
    // `$__timeGroupAlias(created, '1h')` and `$__timeFilter(created)`, expanded by Grafana.
    Traced {
        tool: "grafana",
        sql: r#"SELECT floor(extract(epoch from created)/3600)*3600 AS "time", count(*) AS orders FROM orders WHERE created BETWEEN '2026-09-15T00:00:00Z' AND '2026-11-02T00:00:00Z' GROUP BY 1 ORDER BY 1"#,
        params: &[],
        columns: &[Some("time"), Some("orders")],
        expect: Expect::Count(200),
    },
    Traced {
        tool: "grafana",
        sql: "SELECT country, avg(total) AS avg_total FROM orders WHERE created BETWEEN '2026-09-15T00:00:00Z' AND '2026-11-02T00:00:00Z' GROUP BY country",
        params: &[],
        columns: &[Some("country"), Some("avg_total")],
        expect: Expect::Count(4),
    },
    // A variable's query.
    Traced {
        tool: "grafana",
        sql: "SELECT DISTINCT country FROM orders ORDER BY 1",
        params: &[],
        columns: &[Some("country")],
        expect: Expect::Rows(&[&[Some("DE")], &[Some("ES")], &[Some("FR")], &[Some("PT")]]),
    },
    // The settings of the data source: the server's version, as the major number the node announces.
    Traced {
        tool: "grafana",
        sql: "SELECT current_setting('server_version_num')::int/100 as version",
        params: &[],
        columns: &[Some("version")],
        expect: Expect::Rows(&[&[Some("1600")]]),
    },
    Traced {
        tool: "grafana",
        sql: "SELECT extversion FROM pg_extension WHERE extname = 'timescaledb'",
        params: &[],
        columns: &[Some("extversion")],
        expect: Expect::Rows(&[]),
    },
    // The query builder: the tables, without schema for those of the session's search path.
    Traced {
        tool: "grafana",
        sql: r#"SELECT
    CASE WHEN
          quote_ident(table_schema) IN (
          SELECT
            CASE WHEN trim(s[i]) = '"$user"' THEN user ELSE trim(s[i]) END
          FROM
            generate_series(
              array_lower(string_to_array(current_setting('search_path'),','),1),
              array_upper(string_to_array(current_setting('search_path'),','),1)
            ) as i,
            string_to_array(current_setting('search_path'),',') s
          )
      THEN quote_ident(table_name)
      ELSE quote_ident(table_schema) || '.' || quote_ident(table_name)
    END AS "table"
    FROM information_schema.tables
    WHERE quote_ident(table_schema) NOT IN ('information_schema',
                             'pg_catalog',
                             '_timescaledb_cache',
                             '_timescaledb_catalog',
                             '_timescaledb_internal',
                             '_timescaledb_config',
                             'timescaledb_information',
                             'timescaledb_experimental')
    ORDER BY CASE WHEN
          quote_ident(table_schema) IN (
          SELECT
            CASE WHEN trim(s[i]) = '"$user"' THEN user ELSE trim(s[i]) END
          FROM
            generate_series(
              array_lower(string_to_array(current_setting('search_path'),','),1),
              array_upper(string_to_array(current_setting('search_path'),','),1)
            ) as i,
            string_to_array(current_setting('search_path'),',') s
          ) THEN 0 ELSE 1 END, 1"#,
        params: &[],
        columns: &[Some("table")],
        expect: Expect::Rows(&[&[Some("big_orders")], &[Some("customers")], &[Some("orders")]]),
    },
    // The query builder: the columns of a table.
    Traced {
        tool: "grafana",
        sql: r#"SELECT quote_ident(column_name) AS "column", data_type AS "type"
    FROM information_schema.columns
    WHERE
      CASE WHEN array_length(parse_ident('orders'),1) = 2
        THEN quote_ident(table_schema) = (parse_ident('orders'))[1]
          AND quote_ident(table_name) = (parse_ident('orders'))[2]
        ELSE quote_ident(table_name) = 'orders'
          AND
          quote_ident(table_schema) IN (
          SELECT
            CASE WHEN trim(s[i]) = '"$user"' THEN user ELSE trim(s[i]) END
          FROM
            generate_series(
              array_lower(string_to_array(current_setting('search_path'),','),1),
              array_upper(string_to_array(current_setting('search_path'),','),1)
            ) as i,
            string_to_array(current_setting('search_path'),',') s
          )
      END"#,
        params: &[],
        columns: &[Some("column"), Some("type")],
        expect: Expect::AnyOrder(ORDERS_COLUMNS),
    },
    // Metabase: each connection of its pool names itself and checks it is alive.
    Traced {
        tool: "metabase",
        sql: "SET application_name = 'Metabase v0.65.7.4 [adb61ea5-049d-49b8-8299-d1eed706cf93]'",
        params: &[],
        columns: &[],
        expect: Expect::Set,
    },
    Traced {
        tool: "metabase",
        sql: "SELECT 1",
        params: &[],
        columns: &[N],
        expect: Expect::Rows(&[&[Some("1")]]),
    },
    Traced {
        tool: "metabase",
        sql: "SHOW TRANSACTION ISOLATION LEVEL",
        params: &[],
        columns: &[Some("name"), Some("value")],
        expect: Expect::Rows(&[&[Some("transaction_isolation"), Some("read committed")]]),
    },
    Traced {
        tool: "metabase",
        sql: "select current_catalog",
        params: &[],
        columns: &[N],
        expect: Expect::Rows(&[&[Some("shop")]]),
    },
    Traced {
        tool: "metabase",
        sql: "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL READ UNCOMMITTED",
        params: &[],
        columns: &[],
        expect: Expect::Set,
    },
    Traced {
        tool: "metabase",
        sql: "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL READ COMMITTED",
        params: &[],
        columns: &[],
        expect: Expect::Set,
    },
    Traced {
        tool: "metabase",
        sql: "show timezone",
        params: &[],
        columns: &[Some("name"), Some("value")],
        expect: Expect::Rows(&[&[Some("timezone"), Some("UTC")]]),
    },
    Traced {
        tool: "metabase",
        sql: "select current_schema()",
        params: &[],
        columns: &[N],
        expect: Expect::Rows(&[&[Some("shop")]]),
    },
    // The driver's `getSchemas`.
    Traced {
        tool: "metabase",
        sql: r#"SELECT nspname AS "TABLE_SCHEM", current_database() AS "TABLE_CATALOG" FROM pg_catalog.pg_namespace  WHERE nspname <> 'pg_toast' AND (nspname !~ '^pg_temp_'  OR nspname = (pg_catalog.current_schemas(true))[1]) AND (nspname !~ '^pg_toast_temp_'  OR nspname = replace((pg_catalog.current_schemas(true))[1], 'pg_temp_', 'pg_toast_temp_'))  ORDER BY "TABLE_SCHEM""#,
        params: &[],
        columns: &[Some("TABLE_SCHEM"), Some("TABLE_CATALOG")],
        expect: Expect::Rows(&[
            &[Some("information_schema"), Some("shop")],
            &[Some("pg_catalog"), Some("shop")],
            &[Some("shop"), Some("shop")],
        ]),
    },
    // What the user may do with each table.
    Traced {
        tool: "metabase",
        sql: r#"with table_privileges as (
 select
   NULL as role,
   t.schemaname as schema,
   t.objectname as table,
   pg_catalog.has_any_column_privilege(current_user, '"' || replace(t.schemaname, '"', '""') || '"' || '.' || '"' || replace(t.objectname, '"', '""') || '"',  'update') as update,
   pg_catalog.has_any_column_privilege(current_user, '"' || replace(t.schemaname, '"', '""') || '"' || '.' || '"' || replace(t.objectname, '"', '""') || '"',  'select') as select,
   pg_catalog.has_any_column_privilege(current_user, '"' || replace(t.schemaname, '"', '""') || '"' || '.' || '"' || replace(t.objectname, '"', '""') || '"',  'insert') as insert,
   pg_catalog.has_table_privilege(     current_user, '"' || replace(t.schemaname, '"', '""') || '"' || '.' || '"' || replace(t.objectname, '"', '""') || '"',  'delete') as delete
 from (
   select schemaname, tablename as objectname from pg_catalog.pg_tables
   union
   select schemaname, viewname as objectname from pg_catalog.pg_views
   union
   select schemaname, matviewname as objectname from pg_catalog.pg_matviews
 ) t
 where t.schemaname !~ '^pg_'
   and t.schemaname <> 'information_schema'
   and pg_catalog.has_schema_privilege(current_user, t.schemaname, 'usage')
)
select t.*
from table_privileges t"#,
        params: &[],
        columns: &[
            Some("role"),
            Some("schema"),
            Some("table"),
            Some("update"),
            Some("select"),
            Some("insert"),
            Some("delete"),
        ],
        expect: Expect::AnyOrder(&[
            &[N, Some("shop"), Some("big_orders"), T, T, T, T],
            &[N, Some("shop"), Some("customers"), T, T, T, T],
            &[N, Some("shop"), Some("orders"), T, T, T, T],
        ]),
    },
    // `sync_schema`: the tables.
    Traced {
        tool: "metabase",
        sql: r#"SELECT "n"."nspname" AS "schema", "c"."relname" AS "name", CASE "c"."relkind" WHEN 'r' THEN 'TABLE' WHEN 'p' THEN 'PARTITIONED TABLE' WHEN 'v' THEN 'VIEW' WHEN 'f' THEN 'FOREIGN TABLE' WHEN 'm' THEN 'MATERIALIZED VIEW' ELSE NULL END AS "type", "d"."description" AS "description", NULLIF("stat"."n_live_tup", $1) AS "estimated_row_count" FROM "pg_catalog"."pg_class" AS "c" INNER JOIN "pg_catalog"."pg_namespace" AS "n" ON "c"."relnamespace" = "n"."oid" LEFT JOIN "pg_catalog"."pg_description" AS "d" ON ("c"."oid" = "d"."objoid") AND ("d"."objsubid" = $2) AND ("d"."classoid" = 'pg_class'::regclass) LEFT JOIN "pg_stat_user_tables" AS "stat" ON ("n"."nspname" = "stat"."schemaname") AND ("c"."relname" = "stat"."relname") WHERE ("c"."relnamespace" = "n"."oid") AND ("n"."nspname" !~ $3) AND ("n"."nspname" <> $4) AND c.relkind in ('r', 'p', 'v', 'f', 'm') AND ("n"."nspname" IN ($5, $6)) ORDER BY "type" ASC, "schema" ASC, "name" ASC"#,
        params: &[
            Param::Int(0),
            Param::Int(0),
            Param::Text("^pg_"),
            Param::Text("information_schema"),
            Param::Text("shop"),
            Param::Text("public"),
        ],
        columns: &[
            Some("schema"),
            Some("name"),
            Some("type"),
            Some("description"),
            Some("estimated_row_count"),
        ],
        // The catalogue does not count rows: no estimate, which the tool takes as unknown.
        expect: Expect::Rows(&[
            &[Some("shop"), Some("customers"), Some("TABLE"), N, N],
            &[Some("shop"), Some("orders"), Some("TABLE"), N, N],
            &[Some("shop"), Some("big_orders"), Some("VIEW"), N, N],
        ]),
    },
    Traced {
        tool: "metabase",
        sql: "SELECT nspname, typname FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE t.oid IN (SELECT DISTINCT enumtypid FROM pg_enum e)",
        params: &[],
        columns: &[Some("nspname"), Some("typname")],
        expect: Expect::Rows(&[]),
    },
    Traced {
        tool: "metabase",
        sql: "BEGIN READ ONLY",
        params: &[],
        columns: &[],
        expect: Expect::Accepted,
    },
    // `sync_schema`: the columns of each table, then its primary key.
    Traced {
        tool: "metabase",
        sql: METABASE_COLUMNS,
        params: &[
            Param::Text("ALWAYS"),
            Param::Text("shop"),
            Param::Text("big_orders"),
            Param::Text("shop"),
            Param::Text("big_orders"),
        ],
        columns: METABASE_COLUMN_NAMES,
        expect: Expect::Count(10),
    },
    Traced {
        tool: "metabase",
        sql: METABASE_COLUMNS,
        params: &[
            Param::Text("ALWAYS"),
            Param::Text("shop"),
            Param::Text("customers"),
            Param::Text("shop"),
            Param::Text("customers"),
        ],
        columns: METABASE_COLUMN_NAMES,
        expect: Expect::Count(5),
    },
    Traced {
        tool: "metabase",
        sql: METABASE_PRIMARY_KEY,
        params: &[Param::Text("shop"), Param::Text("big_orders")],
        columns: METABASE_PRIMARY_KEY_NAMES,
        expect: Expect::Rows(&[]),
    },
    Traced {
        tool: "metabase",
        sql: METABASE_PRIMARY_KEY,
        params: &[Param::Text("shop"), Param::Text("orders")],
        columns: METABASE_PRIMARY_KEY_NAMES,
        expect: Expect::Rows(&[&[
            Some("shop"),
            Some("shop"),
            Some("orders"),
            Some("_id"),
            Some("1"),
            Some("orders_pkey"),
        ]]),
    },
    // The fingerprint of a JSON column: its values, cut at 50,000 characters.
    Traced {
        tool: "metabase",
        sql: r#"SELECT CASE WHEN 50000 < LENGTH(CAST("shop"."big_orders"."address" AS TEXT)) THEN NULL ELSE "shop"."big_orders"."address" END AS "address" FROM "shop"."big_orders" LIMIT 500"#,
        params: &[],
        columns: &[Some("address")],
        expect: Expect::Count(163),
    },
    Traced {
        tool: "metabase",
        sql: "ROLLBACK",
        params: &[],
        columns: &[],
        expect: Expect::Accepted,
    },
    Traced {
        tool: "metabase",
        sql: r#"SELECT CASE WHEN 50000 < LENGTH(CAST("shop"."orders"."address" AS TEXT)) THEN NULL ELSE "shop"."orders"."address" END AS "address" FROM "shop"."orders" INNER JOIN ((SELECT "shop"."orders"."_id" FROM "shop"."orders" ORDER BY "shop"."orders"."_id" ASC LIMIT $1) UNION ALL (SELECT "shop"."orders"."_id" FROM "shop"."orders" ORDER BY "shop"."orders"."_id" DESC LIMIT $2)) AS "result" ON ("result"."_id" = "shop"."orders"."_id")"#,
        params: &[Param::Int(250), Param::Int(250)],
        columns: &[Some("address")],
        expect: Expect::Count(400),
    },
    // `sync_schema`: foreign keys.
    Traced {
        tool: "metabase",
        sql: r#"SELECT "fk_ns"."nspname" AS "fk-table-schema", "fk_table"."relname" AS "fk-table-name", "fk_column"."attname" AS "fk-column-name", "pk_ns"."nspname" AS "pk-table-schema", "pk_table"."relname" AS "pk-table-name", "pk_column"."attname" AS "pk-column-name" FROM "pg_constraint" AS "c" INNER JOIN "pg_class" AS "fk_table" ON "c"."conrelid" = "fk_table"."oid" INNER JOIN "pg_namespace" AS "fk_ns" ON "c"."connamespace" = "fk_ns"."oid" INNER JOIN "pg_attribute" AS "fk_column" ON "c"."conrelid" = "fk_column"."attrelid" INNER JOIN "pg_class" AS "pk_table" ON "c"."confrelid" = "pk_table"."oid" INNER JOIN "pg_namespace" AS "pk_ns" ON "pk_table"."relnamespace" = "pk_ns"."oid" INNER JOIN "pg_attribute" AS "pk_column" ON "c"."confrelid" = "pk_column"."attrelid" WHERE fk_ns.nspname !~ '^information_schema|catalog_history|pg_' AND ("c"."contype" = 'f'::char) AND ("fk_column"."attnum" = ANY(c.conkey)) AND ("pk_column"."attnum" = ANY(c.confkey)) AND ("fk_ns"."nspname" IN ($1)) ORDER BY "fk-table-schema" ASC, "fk-table-name" ASC"#,
        params: &[Param::Text("shop")],
        columns: &[
            Some("fk-table-schema"),
            Some("fk-table-name"),
            Some("fk-column-name"),
            Some("pk-table-schema"),
            Some("pk-table-name"),
            Some("pk-column-name"),
        ],
        expect: Expect::Rows(&[]),
    },
    // The field values scan: the fields of a JSON column unfolded by path, then the text columns cut.
    Traced {
        tool: "metabase",
        sql: r##"-- Metabase
SELECT SUBSTRING(("shop"."big_orders"."address"#>> (array[$1]::text[]))::text, 1, 1234) AS "substring1760", SUBSTRING("shop"."big_orders"."_id", 1, 1234) AS "substring1761", SUBSTRING(("shop"."big_orders"."address"#>> (array[$2]::text[]))::text, 1, 1234) AS "substring1762", SUBSTRING("shop"."big_orders"."customer", 1, 1234) AS "substring1763", SUBSTRING("shop"."big_orders"."country", 1, 1234) AS "substring1764", "shop"."big_orders"."total" AS "total", "shop"."big_orders"."items" AS "items", "shop"."big_orders"."weight" AS "weight", "shop"."big_orders"."paid" AS "paid", "shop"."big_orders"."created" AS "created" FROM "shop"."big_orders" LIMIT 10000"##,
        params: &[Param::Text("city"), Param::Text("zip")],
        columns: &[
            Some("substring1760"),
            Some("substring1761"),
            Some("substring1762"),
            Some("substring1763"),
            Some("substring1764"),
            Some("total"),
            Some("items"),
            Some("weight"),
            Some("paid"),
            Some("created"),
        ],
        expect: Expect::Count(163),
    },
    // Which of the scanned columns may be NULL (the driver's result set metadata).
    Traced {
        tool: "metabase",
        sql: "SELECT c.oid, a.attnum, a.attname, c.relname, n.nspname, a.attnotnull OR (t.typtype = 'd' AND t.typnotnull), a.attidentity != '' OR pg_catalog.pg_get_expr(d.adbin, d.adrelid) LIKE '%nextval(%' FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON (c.relnamespace = n.oid) JOIN pg_catalog.pg_attribute a ON (c.oid = a.attrelid) JOIN pg_catalog.pg_type t ON (a.atttypid = t.oid) LEFT JOIN pg_catalog.pg_attrdef d ON (d.adrelid = a.attrelid AND d.adnum = a.attnum) JOIN (SELECT 100000 AS oid , 4 AS attnum UNION ALL SELECT 100000, 5 UNION ALL SELECT 100000, 6 UNION ALL SELECT 100000, 7 UNION ALL SELECT 100000, 8) vals ON (c.oid = vals.oid AND a.attnum = vals.attnum) where c.oid in (100000)",
        params: &[],
        columns: METABASE_NOT_NULL_NAMES,
        expect: Expect::AnyOrder(&[
            &[
                Some(BIG_ORDERS_OID),
                Some("4"),
                Some("total"),
                Some("big_orders"),
                Some("shop"),
                F,
                N,
            ],
            &[
                Some(BIG_ORDERS_OID),
                Some("5"),
                Some("items"),
                Some("big_orders"),
                Some("shop"),
                F,
                N,
            ],
            &[
                Some(BIG_ORDERS_OID),
                Some("6"),
                Some("weight"),
                Some("big_orders"),
                Some("shop"),
                F,
                N,
            ],
            &[
                Some(BIG_ORDERS_OID),
                Some("7"),
                Some("paid"),
                Some("big_orders"),
                Some("shop"),
                F,
                N,
            ],
            &[
                Some(BIG_ORDERS_OID),
                Some("8"),
                Some("created"),
                Some("big_orders"),
                Some("shop"),
                F,
                N,
            ],
        ]),
    },
    Traced {
        tool: "metabase",
        sql: r#"-- Metabase
SELECT SUBSTRING("shop"."customers"."name", 1, 1234) AS "substring1898", SUBSTRING("shop"."customers"."country", 1, 1234) AS "substring1899", "shop"."customers"."since" AS "since" FROM "shop"."customers" LIMIT 10000"#,
        params: &[],
        columns: &[Some("substring1898"), Some("substring1899"), Some("since")],
        expect: Expect::Count(20),
    },
    Traced {
        tool: "metabase",
        sql: "SELECT c.oid, a.attnum, a.attname, c.relname, n.nspname, a.attnotnull OR (t.typtype = 'd' AND t.typnotnull), a.attidentity != '' OR pg_catalog.pg_get_expr(d.adbin, d.adrelid) LIKE '%nextval(%' FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON (c.relnamespace = n.oid) JOIN pg_catalog.pg_attribute a ON (c.oid = a.attrelid) JOIN pg_catalog.pg_type t ON (a.atttypid = t.oid) LEFT JOIN pg_catalog.pg_attrdef d ON (d.adrelid = a.attrelid AND d.adnum = a.attnum) JOIN (SELECT 100002 AS oid , 4 AS attnum) vals ON (c.oid = vals.oid AND a.attnum = vals.attnum) where c.oid in (100002)",
        params: &[],
        columns: METABASE_NOT_NULL_NAMES,
        expect: Expect::Rows(&[&[
            Some("100002"),
            Some("4"),
            Some("since"),
            Some("customers"),
            Some("shop"),
            F,
            N,
        ]]),
    },
    Traced {
        tool: "metabase",
        sql: r##"-- Metabase
SELECT SUBSTRING(("shop"."orders"."address"#>> (array[$1]::text[]))::text, 1, 1234) AS "substring1939", SUBSTRING(("shop"."orders"."address"#>> (array[$2]::text[]))::text, 1, 1234) AS "substring1940", SUBSTRING("shop"."orders"."customer", 1, 1234) AS "substring1941", SUBSTRING("shop"."orders"."country", 1, 1234) AS "substring1942", "shop"."orders"."total" AS "total", "shop"."orders"."items" AS "items", "shop"."orders"."weight" AS "weight", "shop"."orders"."paid" AS "paid", "shop"."orders"."created" AS "created" FROM "shop"."orders" LIMIT 10000"##,
        params: &[Param::Text("city"), Param::Text("zip")],
        columns: &[
            Some("substring1939"),
            Some("substring1940"),
            Some("substring1941"),
            Some("substring1942"),
            Some("total"),
            Some("items"),
            Some("weight"),
            Some("paid"),
            Some("created"),
        ],
        expect: Expect::Count(200),
    },
    // The question: orders over 100 by country.
    Traced {
        tool: "metabase",
        sql: r#"-- Metabase:: userID: 1 queryType: MBQL queryHash: 43aaf94514e1811904dcd07f86e5846d82ccae245192d4aee8e49411dce57c28
SELECT "shop"."orders"."country" AS "country", COUNT(*) AS "count" FROM "shop"."orders" WHERE "shop"."orders"."total" > 100 GROUP BY "shop"."orders"."country" ORDER BY "shop"."orders"."country" ASC"#,
        params: &[],
        columns: &[Some("country"), Some("count")],
        expect: Expect::Rows(BY_COUNTRY_OVER_100),
    },
    Traced {
        tool: "metabase",
        sql: "SELECT c.oid, a.attnum, a.attname, c.relname, n.nspname, a.attnotnull OR (t.typtype = 'd' AND t.typnotnull), a.attidentity != '' OR pg_catalog.pg_get_expr(d.adbin, d.adrelid) LIKE '%nextval(%' FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON (c.relnamespace = n.oid) JOIN pg_catalog.pg_attribute a ON (c.oid = a.attrelid) JOIN pg_catalog.pg_type t ON (a.atttypid = t.oid) LEFT JOIN pg_catalog.pg_attrdef d ON (d.adrelid = a.attrelid AND d.adnum = a.attnum) JOIN (SELECT 100004 AS oid , 3 AS attnum) vals ON (c.oid = vals.oid AND a.attnum = vals.attnum) where c.oid in (100004)",
        params: &[],
        columns: METABASE_NOT_NULL_NAMES,
        expect: Expect::Rows(&[&[
            Some(ORDERS_OID),
            Some("3"),
            Some("country"),
            Some("orders"),
            Some("shop"),
            F,
            N,
        ]]),
    },
];

/// The type-loading query of the .NET driver of the protocol, versions 4 (the one of the BI suite's connector of the
/// protocol): every type with its receive function joined, arrays told by `array_recv`.
const NET_DRIVER_4_TYPES: &str = r#"SELECT ns.nspname, a.typname, a.oid, a.typrelid, a.typbasetype,
CASE WHEN pg_proc.proname='array_recv' THEN 'a' ELSE a.typtype END AS type,
CASE
  WHEN pg_proc.proname='array_recv' THEN a.typelem
  WHEN a.typtype='r' THEN rngsubtype
  ELSE 0
END AS elemoid,
CASE
  WHEN pg_proc.proname IN ('array_recv','oidvectorrecv') THEN 3    /* Arrays last */
  WHEN a.typtype='r' THEN 2                                        /* Ranges before */
  WHEN a.typtype='d' THEN 1                                        /* Domains before */
  ELSE 0                                                           /* Base types first */
END AS ord
FROM pg_type AS a
JOIN pg_namespace AS ns ON (ns.oid = a.typnamespace)
JOIN pg_proc ON pg_proc.oid = a.typreceive
LEFT OUTER JOIN pg_class AS cls ON (cls.oid = a.typrelid)
LEFT OUTER JOIN pg_type AS b ON (b.oid = a.typelem)
LEFT OUTER JOIN pg_class AS elemcls ON (elemcls.oid = b.typrelid)
LEFT OUTER JOIN pg_range ON (pg_range.rngtypid = a.oid)
WHERE
  a.typtype IN ('b', 'r', 'e', 'd') OR
  (a.typtype = 'c' AND cls.relkind='c') OR
  (pg_proc.proname='array_recv' AND (
    b.typtype IN ('b', 'r', 'e', 'd') OR
    (b.typtype = 'p' AND b.typname IN ('record', 'void')) OR
    (b.typtype = 'c' AND elemcls.relkind='c')
  )) OR
  (a.typtype = 'p' AND a.typname IN ('record', 'void'))
ORDER BY ord"#;

/// The same driver's type-loading query from version 6 on, with multiranges.
const NET_DRIVER_6_TYPES: &str = r#"SELECT ns.nspname, t.oid, t.typname, t.typtype, t.typnotnull, t.elemtypoid
FROM (
    SELECT
        typ.oid, typ.typnamespace, typ.typname, typ.typtype, typ.typrelid, typ.typnotnull, typ.relkind,
        elemtyp.oid AS elemtypoid, elemtyp.typname AS elemtypname, elemcls.relkind AS elemrelkind,
        CASE WHEN elemproc.proname='array_recv' THEN 'a' ELSE elemtyp.typtype END AS elemtyptype
    FROM (
        SELECT typ.oid, typnamespace, typname, typrelid, typnotnull, relkind, typelem AS elemoid,
            CASE WHEN proc.proname='array_recv' THEN 'a' ELSE typ.typtype END AS typtype,
            CASE
                WHEN proc.proname='array_recv' THEN typ.typelem
                WHEN typ.typtype='r' THEN rngsubtype
                WHEN typ.typtype='m' THEN (SELECT rngtypid FROM pg_range WHERE rngmultitypid = typ.oid)
                WHEN typ.typtype='d' THEN typ.typbasetype
            END AS elemtypoid
        FROM pg_type AS typ
        LEFT JOIN pg_class AS cls ON (cls.oid = typ.typrelid)
        LEFT JOIN pg_proc AS proc ON proc.oid = typ.typreceive
        LEFT JOIN pg_range ON (pg_range.rngtypid = typ.oid)
    ) AS typ
    LEFT JOIN pg_type AS elemtyp ON elemtyp.oid = elemtypoid
    LEFT JOIN pg_class AS elemcls ON (elemcls.oid = elemtyp.typrelid)
    LEFT JOIN pg_proc AS elemproc ON elemproc.oid = elemtyp.typreceive
) AS t
JOIN pg_namespace AS ns ON (ns.oid = typnamespace)
WHERE
    typtype IN ('b', 'r', 'm', 'e', 'd') OR
    (typtype = 'c' AND relkind='c') OR
    (typtype = 'p' AND typname IN ('record', 'void', 'unknown')) OR
    (typtype = 'a' AND (
        elemtyptype IN ('b', 'r', 'm', 'e', 'd') OR
        (elemtyptype = 'p' AND elemtypname IN ('record', 'void')) OR
        (elemtyptype = 'c' AND elemrelkind='c')
    ))
ORDER BY CASE
       WHEN typtype IN ('b', 'e', 'p') THEN 0
       WHEN typtype = 'c' THEN 1
       WHEN typtype = 'r' THEN 2
       WHEN typtype = 'm' THEN 3
       WHEN typtype = 'd' AND elemtyptype <> 'a' THEN 4
       WHEN typtype = 'a' THEN 5
       WHEN typtype = 'd' AND elemtyptype = 'a' THEN 6
END"#;

/// The statements the drivers that the BI tools connect with send at connect, written from their public sources (no
/// trace: the .NET driver of the BI suite's connector and the ODBC driver of the protocol), with what each needs.
const DRIVERS: &[Traced] = &[
    Traced {
        tool: ".NET driver 4",
        sql: NET_DRIVER_4_TYPES,
        params: &[],
        columns: &[
            Some("nspname"),
            Some("typname"),
            Some("oid"),
            Some("typrelid"),
            Some("typbasetype"),
            Some("type"),
            Some("elemoid"),
            Some("ord"),
        ],
        // Without a row per type, joined to its receive function, the driver knows no type and reads no column; an
        // array must come as `a` with its element.
        expect: Expect::Includes(&[
            &[
                Some("pg_catalog"),
                Some("int8"),
                Some("20"),
                Some("0"),
                Some("0"),
                Some("b"),
                Some("0"),
                Some("0"),
            ],
            &[
                Some("pg_catalog"),
                Some("_int8"),
                Some("1016"),
                Some("0"),
                Some("0"),
                Some("a"),
                Some("20"),
                Some("3"),
            ],
            &[
                Some("pg_catalog"),
                Some("jsonb"),
                Some("3802"),
                Some("0"),
                Some("0"),
                Some("b"),
                Some("0"),
                Some("0"),
            ],
        ]),
    },
    Traced {
        tool: ".NET driver 6",
        sql: NET_DRIVER_6_TYPES,
        params: &[],
        columns: &[
            Some("nspname"),
            Some("oid"),
            Some("typname"),
            Some("typtype"),
            Some("typnotnull"),
            Some("elemtypoid"),
        ],
        expect: Expect::Includes(&[
            &[Some("pg_catalog"), Some("20"), Some("int8"), Some("b"), F, N],
            &[Some("pg_catalog"), Some("1016"), Some("_int8"), Some("a"), F, Some("20")],
            &[Some("pg_catalog"), Some("1186"), Some("interval"), Some("b"), F, N],
        ]),
    },
    // The fields of the free-standing composite types: none.
    Traced {
        tool: ".NET driver 6",
        sql: "SELECT typ.oid, att.attname, att.atttypid FROM pg_type AS typ \
              JOIN pg_namespace AS ns ON (ns.oid = typ.typnamespace) \
              JOIN pg_class AS cls ON (cls.oid = typ.typrelid) \
              JOIN pg_attribute AS att ON (att.attrelid = typ.typrelid) \
              WHERE (typ.typtype = 'c' AND cls.relkind='c') AND attnum > 0 AND NOT attisdropped \
              ORDER BY typ.oid, att.attnum",
        params: &[],
        columns: &[Some("oid"), Some("attname"), Some("atttypid")],
        expect: Expect::Count(0),
    },
    // The labels of the enumerations: none.
    Traced {
        tool: ".NET driver 6",
        sql: "SELECT pg_type.oid, enumlabel FROM pg_enum JOIN pg_type ON pg_type.oid=enumtypid \
              ORDER BY oid, enumsortorder",
        params: &[],
        columns: &[Some("oid"), Some("enumlabel")],
        expect: Expect::Count(0),
    },
    // The ODBC driver: the large-object type it maps, then its settings, then its encoding.
    Traced {
        tool: "ODBC driver",
        sql: "select oid, typbasetype from pg_type where typname = 'lo'",
        params: &[],
        columns: &[Some("oid"), Some("typbasetype")],
        expect: Expect::Count(0),
    },
    Traced {
        tool: "ODBC driver",
        sql: "set DateStyle to 'ISO'",
        params: &[],
        columns: &[],
        expect: Expect::Set,
    },
    Traced {
        tool: "ODBC driver",
        sql: "SET extra_float_digits = 2",
        params: &[],
        columns: &[],
        expect: Expect::Set,
    },
    Traced {
        tool: "ODBC driver",
        sql: "select pg_client_encoding()",
        params: &[],
        columns: &[None],
        expect: Expect::Rows(&[&[Some("UTF8")]]),
    },
    // `SQLTables`, which the BI suite's ODBC connections list tables with.
    Traced {
        tool: "ODBC driver",
        sql: "select relname, nspname, relkind from pg_catalog.pg_class c, pg_catalog.pg_namespace n \
              where relkind in ('r', 'v', 'm', 'f', 'p') and nspname not in \
              ('pg_catalog', 'information_schema', 'pg_toast', 'pg_temp_1') and n.oid = relnamespace \
              order by nspname, relname",
        params: &[],
        columns: &[Some("relname"), Some("nspname"), Some("relkind")],
        expect: Expect::Includes(&[&[Some("orders"), Some("shop"), Some("r")]]),
    },
    // `SQLColumns` of the ODBC driver (servers from version 12: no `relhasoids`).
    Traced {
        tool: "ODBC driver",
        sql: "select n.nspname, c.relname, a.attname, a.atttypid, t.typname, a.attnum, a.attlen, \
              a.atttypmod, a.attnotnull, c.relhasrules, c.relkind, c.oid, pg_get_expr(d.adbin, d.adrelid), \
              case t.typtype when 'd' then t.typbasetype else 0 end, t.typtypmod, 0, a.attidentity, \
              c.relhassubclass from (((pg_catalog.pg_class c inner join pg_catalog.pg_namespace n on \
              n.oid = c.relnamespace and c.relname like 'orders' and n.nspname like 'shop') inner join \
              pg_catalog.pg_attribute a on (not a.attisdropped) and a.attnum > 0 and a.attrelid = c.oid) \
              inner join pg_catalog.pg_type t on t.oid = a.atttypid) left outer join pg_catalog.pg_attrdef d \
              on a.atthasdef and d.adrelid = a.attrelid and d.adnum = a.attnum \
              order by n.nspname, c.relname, attnum",
        params: &[],
        columns: &[
            Some("nspname"),
            Some("relname"),
            Some("attname"),
            Some("atttypid"),
            Some("typname"),
            Some("attnum"),
            Some("attlen"),
            Some("atttypmod"),
            Some("attnotnull"),
            Some("relhasrules"),
            Some("relkind"),
            Some("oid"),
            None,
            None,
            Some("typtypmod"),
            None,
            Some("attidentity"),
            Some("relhassubclass"),
        ],
        expect: Expect::Includes(&[&[
            Some("shop"),
            Some("orders"),
            Some("_id"),
            Some("25"),
            Some("text"),
            Some("1"),
            Some("-1"),
            Some("-1"),
            T,
            F,
            Some("r"),
            Some("100004"),
            N,
            Some("0"),
            Some("-1"),
            Some("0"),
            E,
            F,
        ]]),
    },
    // `SQLPrimaryKeys` of the ODBC driver: the table's columns joined to its primary key's index by
    // `indkey[n - 1]`, whose subscripts count from 0 in the protocol.
    Traced {
        tool: "ODBC driver",
        sql: "select ta.attname, ia.attnum, ic.relname, n.nspname, tc.relname from \
              pg_catalog.pg_attribute ta, pg_catalog.pg_attribute ia, pg_catalog.pg_class tc, \
              pg_catalog.pg_index i, pg_catalog.pg_namespace n, pg_catalog.pg_class ic where \
              tc.relname = 'orders' AND n.nspname = 'shop' AND tc.oid = i.indrelid AND \
              n.oid = tc.relnamespace AND i.indisprimary = 't' AND ia.attrelid = i.indexrelid AND \
              ta.attrelid = i.indrelid AND ta.attnum = i.indkey[ia.attnum-1] AND (NOT ta.attisdropped) \
              AND (NOT ia.attisdropped) AND ic.oid = i.indexrelid order by ia.attnum",
        params: &[],
        columns: &[Some("attname"), Some("attnum"), Some("relname"), Some("nspname"), None],
        expect: Expect::Rows(&[&[
            Some("_id"),
            Some("1"),
            Some("orders_pkey"),
            Some("shop"),
            Some("orders"),
        ]]),
    },
    // `GetSchema("Columns")` of the .NET driver, with its schema and table restrictions.
    Traced {
        tool: ".NET driver 6",
        sql: "SELECT table_catalog, table_schema, table_name, column_name, ordinal_position, column_default, \
              is_nullable, udt_name AS data_type, character_maximum_length, character_octet_length, \
              numeric_precision, numeric_precision_radix, numeric_scale, datetime_precision, \
              character_set_catalog, character_set_schema, character_set_name, collation_catalog \
              FROM information_schema.columns WHERE table_schema = $1 AND table_name = $2 \
              ORDER BY table_catalog, table_schema, table_name, ordinal_position",
        params: &[Param::Text("shop"), Param::Text("orders")],
        columns: &[
            Some("table_catalog"),
            Some("table_schema"),
            Some("table_name"),
            Some("column_name"),
            Some("ordinal_position"),
            Some("column_default"),
            Some("is_nullable"),
            Some("data_type"),
            Some("character_maximum_length"),
            Some("character_octet_length"),
            Some("numeric_precision"),
            Some("numeric_precision_radix"),
            Some("numeric_scale"),
            Some("datetime_precision"),
            Some("character_set_catalog"),
            Some("character_set_schema"),
            Some("character_set_name"),
            Some("collation_catalog"),
        ],
        expect: Expect::Count(10),
    },
];

fn owned(rows: &[&[Option<&str>]]) -> Vec<Vec<Option<String>>> {
    rows.iter().map(|row| row.iter().map(|v| v.map(str::to_owned)).collect()).collect()
}

/// Why `got` is not what `traced` expects, if it is not.
fn mismatch(traced: &Traced, got: Outcome) -> Option<String> {
    let rows_of_answer = |got: Outcome| match got {
        Outcome::Rows(names, rows) => Ok((names, rows)),
        other => Err(format!("rows expected, got {other:?}")),
    };
    let (names, rows) = match traced.expect {
        Expect::Set => return (got != Outcome::Set).then(|| format!("SET expected, got {got:?}")),
        Expect::Accepted => {
            return (got != Outcome::Accepted).then(|| format!("accepted expected, got {got:?}"));
        }
        Expect::Empty => {
            return (got != Outcome::Empty).then(|| format!("nothing expected, got {got:?}"));
        }
        Expect::Rows(_) | Expect::AnyOrder(_) | Expect::Count(_) | Expect::Includes(_) => {
            match rows_of_answer(got) {
                Ok(answer) => answer,
                Err(why) => return Some(why),
            }
        }
    };
    if names.len() != traced.columns.len() {
        return Some(format!("{} columns expected, got {names:?}", traced.columns.len()));
    }
    for (name, expected) in names.iter().zip(traced.columns) {
        if let Some(expected) = expected
            && name != *expected
        {
            return Some(format!("column {expected} expected, got {name}"));
        }
    }
    match traced.expect {
        Expect::Rows(expected) => {
            (rows != owned(expected)).then(|| format!("rows {expected:?} expected, got {rows:?}"))
        }
        Expect::AnyOrder(expected) => {
            let (mut rows, mut expected) = (rows, owned(expected));
            rows.sort();
            expected.sort();
            (rows != expected).then(|| format!("rows {expected:?} expected, got {rows:?}"))
        }
        Expect::Count(count) => {
            (rows.len() != count).then(|| format!("{count} rows expected, got {}", rows.len()))
        }
        Expect::Includes(expected) => {
            let missing: Vec<_> =
                owned(expected).into_iter().filter(|row| !rows.contains(row)).collect();
            (!missing.is_empty()).then(|| format!("rows {missing:?} missing from {rows:?}"))
        }
        Expect::Set | Expect::Accepted | Expect::Empty => None,
    }
}

fn param_value(param: &Param) -> Value {
    match param {
        Param::Int(v) => Value::Int64(*v),
        Param::Text(v) => Value::String((*v).to_owned()),
    }
}

#[test]
fn the_statements_of_the_traces_give_what_the_tools_expect() {
    check_statements(TRACED);
}

#[test]
fn the_statements_the_drivers_send_at_connect_give_what_they_expect() {
    check_statements(DRIVERS);
}

/// Runs each statement of `list` in a fresh session and reports every one that does not give what its tool expects.
fn check_statements(list: &[Traced]) {
    let mut failures = Vec::new();
    for traced in list {
        let mut session = Session::new(Vars::default());
        let params: Vec<Value> = traced.params.iter().map(param_value).collect();
        let why = match run_traced(&mut session, traced.sql, &params) {
            Ok(got) => mismatch(traced, got),
            Err(error) => Some(format!("failed: {error}")),
        };
        if let Some(why) = why {
            let head: String = traced.sql.chars().take(90).collect();
            failures.push(format!("[{}] {head}…\n    {why}", traced.tool));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} statements:\n{}",
        failures.len(),
        list.len(),
        failures.join("\n")
    );
}

#[test]
fn the_isolation_level_of_the_session_is_what_the_tool_set() {
    let mut session = Session::new(Vars::default());
    let set = "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL READ UNCOMMITTED";
    assert_eq!(run_traced(&mut session, set, &[]), Ok(Outcome::Set));
    let shown = run_traced(&mut session, "SHOW TRANSACTION ISOLATION LEVEL", &[]).unwrap();
    let Outcome::Rows(_, rows) = shown else { panic!("rows") };
    assert_eq!(rows, owned(&[&[Some("transaction_isolation"), Some("read uncommitted")]]));
}

#[test]
fn the_catalogue_of_the_traces_hides_the_other_tenants_database() {
    let mut session = Session::new(Vars::default());
    let sql =
        "SELECT datname FROM pg_catalog.pg_database UNION ALL SELECT nspname FROM pg_namespace";
    let Ok(Outcome::Rows(_, rows)) = run_traced(&mut session, sql, &[]) else { panic!("rows") };
    assert!(!rows.iter().flatten().any(|v| v.as_deref() == Some("rivals")), "{rows:?}");
}

/// The plan of `sql` over the traced cluster, as the session gives it to the node.
fn traced_plan(sql: &str) -> LogicalPlan {
    let mut session = Session::new(Vars::default());
    let statement = session.analyse(sql).unwrap().remove(0);
    let cluster = traced_cluster();
    let listed = visible(&cluster, "tdb", "shop", |db, _| db == "shop").unwrap();
    let rows = traced_rows(&catalog_tables(&listed, &Vars::default()));
    let mut catalog = StatementCatalog::new("shop");
    for collection in ["orders", "big_orders", "customers"] {
        let name = TableName::new("shop", collection);
        catalog = catalog.with_table(name.clone(), &rows[&name].schema());
    }
    match session.run(&statement, &catalog, &[]).unwrap() {
        Answer::Plan(plan) => plan,
        other => panic!("a plan expected, got {other:?}"),
    }
}

fn rows_of_statement(sql: &str) -> Vec<Vec<Option<String>>> {
    let mut session = Session::new(Vars::default());
    match run_traced(&mut session, sql, &[]) {
        Ok(Outcome::Rows(_, rows)) => rows,
        other => panic!("{sql}: rows expected, got {other:?}"),
    }
}

#[test]
fn a_cast_to_text_of_a_number_or_a_date_stays_a_cast() {
    let plan = traced_plan("SELECT CAST(items AS TEXT), created::text FROM orders");
    let shown = plan.display_indent().to_string();
    assert!(shown.contains("CAST(") && !shown.contains("pg_text"), "{shown}");
    let rows = rows_of_statement("SELECT CAST(items AS TEXT) FROM orders WHERE _id = 'o1'");
    assert_eq!(rows, owned(&[&[Some("2")]]));
}

#[test]
fn a_cast_to_text_of_a_document_gives_its_json_text() {
    let plan = traced_plan("SELECT CAST(address AS TEXT) FROM orders");
    let shown = plan.display_indent().to_string();
    assert!(shown.contains("pg_text("), "{shown}");
    let rows = rows_of_statement("SELECT address::text FROM orders WHERE _id = 'o1'");
    assert_eq!(rows, owned(&[&[Some(r#"{"city": "city 1", "zip": "00013"}"#)]]));
}

#[test]
fn a_set_returning_function_in_from_gives_a_row_per_element_or_is_refused_by_name() {
    let rows = rows_of_statement("SELECT s FROM string_to_table('a,b', ',') AS s ORDER BY s");
    assert_eq!(rows, owned(&[&[Some("a")], &[Some("b")]]));
    let mut session = Session::new(Vars::default());
    match run_traced(&mut session, "SELECT * FROM regexp_split_to_table('a b', ' ') AS w", &[]) {
        Err(message) => assert!(message.contains("regexp_split_to_table"), "{message}"),
        Ok(other) => panic!("a refusal expected, got {other:?}"),
    }
}

/// The plan of `sql` over `catalog`, as text.
fn plan_text(sql: &str, catalog: &StatementCatalog) -> String {
    let mut session = Session::new(Vars::default());
    let statement = session.analyse(sql).unwrap().remove(0);
    match session.run(&statement, catalog, &[]) {
        Ok(Answer::Plan(plan)) => plan.display_indent().to_string(),
        other => panic!("{sql}: a plan expected, got {other:?}"),
    }
}

#[test]
fn a_collection_named_pg_index_keeps_its_own_columns_unrewritten() {
    // The session's database has a collection `pg_index`: written without schema, the name is that collection,
    // whose `indkey` counts from 1 like any list and whose `conkey`-like texts stay texts.
    let item = Rc::new(Field::new("item", DataType::Int64, true));
    let collection = Schema::new(vec![
        Field::new("indkey", DataType::List(item), true),
        Field::new("indexrelid", DataType::Int64, true),
    ]);
    let own =
        StatementCatalog::new("shop").with_table(TableName::new("shop", "pg_index"), &collection);
    // Each subscript has its alias: unqualified and qualified they are the same expression, and a projection
    // takes each name once, as the original's planner asks.
    let sql =
        "SELECT indkey[indexrelid] AS bare, i.indkey[indexrelid] AS qualified FROM pg_index i";
    let plan = plan_text(sql, &own);
    assert!(!plan.contains("+ Int64(1)"), "{plan}");
    // Without the collection, the name is the catalogue's, whose int2vector counts from 0.
    let catalogue = register(StatementCatalog::new("shop"), &tables(), session_functions());
    let plan = plan_text(sql, &catalogue);
    assert!(plan.contains("+ Int64(1)"), "{plan}");
    // Under `pg_catalog`, the name is the catalogue's even beside the collection.
    let both = register(
        StatementCatalog::new("shop").with_table(TableName::new("shop", "pg_index"), &collection),
        &tables(),
        session_functions(),
    );
    let plan = plan_text("SELECT i.indkey[indexrelid] FROM pg_catalog.pg_index i", &both);
    assert!(plan.contains("+ Int64(1)"), "{plan}");
}

#[test]
fn an_array_of_a_subquery_without_rows_is_the_empty_list() {
    // The node's array_length is the original's: 0 for the empty list in its first dimension (a NULL list would
    // give NULL), which psql's `\l` compares with `= 0`.
    let rows = rows_of_statement(
        "SELECT array_length(array(SELECT _id FROM orders WHERE _id = 'none'), 1) = 0, \
         array_to_string(array(SELECT _id FROM orders WHERE _id = 'none'), ',') = '', \
         array(SELECT _id FROM orders WHERE _id = 'none') IS NULL",
    );
    assert_eq!(rows, owned(&[&[Some("t"), Some("t"), Some("f")]]));
}
