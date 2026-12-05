//! `embed(model, text [, mode])` in a statement (026 FR-056, FR-071, contracts/sql-vector.md), run as the node runs it:
//! analysed, optimized, made physical and driven. With constant arguments and a model of level 1 the vector is
//! computed once, when the statement is planned, and the plan holds it as a constant; over a column the projection
//! embeds the rows its step budget pays for, so a small budget sends the texts to the model in several batches; the
//! result is a `VECTOR(n)` the vector functions take. A statement planned without a node refuses the function.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::RecordBatch;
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

/// A model of level 1 of three dimensions: the characters of the text, its words and 1, with 100 more on the first in
/// `document` mode.
const NEAR: &str = "acme/near";

/// The texts of each call of the model.
type Calls = Rc<RefCell<Vec<Vec<String>>>>;

struct Models(Calls);

impl SqlEmbedder for Models {
    fn model(&mut self, name: &str) -> PlanResult<SqlModel> {
        match name {
            NEAR => Ok(SqlModel { dimensions: 3, at_planning: true, rows_per_statement: None }),
            other => Err(SqlError::Plan(format!("embedding model not found: {other}"))),
        }
    }

    fn embed(
        &mut self,
        _name: &str,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> PlanResult<()> {
        self.0.borrow_mut().push(texts.iter().map(|t| (*t).to_owned()).collect());
        for text in texts {
            let extra = if mode == EmbedMode::Document { 100.0 } else { 0.0 };
            out.extend([
                text.chars().count() as f32 + extra,
                text.split_whitespace().count() as f32,
                1.0,
            ]);
        }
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
                    other if other.is_null() => "NULL".to_owned(),
                    other => other.to_string(),
                })
            });
            rows.push(values.collect::<PlanResult<Vec<String>>>()?);
        }
    }
    Ok(rows)
}

/// The optimized plan of `sql`.
fn optimized(catalog: &StatementCatalog, sql: &str) -> Result<LogicalPlan, String> {
    let plan = plan(catalog, sql)?;
    let run = || -> PlanResult<LogicalPlan> {
        set_physical_expr_creator(Some(create_physical_expr));
        let config = OptimizerContext::new().with_skip_failing_rules(false);
        let plan = Analyzer::new().execute_and_check(plan, &config.options(), |_, _| {})?;
        Optimizer::new().optimize(plan, &config, |_, _| {})
    };
    run().map_err(|e| e.to_string())
}

/// The rows of `sql`, each step of the driver with `units` of budget.
fn rows(
    catalog: &StatementCatalog,
    sql: &str,
    units: Option<u64>,
) -> Result<Vec<Vec<String>>, String> {
    let plan = optimized(catalog, sql)?;
    let run = || -> PlanResult<Vec<Vec<String>>> {
        let physical = create_physical_plan_without_ranges(&plan)?;
        let mut root = physical.instantiate(&mut NoScans)?;
        let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX));
        let batches = match units {
            Some(units) => Driver::with_units(&env, units).run(&mut root)?,
            None => Driver::new(&env, Budget::unlimited).run(&mut root)?,
        };
        values(&batches)
    };
    run().map_err(|e| e.to_string())
}

#[test]
fn constant_arguments_are_embedded_once_when_the_statement_is_planned() {
    let (catalog, calls) = catalog();
    let sql = format!("SELECT embed('{NEAR}', 'gato negro') AS v");
    let plan = optimized(&catalog, &sql).unwrap();
    assert_eq!(calls.borrow().len(), 1, "embedded when planned");
    let shown = format!("{}", plan.display_indent());
    assert!(!shown.contains("embed("), "the plan holds the vector, not the call: {shown}");
    assert_eq!(rows(&catalog, &sql, None).unwrap(), [["[10.0, 2.0, 1.0]"]]);
    // Planned again with the same models, as a statement planned for its parameters and then for its rows: the text
    // is not embedded again.
    assert_eq!(calls.borrow().len(), 1);
    let document = format!("SELECT embed('{NEAR}', 'gato', 'document')");
    assert_eq!(rows(&catalog, &document, None).unwrap(), [["[104.0, 1.0, 1.0]"]]);
}

#[test]
fn the_vector_is_a_vector_of_the_model_the_vector_functions_take() {
    let (catalog, _) = catalog();
    let plan = plan(&catalog, &format!("SELECT embed('{NEAR}', 'x') AS v")).unwrap();
    let field = plan.schema().field(0);
    assert_eq!(field.data_type(), &teseladb_sqlfn_vector_type(3));
    let sql =
        format!("SELECT vec_dims(embed('{NEAR}', 'uno dos')), vec_norm(embed('{NEAR}', 'abc'))");
    let got = rows(&catalog, &sql, None).unwrap();
    assert_eq!(got[0][0], "3");
    assert!(got[0][1].starts_with("3.31"), "{got:?}");
}

/// `VECTOR(n)` as the planner names it.
fn teseladb_sqlfn_vector_type(n: i32) -> teseladb_columns::datatypes::DataType {
    use teseladb_columns::datatypes::{DataType, Field};
    DataType::FixedSizeList(Rc::new(Field::new_list_field(DataType::Float32, true)), n)
}

#[test]
fn over_a_column_the_texts_go_to_the_model_in_the_batches_the_step_budget_pays_for() {
    let (catalog, calls) = catalog();
    let words = ["uno", "dos", "tres", "cuatro", "cinco", "seis", "siete", "ocho"];
    let values: Vec<String> = words.iter().map(|w| format!("('{w}')")).collect();
    let sql = format!(
        "SELECT embed('{NEAR}', t, 'query') AS v FROM (VALUES {}) AS w(t)",
        values.join(", ")
    );
    let whole = rows(&catalog, &sql, None).unwrap();
    assert_eq!(whole.len(), words.len());
    assert_eq!(whole[3], ["[6.0, 1.0, 1.0]"]);
    assert_eq!(calls.borrow().len(), 1, "an unlimited step embeds the batch at once");
    calls.borrow_mut().clear();
    // A budget that pays for about two rows a step.
    let stepped = rows(&catalog, &sql, Some(2 * Budget::cost(1, 8))).unwrap();
    assert_eq!(stepped, whole);
    let calls = calls.borrow();
    assert!(calls.len() >= words.len() / 2, "{calls:?}");
    assert!(calls.iter().all(|c| c.len() <= 2), "{calls:?}");
    let sent: Vec<String> = calls.iter().flatten().cloned().collect();
    assert_eq!(sent, words);
}

#[test]
fn a_null_text_gives_a_null_vector() {
    let (catalog, calls) = catalog();
    let sql = format!("SELECT embed('{NEAR}', t) FROM (VALUES ('a'), (NULL)) AS w(t)");
    assert_eq!(rows(&catalog, &sql, None).unwrap(), [["[1.0, 1.0, 1.0]"], ["NULL"]]);
    assert_eq!(*calls.borrow(), [["a"]]);
}

#[test]
fn the_errors_of_the_function_come_before_any_text_is_embedded() {
    let (catalog, calls) = catalog();
    for (sql, error) in [
        (format!("SELECT embed('{NEAR}')"), "1 arguments"),
        ("SELECT embed('acme/gone', 'x')".to_owned(), "embedding model not found: acme/gone"),
        (format!("SELECT embed('{NEAR}', 'x', 'passage')"), "the mode is 'query' or 'document'"),
        (format!("SELECT embed('{NEAR}', 1)"), "embed takes texts"),
        (
            format!("SELECT embed(t, 'x') FROM (VALUES ('{NEAR}')) AS w(t)"),
            "the model is a constant text",
        ),
    ] {
        let got = plan(&catalog, &sql).expect_err(&sql);
        assert!(got.contains(error), "{sql}: {got}");
    }
    assert!(calls.borrow().is_empty());
}

#[test]
fn without_a_node_the_function_says_it_runs_on_one() {
    let error =
        plan(&StatementCatalog::new("shop"), "SELECT embed('m', 'x')").expect_err("no node");
    assert!(error.contains("runs the models of a node"), "{error}");
}
