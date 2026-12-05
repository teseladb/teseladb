//! Vectors through the protocols (026 FR-050, FR-059, T160): a vector enters a statement as a parameter in the form of
//! each protocol (a BSON vector or an array of numbers through the `sql` command and `POST /v1/sql`, an array of
//! numbers from Flight SQL, the text `[v1,v2,…]` from the BI protocol) and the order by its distance still searches
//! the index; the introspection shows a field whose dimensions come only from its vector index as `VECTOR(n)`.

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::array::{Array, AsArray, Int64Array, RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Float32Type, Schema};
use teseladb_meta::catalog::{Catalog, CatalogCommand, Namespace};
use teseladb_sql::catalog::{StatementCatalog, TableName, record_of};
use teseladb_sql::explain::explain_text;
use teseladb_sql::introspection::{CatalogTable, catalog_tables, visible_with};
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::source::{CollectionSource, TableKind};
use teseladb_sql::statement::scalar_of;
use teseladb_sql::types::{VECTOR_FLOAT32, VECTOR_INT8, VECTOR_SUBTYPE, vector_type};
use teseladb_sql::vars::Vars;
use teseladb_sqlexec::physical_planner::create_physical_plan;
use teseladb_sqlexec::stage::{Cluster, RangeInfo, cut};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{ScalarValue, TableReference};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::expr::logical_plan::vector_search::{VectorIndex, VectorSimilarity};
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerContext};

const NEAREST: &str = "SELECT _id FROM docs ORDER BY vec_l2_distance(emb, $1) LIMIT 4";
const SEARCHED: &str = "vector search: index by_emb on emb (euclidean)";

fn float32_vector(values: &[f32]) -> Value {
    let mut bytes = vec![VECTOR_FLOAT32, 0];
    for v in values {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    Value::Binary { subtype: VECTOR_SUBTYPE, bytes }
}

/// The plan of `sql` over a collection whose `emb` is `VECTOR(2)` with a vector index, `params` bound, analysed and
/// optimized as the node does.
fn optimized(sql: &str, params: &[Value]) -> LogicalPlan {
    teseladb_sql::planning::prepare_thread();
    let schema = Rc::new(Schema::new(vec![
        Field::new("_id", DataType::Int64, true),
        Field::new("emb", vector_type(2), true),
        Field::new("_doc", DataType::Binary, false),
    ]));
    let name = TableName::new("shop", "docs");
    let source = CollectionSource::new(name.clone(), schema, TableKind::Collection);
    let index = VectorIndex {
        name: "by_emb".into(),
        path: "emb".into(),
        similarity: VectorSimilarity::Euclidean,
        filters: Vec::new(),
        exact: false,
    };
    let catalog = StatementCatalog::new("shop")
        .with_source(name, Rc::new(source.with_vector_indexes(vec![index])));
    let mut session = Session::new(Vars::default());
    let statement = session.analyse(sql).expect("analysed").remove(0);
    let Answer::Plan(plan) = session.run(&statement, &catalog, params).expect("planned") else {
        panic!("a plan")
    };
    let plan = Analyzer::new()
        .execute_and_check(plan, &ConfigOptions::default(), |_, _| {})
        .expect("analysed");
    Optimizer::new().optimize(plan, &OptimizerContext::new(), |_, _| {}).expect("optimized")
}

fn explained(params: &[Value]) -> String {
    let logical = optimized(NEAREST, params);
    let ranges = |_: &TableReference| vec![RangeInfo { id: 1, node: 0, rows: 600 }];
    let physical = create_physical_plan(&logical, &ranges).expect("a physical plan");
    let staged = cut(&physical, &Cluster::new(vec![2])).expect("a staged plan");
    explain_text(&logical, &staged, None)
}

#[test]
fn a_bson_vector_parameter_is_a_vector_of_float32() {
    let components = |value: &Value| -> (DataType, Vec<f32>) {
        let ScalarValue::FixedSizeList(list) = scalar_of(value).expect("a scalar") else {
            panic!("a vector from {value:?}")
        };
        let values = list.value(0);
        let values = values.as_primitive::<Float32Type>();
        (list.data_type().clone(), values.values().to_vec())
    };
    assert_eq!(components(&float32_vector(&[1.5, -2.0])), (vector_type(2), vec![1.5, -2.0]));
    // An int8 vector is converted to Float32, as a column of them is.
    let int8 = Value::Binary { subtype: VECTOR_SUBTYPE, bytes: vec![VECTOR_INT8, 0, 3, 0xFF] };
    assert_eq!(components(&int8), (vector_type(2), vec![3.0, -1.0]));
    // An array of numbers is a vector too.
    let array = Value::Array(vec![Value::Int32(1), Value::Double(0.5), Value::Int64(-2)]);
    assert_eq!(components(&array), (vector_type(3), vec![1.0, 0.5, -2.0]));
}

#[test]
fn a_parameter_that_is_no_vector_keeps_its_type_or_is_refused() {
    // Other binary data stays bytes.
    let bytes = Value::Binary { subtype: 0, bytes: vec![VECTOR_FLOAT32, 0] };
    assert_eq!(scalar_of(&bytes).unwrap(), ScalarValue::Binary(Some(vec![VECTOR_FLOAT32, 0])));
    // Bytes of subtype 9 that are no vector stay bytes.
    let broken = Value::Binary { subtype: VECTOR_SUBTYPE, bytes: vec![VECTOR_FLOAT32, 0, 1] };
    assert!(matches!(scalar_of(&broken).unwrap(), ScalarValue::Binary(_)));
    // An array of something else, or an empty one, is refused as before.
    for refused in [Value::Array(vec![Value::from("a")]), Value::Array(Vec::new())] {
        let error = scalar_of(&refused).unwrap_err().to_string();
        assert!(error.contains("a parameter cannot be a array"), "{error}");
    }
}

#[test]
fn a_vector_parameter_in_the_form_of_each_protocol_searches_the_index() {
    let forms = [
        // The `sql` command and `POST /v1/sql`: a BSON vector.
        float32_vector(&[1.0, 2.0]),
        // `POST /v1/sql` and Flight SQL, whose lists come as arrays of numbers.
        Value::Array(vec![Value::Double(1.0), Value::Double(2.0)]),
        // The BI protocol: the text `[v1,v2,…]`.
        Value::from("[1,2]"),
    ];
    for form in forms {
        let text = explained(std::slice::from_ref(&form));
        assert!(text.contains(SEARCHED), "{form:?}: {text}");
    }
}

#[test]
fn an_order_by_the_euclidean_operator_searches_the_index() {
    let sql = "SELECT _id FROM docs ORDER BY emb <-> CAST('[0.1, 0.2]' AS VECTOR(2)) LIMIT 2";
    let logical = optimized(sql, &[]);
    let ranges = |_: &TableReference| vec![RangeInfo { id: 1, node: 0, rows: 600 }];
    let physical = create_physical_plan(&logical, &ranges).expect("a physical plan");
    let staged = cut(&physical, &Cluster::new(vec![2])).expect("a staged plan");
    let text = explain_text(&logical, &staged, None);
    assert!(text.contains(SEARCHED), "{text}");
}

#[test]
fn a_text_that_is_no_vector_fails_as_its_cast_does() {
    teseladb_sql::planning::prepare_thread();
    let mut session = Session::new(Vars::default());
    let catalog = StatementCatalog::new("shop");
    let statement = session.analyse("SELECT vec_dims($1)").expect("analysed").remove(0);
    let Answer::Plan(plan) =
        session.run(&statement, &catalog, &[Value::from("[1,2,3]")]).expect("planned")
    else {
        panic!("a plan")
    };
    let analysed = Analyzer::new().execute_and_check(plan, &ConfigOptions::default(), |_, _| {});
    assert!(analysed.is_ok(), "{analysed:?}");
    let statement = session.analyse("SELECT vec_dims($1)").expect("analysed").remove(0);
    let Answer::Plan(plan) =
        session.run(&statement, &catalog, &[Value::from("1,2")]).expect("planned")
    else {
        panic!("a plan")
    };
    let analysed = Analyzer::new()
        .execute_and_check(plan, &ConfigOptions::default(), |_, _| {})
        .and_then(|plan| Optimizer::new().optimize(plan, &OptimizerContext::new(), |_, _| {}));
    assert!(analysed.is_err(), "a text without brackets is no vector: {analysed:?}");
}

fn create(catalog: &mut Catalog, index: u64, coll: &str) -> u32 {
    let create = CatalogCommand::Create {
        ns: Namespace { db: "shop".into(), coll: coll.into() },
        uuid: [index as u8; 16],
        options: Document::new().to_bytes().unwrap(),
        if_absent: false,
    };
    catalog.apply(index, &create).expect("create").expect("an entry").id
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

#[test]
fn the_introspection_shows_a_field_dimensioned_by_its_index_as_a_vector() {
    let mut catalog = Catalog::default();
    // `docs` has a sampled schema where `emb`, a BSON vector, is bytes; `bare` has no schema at all.
    let docs = create(&mut catalog, 1, "docs");
    let sampled = SqlSchema::new(
        vec![Field::new("emb", DataType::Binary, true), Field::new("n", DataType::Int64, true)],
        Source::Sampled,
    );
    let set = CatalogCommand::SetSqlSchema {
        collection: docs,
        expected_version: 0,
        schema: Some(record_of(&sampled).unwrap()),
    };
    catalog.apply(2, &set).unwrap();
    let bare = create(&mut catalog, 3, "bare");
    let dimensions = |collection: u32| match collection {
        c if c == docs => vec![("emb".to_owned(), 3)],
        c if c == bare => vec![("v".to_owned(), 8)],
        _ => Vec::new(),
    };
    let listed = visible_with(&catalog, "ana", "shop", |_, _| true, dimensions).expect("visible");
    let tables = catalog_tables(&listed, &Vars::default());
    let columns = table(&tables, "information_schema", "columns");
    let rows: Vec<(String, String, String, String)> = texts(&columns, "table_name")
        .into_iter()
        .zip(texts(&columns, "column_name"))
        .zip(texts(&columns, "data_type"))
        .zip(texts(&columns, "udt_name"))
        .map(|(((t, c), d), u)| (t, c, d, u))
        .filter(|(_, c, _, _)| c == "emb" || c == "v")
        .collect();
    let row = |t: &str, c: &str, d: &str| (t.to_owned(), c.to_owned(), d.to_owned(), "text".into());
    assert_eq!(rows, vec![row("bare", "v", "VECTOR(8)"), row("docs", "emb", "VECTOR(3)")]);
    // The protocol's catalogue gives the type the column is announced as: text, whose value is `[v1,v2,…]`.
    let attributes = table(&tables, "pg_catalog", "pg_attribute");
    let names = texts(&attributes, "attname");
    let at = attributes.schema().index_of("atttypid").expect("atttypid");
    let types = attributes.column(at).as_any().downcast_ref::<Int64Array>().expect("int");
    let emb = names.iter().position(|n| n == "emb").expect("emb");
    assert_eq!(types.value(emb), 25, "text");
}
