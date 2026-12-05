//! `EXPLAIN` of an order by a vector distance (026 FR-058): the index searched, the candidates of each range and
//! whether the search is exact; without an index, that every row's distance is computed. `EXPLAIN ANALYZE` adds the
//! time the query's embedding took, and says so when the query is a vector.

use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sql::catalog::{StatementCatalog, TableName};
use teseladb_sql::explain::{
    AnalyzeCounters, EXPLAIN_EXACT_VECTOR_LINE, EXPLAIN_QUERY_VECTOR_LINE, explain_document,
    explain_text,
};
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::source::{CollectionSource, TableKind};
use teseladb_sql::vars::Vars;
use teseladb_sqlexec::physical_planner::create_physical_plan;
use teseladb_sqlexec::stage::{Cluster, RangeInfo, StagedPlan, cut};
use teseladb_sqlplan::common::TableReference;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::expr::logical_plan::vector_search::{VectorIndex, VectorSimilarity};
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerContext};

const NEAREST: &str =
    "SELECT _id FROM docs ORDER BY vec_l2_distance(emb, CAST('[1, 2]' AS VECTOR(2))) LIMIT 4";

fn optimized(sql: &str, exact: Option<bool>) -> LogicalPlan {
    // The optimizer folds the cast of the query into a constant vector with the execution's expressions, as the node
    // gives them to the planning of its threads.
    teseladb_sql::planning::prepare_thread();
    let schema = Rc::new(Schema::new(vec![
        Field::new("_id", DataType::Int64, true),
        Field::new(
            "emb",
            DataType::FixedSizeList(Rc::new(Field::new_list_field(DataType::Float32, true)), 2),
            true,
        ),
        Field::new("_doc", DataType::Binary, false),
    ]));
    let name = TableName::new("shop", "docs");
    let source = CollectionSource::new(name.clone(), schema, TableKind::Collection);
    let indexes = exact
        .map(|exact| {
            vec![VectorIndex {
                name: "by_emb".into(),
                path: "emb".into(),
                similarity: VectorSimilarity::Euclidean,
                filters: Vec::new(),
                exact,
            }]
        })
        .unwrap_or_default();
    let catalog = StatementCatalog::new("shop")
        .with_source(name, Rc::new(source.with_vector_indexes(indexes)));
    let mut session = Session::new(Vars::default());
    let statement = session.analyse(sql).expect("analysed").remove(0);
    let Answer::Plan(plan) = session.run(&statement, &catalog, &[]).expect("planned") else {
        panic!("a plan")
    };
    let context = OptimizerContext::new();
    let plan = Analyzer::new()
        .execute_and_check(plan, &ConfigOptions::default(), |_, _| {})
        .expect("analysed");
    Optimizer::new().optimize(plan, &context, |_, _| {}).expect("optimized")
}

fn staged(logical: &LogicalPlan) -> StagedPlan {
    let ranges = |_: &TableReference| {
        vec![RangeInfo { id: 1, node: 0, rows: 600 }, RangeInfo { id: 2, node: 1, rows: 400 }]
    };
    let plan = create_physical_plan(logical, &ranges).expect("a physical plan");
    cut(&plan, &Cluster::new(vec![2, 2])).expect("a staged plan")
}

fn stages(doc: &Document) -> Vec<Document> {
    let Some(Value::Array(stages)) = doc.get("stages") else { panic!("stages in {doc:?}") };
    stages.iter().filter_map(Value::as_document).cloned().collect()
}

#[test]
fn explain_shows_the_index_searched_the_candidates_of_each_range_and_that_it_is_approximate() {
    let logical = optimized(NEAREST, Some(false));
    let physical = staged(&logical);
    let text = explain_text(&logical, &physical, None);
    assert!(
        text.contains(
            "vector search: index by_emb on emb (euclidean), 40 candidates per range, the 4 nearest, approximate"
        ),
        "{text}"
    );
    assert!(!text.contains(EXPLAIN_EXACT_VECTOR_LINE), "{text}");
    let doc = explain_document(&logical, &physical, None);
    let search = stages(&doc)
        .into_iter()
        .find_map(|stage| stage.get("vectorSearch").and_then(Value::as_document).cloned())
        .expect("a stage with its search");
    assert_eq!(search.get("index"), Some(&Value::String("by_emb".into())));
    assert_eq!(search.get("candidatesPerRange"), Some(&Value::Int64(40)));
    assert_eq!(search.get("exact"), Some(&Value::Boolean(false)));
}

#[test]
fn an_index_that_compares_every_vector_is_shown_exact() {
    let logical = optimized(NEAREST, Some(true));
    let text = explain_text(&logical, &staged(&logical), None);
    assert!(text.contains("the 4 nearest, exact"), "{text}");
}

#[test]
fn an_order_without_an_index_is_shown_computed_over_every_row() {
    let logical = optimized(NEAREST, None);
    let physical = staged(&logical);
    let text = explain_text(&logical, &physical, None);
    assert!(text.contains(EXPLAIN_EXACT_VECTOR_LINE), "{text}");
    let doc = explain_document(&logical, &physical, None);
    let search = stages(&doc)
        .into_iter()
        .find_map(|stage| stage.get("vectorSearch").and_then(Value::as_document).cloned())
        .expect("a stage with its search");
    assert_eq!(search.get("exact"), Some(&Value::Boolean(true)));
    assert_eq!(search.get("index"), None);
}

#[test]
fn explain_analyze_shows_the_time_of_the_query_s_embedding_or_that_the_query_is_a_vector() {
    let logical = optimized(NEAREST, Some(false));
    let physical = staged(&logical);
    let counters = AnalyzeCounters::default();
    let text = explain_text(&logical, &physical, Some(&counters));
    assert!(text.contains(EXPLAIN_QUERY_VECTOR_LINE), "{text}");
    let mut embedded = AnalyzeCounters::default();
    embedded.record_query_embedding(1_250);
    let text = explain_text(&logical, &physical, Some(&embedded));
    assert!(text.contains("query embedding: 1250us"), "{text}");
    let doc = explain_document(&logical, &physical, Some(&embedded));
    let search = stages(&doc)
        .into_iter()
        .find_map(|stage| stage.get("vectorSearch").and_then(Value::as_document).cloned())
        .expect("a stage with its search");
    assert_eq!(search.get("queryEmbeddingMicros"), Some(&Value::Int64(1_250)));
    // Without ANALYZE nothing is said of an embedding.
    assert!(!explain_text(&logical, &physical, None).contains("query embedding"));
}
