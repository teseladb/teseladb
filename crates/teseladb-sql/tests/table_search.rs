//! The search functions in `FROM` (026 FR-054, FR-055, contracts/sql-vector.md): `vector_search()`, `text_search()`
//! and `hybrid_search()` read their arguments as constants, hand the search to the node's searcher once per call, and
//! give its rows as a table with `_id`, `score` and, for `vector_search()`, the columns of the passage; a call with
//! arguments the function does not take fails before anything is searched.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_bson::Document;
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sql::catalog::{StatementCatalog, TableName};
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::table_search::{Fusion, SearchCall, SearchFunction, SearchQuery, TableSearcher};
use teseladb_sql::vars::Vars;
use teseladb_sqlplan::common::Result as PlanResult;
use teseladb_sqlplan::expr::LogicalPlan;

/// A searcher that keeps the calls it got and answers each with `rows`.
struct Recorded {
    calls: Rc<RefCell<Vec<(String, SearchCall)>>>,
    rows: Vec<Document>,
}

impl TableSearcher for Recorded {
    fn search(&mut self, database: &str, call: &SearchCall) -> PlanResult<Vec<Document>> {
        self.calls.borrow_mut().push((database.to_owned(), call.clone()));
        Ok(self.rows.clone())
    }
}

fn found(id: i64, score: f64) -> Document {
    Document::new().with("_id", id).with("score", score)
}

/// A catalogue of the database `shop` with the table `v` (`_id` Int64 and `cat` Int64) and a searcher that answers
/// with `rows`, and the calls it gets.
fn catalog(rows: Vec<Document>) -> (StatementCatalog, Rc<RefCell<Vec<(String, SearchCall)>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let schema = Schema::new(vec![
        Field::new("_id", DataType::Int64, true),
        Field::new("cat", DataType::Int64, true),
    ]);
    let catalog = StatementCatalog::new("shop")
        .with_table(TableName::new("shop", "v"), &schema)
        .with_searcher(Box::new(Recorded { calls: Rc::clone(&calls), rows }));
    (catalog, calls)
}

fn plan(catalog: &StatementCatalog, sql: &str) -> Result<LogicalPlan, String> {
    teseladb_sql::planning::prepare_thread();
    let mut session = Session::new(Vars::default());
    let statement = session.analyse(sql).map_err(|e| e.to_string())?.remove(0);
    match session.run(&statement, catalog, &[]).map_err(|e| e.to_string())? {
        Answer::Plan(plan) => Ok(plan),
        other => Err(format!("not a plan: {other:?}")),
    }
}

fn names(plan: &LogicalPlan) -> Vec<String> {
    plan.schema().fields().iter().map(|f| f.name().clone()).collect()
}

#[test]
fn vector_search_hands_its_arguments_to_the_searcher_and_gives_its_rows() {
    let (catalog, calls) = catalog(vec![found(7, 0.9), found(3, 0.5)]);
    let sql = "SELECT * FROM vector_search('v', 'vi', CAST('[1, 0.5]' AS VECTOR(2)), 2, \
               '{\"cat\": {\"$gt\": 1}}', 40, false)";
    let plan = plan(&catalog, sql).expect("a plan");
    assert_eq!(
        names(&plan),
        ["_id", "score", "passage_ordinal", "passage_start", "passage_end", "passage_text"]
    );
    let shown = plan.display_indent().to_string();
    assert!(shown.contains("Int64(7)") && shown.contains("Float64(0.9)"), "{shown}");
    let calls = calls.borrow();
    assert_eq!(calls.len(), 1, "one search per call");
    let (database, call) = &calls[0];
    assert_eq!(database, "shop");
    assert_eq!(call.function, SearchFunction::Vector);
    assert_eq!((call.table.as_str(), call.index.as_str()), ("v", "vi"));
    assert_eq!(call.query, SearchQuery::Vector(vec![1.0, 0.5]));
    assert_eq!(call.k, 2);
    let filter = Document::new().with("cat", Document::new().with("$gt", 1));
    assert_eq!(call.filter, Some(filter));
    assert_eq!((call.num_candidates, call.exact), (Some(40), false));
}

#[test]
fn a_text_query_and_the_defaults_of_the_optional_arguments() {
    let (catalog, calls) = catalog(vec![found(1, 1.0)]);
    plan(&catalog, "SELECT _id FROM vector_search('v', 'vi', 'gatos negros', 5)").expect("a plan");
    plan(&catalog, "SELECT _id FROM vector_search('v', 'vi', 'perros', 5, NULL, NULL, true)")
        .expect("a plan");
    let calls = calls.borrow();
    let call = &calls[0].1;
    assert_eq!(call.query, SearchQuery::Text("gatos negros".into()));
    assert_eq!((call.filter.as_ref(), call.num_candidates, call.exact), (None, None, false));
    assert!(calls[1].1.exact);
}

#[test]
fn a_filter_that_is_no_json_document_fails_before_any_search() {
    let (catalog, calls) = catalog(Vec::new());
    for filter in ["'{cat: '", "'[1, 2]'", "'7'"] {
        let sql = format!("SELECT * FROM vector_search('v', 'vi', 'x', 3, {filter})");
        let error = plan(&catalog, &sql).expect_err("a bad filter");
        assert!(error.contains("filter"), "{filter}: {error}");
    }
    assert!(calls.borrow().is_empty());
}

#[test]
fn arguments_the_functions_do_not_take_fail_before_any_search() {
    let (catalog, calls) = catalog(Vec::new());
    let bad = [
        ("SELECT * FROM vector_search('v', 'vi', 'x')", "vector_search"),
        ("SELECT * FROM vector_search('v', 'vi', 'x', 0)", "k"),
        ("SELECT * FROM vector_search('v', 'vi', 7, 3)", "query"),
        ("SELECT * FROM vector_search(1, 'vi', 'x', 3)", "table"),
        ("SELECT * FROM vector_search('v', 'vi', 'x', 3, NULL, 0)", "num_candidates"),
        ("SELECT * FROM text_search('v', 'ti', CAST('[1, 2]' AS VECTOR(2)), 3)", "text"),
        ("SELECT * FROM text_search('v', 'ti', 'x', 3, 4)", "text_search"),
        ("SELECT * FROM hybrid_search('v', 'vi', 'ti', 'x', 3, 'max')", "rrf"),
        ("SELECT * FROM hybrid_search('v', 'vi', 'ti', CAST('[1]' AS VECTOR(1)), 3)", "text"),
    ];
    for (sql, says) in bad {
        let error = plan(&catalog, sql).expect_err(sql);
        assert!(error.contains(says), "{sql}: {error}");
    }
    assert!(calls.borrow().is_empty());
}

#[test]
fn text_and_hybrid_search_give_the_id_and_the_score() {
    let (catalog, calls) = catalog(vec![found(2, 0.25)]);
    let text = plan(&catalog, "SELECT * FROM text_search('v', 'ti', 'gatos', 4)").expect("text");
    assert_eq!(names(&text), ["_id", "score"]);
    let hybrid =
        plan(&catalog, "SELECT * FROM hybrid_search('v', 'vi', 'ti', 'gatos', 4, 'score')")
            .expect("hybrid");
    assert_eq!(names(&hybrid), ["_id", "score"]);
    plan(&catalog, "SELECT * FROM hybrid_search('v', 'vi', 'ti', 'gatos', 4)").expect("rrf");
    let calls = calls.borrow();
    assert_eq!(calls[0].1.function, SearchFunction::Text);
    assert_eq!(calls[0].1.query, SearchQuery::Text("gatos".into()));
    let hybrid = &calls[1].1;
    assert_eq!(hybrid.function, SearchFunction::Hybrid);
    assert_eq!((hybrid.index.as_str(), hybrid.text_index.as_deref()), ("vi", Some("ti")));
    assert_eq!(hybrid.fusion, Fusion::Score);
    assert_eq!(calls[2].1.fusion, Fusion::Rank);
}

#[test]
fn the_rows_join_their_table_by_id() {
    let (catalog, _) = catalog(vec![found(7, 0.9)]);
    let sql =
        "SELECT v.cat, s.score FROM vector_search('v', 'vi', 'x', 3) AS s JOIN v ON v._id = s._id";
    let plan = plan(&catalog, sql).expect("a join");
    assert_eq!(names(&plan), ["cat", "score"]);
}

#[test]
fn without_a_searcher_the_functions_say_they_run_on_a_node() {
    let catalog = StatementCatalog::new("shop");
    let error =
        plan(&catalog, "SELECT * FROM vector_search('v', 'vi', 'x', 3)").expect_err("no node");
    assert!(error.contains("node"), "{error}");
}

#[test]
fn a_table_function_is_not_a_table_of_the_statement() {
    let mut session = Session::new(Vars::default());
    let statement = session
        .analyse("SELECT * FROM vector_search('v', 'vi', 'x', 3) AS s JOIN v ON v._id = s._id")
        .expect("parsed")
        .remove(0);
    assert_eq!(statement.tables("shop").expect("tables"), [TableName::new("shop", "v")]);
}
