//! The introspection of the BI tools (025 FR-024, FR-072, FR-079, T177): the tables of `information_schema` and of
//! the protocol's catalogue hold what the user can list, only the databases of the user's tenant, only the user in
//! the list of roles and only the session's variables; the statements the tools send to connect, list and describe
//! plan over them.
//!
//! The captured traces of the tools (T176) are not in the repository yet: the statements below are written after
//! the queries those tools send, and the traces will replace them when captured.

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, BooleanArray, Int64Array, RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_meta::catalog::{Catalog, CatalogCommand, Namespace};
use teseladb_sql::catalog::{StatementCatalog, TableName, record_of};
use teseladb_sql::introspection::{CatalogTable, Visible, catalog_tables, register, visible};
use teseladb_sql::introspection::{SessionFacts, functions};
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::vars::Vars;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDF};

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
    // The view first (only `_id` and `_doc` without a schema), then the collection.
    assert_eq!(
        ints(&attributes, "atttypid"),
        [Some(25), Some(17), Some(25), Some(20), Some(1700), Some(25), Some(17)]
    );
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
    assert_eq!(texts(&table(&tables, "pg_catalog", "pg_constraint"), "conkey"), vec!["{1}"]);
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
    assert_eq!(texts(&settings, "name"), vec!["application_name", "statement_timeout", "timezone"]);
    assert_eq!(texts(&settings, "setting")[0], "a BI tool");
    let tables_of_everyone = visible(&cluster(), "root", "shop", |_, _| true).unwrap();
    assert_eq!(tables_of_everyone.databases.len(), 3, "the filter is the only thing that hides");
}

fn session_functions() -> Vec<Rc<ScalarUDF>> {
    let facts = SessionFacts { version: "16.0 (TeselaDB 0.3.0)".into(), backend_pid: 4242 };
    functions(&listed(&cluster()), &Vars::default(), &facts)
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
fn the_functions_of_the_catalogue_give_the_sessions_values() {
    let text = |v: &str| ScalarValue::Utf8(Some(v.to_owned()));
    assert_eq!(scalar(call("version", vec![], 1)), text("16.0 (TeselaDB 0.3.0)"));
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
