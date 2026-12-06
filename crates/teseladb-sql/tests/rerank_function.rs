//! `rerank(model, query, text)` in a statement (026 FR-087, FR-088, `contracts/rerank.md`), run as the node runs it:
//! analysed, optimized, made physical and driven, over a rerank model made here. `teseladb-sqltest/slt/rerank.slt`
//! runs here. Over a column a statement scores at most 1,000 rows: the operator holds them until it has them all, and a
//! statement over more fails before any text goes to the model. The node's errors for the model (its privilege, its
//! time and its tokens) reach the statement as they are, before any text is scored when the node gives them while the
//! statement is planned. `embed()` and `rerank()` of one statement share the node's embedder.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{Array, RecordBatch};
use teseladb_sql::catalog::StatementCatalog;
use teseladb_sql::embed::{EmbedMode, SqlEmbedder, SqlModel};
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::vars::Vars;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::Driver;
use teseladb_sqlexec::operator::{Operator, StatementEnv};
use teseladb_sqlexec::physical_expr::create_physical_expr;
use teseladb_sqlexec::physical_planner::{
    ScanFactory, ScanSpec, create_physical_plan_without_ranges,
};
use teseladb_sqlplan::common::{Result as PlanResult, ScalarValue, SqlError};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::optimizer::evaluator::set_physical_expr_creator;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerConfig, OptimizerContext};
use teseladb_sqltest::slt::{double, run_file};

/// The rerank model of the tests: the score of a text is the number of its words in the query.
const WORDS: &str = "acme/words";
/// A rerank model of a provider the user may not send texts to.
const DENIED: &str = "acme/denied";
/// A rerank model whose scoring the node stops, as past `maxTimeMS`.
const SLOW: &str = "acme/slow";
/// An embedding model of one dimension: the words of the text.
const NEAR: &str = "acme/near";

/// The texts each call of the rerank model got.
type Calls = Rc<RefCell<Vec<Vec<String>>>>;

struct Models(Calls);

impl SqlEmbedder for Models {
    fn model(&mut self, name: &str) -> PlanResult<SqlModel> {
        match name {
            NEAR => Ok(SqlModel { dimensions: 1, at_planning: false, rows_per_statement: None }),
            other => Err(SqlError::Plan(format!("embedding model not found: {other}"))),
        }
    }

    fn embed(
        &mut self,
        _: &str,
        _: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> PlanResult<()> {
        out.extend(texts.iter().map(|t| t.split_whitespace().count() as f32));
        Ok(())
    }

    fn rerank_model(&mut self, name: &str) -> PlanResult<()> {
        match name {
            WORDS | SLOW => Ok(()),
            DENIED => Err(SqlError::Plan(format!("not authorized to rerank with {name}"))),
            other => Err(SqlError::Plan(format!("rerank model not found: {other}"))),
        }
    }

    fn rerank(
        &mut self,
        name: &str,
        query: &str,
        texts: &[&str],
        out: &mut Vec<f64>,
    ) -> PlanResult<()> {
        self.rerank_model(name)?;
        if name == SLOW {
            return Err(SqlError::Plan("operation exceeded time limit".to_owned()));
        }
        self.0.borrow_mut().push(texts.iter().map(|t| (*t).to_owned()).collect());
        let asked: Vec<&str> = query.split_whitespace().collect();
        out.extend(
            texts.iter().map(|t| t.split_whitespace().filter(|w| asked.contains(w)).count() as f64),
        );
        Ok(())
    }
}

fn catalog() -> (StatementCatalog, Calls) {
    let calls = Calls::default();
    let catalog = StatementCatalog::new("shop").with_embedder(Box::new(Models(Rc::clone(&calls))));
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

/// A plan reads no table here.
struct NoScans;

impl ScanFactory for NoScans {
    fn scan(&mut self, spec: &ScanSpec) -> PlanResult<Box<dyn Operator>> {
        Err(SqlError::Plan(format!("no table {:?} here", spec.table)))
    }
}

fn values(batches: &[RecordBatch]) -> PlanResult<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let values = batch.columns().iter().map(|column| {
                Ok(match ScalarValue::try_from_array(column.as_ref(), row)? {
                    _ if column.is_null(row) => "NULL".to_owned(),
                    ScalarValue::Float64(Some(v)) => double(v),
                    other => other.to_string(),
                })
            });
            rows.push(values.collect::<PlanResult<Vec<String>>>()?);
        }
    }
    Ok(rows)
}

/// The rows of `sql`, run as the node runs a statement: analysed, optimized, made physical and driven.
fn rows(catalog: &StatementCatalog, sql: &str) -> Result<Vec<Vec<String>>, String> {
    let plan = plan(catalog, sql)?;
    let run = || -> PlanResult<Vec<Vec<String>>> {
        set_physical_expr_creator(Some(create_physical_expr));
        let config = OptimizerContext::new().with_skip_failing_rules(false);
        let plan = Analyzer::new().execute_and_check(plan, &config.options(), |_, _| {})?;
        let plan = Optimizer::new().optimize(plan, &config, |_, _| {})?;
        let physical = create_physical_plan_without_ranges(&plan)?;
        let mut root = physical.instantiate(&mut NoScans)?;
        let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX));
        values(&Driver::new(&env, Budget::unlimited).run(&mut root)?)
    };
    run().map_err(|e| e.to_string())
}

/// A statement over `n` rows, each text `gato` and the number of its row.
fn over(n: usize, model: &str) -> String {
    format!(
        "SELECT rerank('{model}', 'gato', concat('gato ', CAST(g.n AS VARCHAR))) FROM generate_series(1, {n}) AS g(n)"
    )
}

#[test]
fn the_rerank_file_passes() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../teseladb-sqltest/slt/rerank.slt");
    let text = std::fs::read_to_string(path).expect("the file");
    let (catalog, _) = catalog();
    let failures = run_file(&text, |sql| rows(&catalog, sql));
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_statement_scores_at_most_a_thousand_rows_and_refuses_more_before_any_text_leaves() {
    let (catalog, calls) = catalog();
    let got = rows(&catalog, &over(1000, WORDS)).unwrap();
    assert_eq!(got.len(), 1000);
    assert!(got.iter().all(|r| r == &["1"]), "{:?}", &got[..3]);
    assert_eq!(calls.borrow().iter().map(Vec::len).sum::<usize>(), 1000);
    calls.borrow_mut().clear();
    let (catalog, calls) = self::catalog();
    let e = rows(&catalog, &over(1001, WORDS)).unwrap_err();
    assert!(e.contains("at most 1000 rows"), "{e}");
    assert!(calls.borrow().is_empty(), "no text went to the model: {:?}", calls.borrow().len());
}

#[test]
fn the_nodes_errors_for_the_model_reach_the_statement() {
    let (catalog, calls) = catalog();
    let e = rows(&catalog, &format!("SELECT rerank('{DENIED}', 'a', 'b')")).unwrap_err();
    assert!(e.contains("not authorized"), "{e}");
    let e = rows(&catalog, &over(3, DENIED)).unwrap_err();
    assert!(e.contains("not authorized"), "{e}");
    let e = rows(&catalog, &over(3, SLOW)).unwrap_err();
    assert!(e.contains("exceeded time limit"), "{e}");
    assert!(calls.borrow().is_empty());
}

#[test]
fn embed_and_rerank_share_the_statements_embedder() {
    let (catalog, calls) = catalog();
    let sql = format!(
        "SELECT rerank('{WORDS}', 'uno dos', t), embed('{NEAR}', t) FROM (VALUES ('uno dos tres')) AS w(t)"
    );
    assert_eq!(rows(&catalog, &sql).unwrap(), [["2", "[3.0]"]]);
    assert_eq!(*calls.borrow(), [["uno dos tres"]]);
}

#[test]
fn without_a_node_the_function_says_it_runs_on_one() {
    let error =
        plan(&StatementCatalog::new("shop"), "SELECT rerank('m', 'q', 'x')").expect_err("no node");
    assert!(error.contains("runs the models of a node"), "{error}");
}
