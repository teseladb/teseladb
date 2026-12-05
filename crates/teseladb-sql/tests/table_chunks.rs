//! `chunks(text, strategy [, max_tokens, overlap_tokens [, model]])` in `FROM` (026 FR-057, contracts/sql-vector.md): the
//! passages of a text with the chunkers of 026, counted with the tokens of the node's model, as a table of `ordinal`,
//! `start`, `end` and `text`. The arguments are constants and are checked before any token is counted; a statement
//! planned without a node has no model and refuses the function. `teseladb-sqltest/slt/chunks.slt` runs here, over a
//! model of one token per four characters of a word.

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::RecordBatch;
use teseladb_sql::catalog::{StatementCatalog, TableName};
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::table_chunks::{CHUNK_COLUMNS, PassageModel, PassageModels};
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
use teseladb_sqltest::slt::run_file;

/// One token per four characters of each word, in a model of 64 tokens.
struct Words;

impl PassageModel for Words {
    fn count(&mut self, text: &str) -> usize {
        text.split_whitespace().map(|w| w.chars().count().div_ceil(4)).sum()
    }

    fn max_tokens(&self) -> Option<usize> {
        Some(64)
    }
}

fn catalog() -> StatementCatalog {
    StatementCatalog::new("shop").with_passage_model(Box::new(Words))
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
                    ScalarValue::Utf8(Some(s)) | ScalarValue::Utf8View(Some(s)) => s,
                    other if other.is_null() => "NULL".to_owned(),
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

#[test]
fn the_columns_are_the_contracts() {
    let plan = plan(&catalog(), "SELECT * FROM chunks('Una frase. Otra.', 'sentence')").unwrap();
    let names: Vec<String> = plan.schema().fields().iter().map(|f| f.name().clone()).collect();
    assert_eq!(names, CHUNK_COLUMNS);
    assert_eq!(CHUNK_COLUMNS, ["ordinal", "start", "end", "text"]);
}

#[test]
fn the_passages_of_a_text_with_their_offsets() {
    let got = rows(&catalog(), "SELECT * FROM chunks(repeat('ab ', 20), 'fixed', 16, 0)").unwrap();
    assert_eq!(
        got,
        vec![
            vec!["0".to_owned(), "0".into(), "48".into(), "ab ".repeat(16)],
            vec!["1".to_owned(), "48".into(), "60".into(), "ab ".repeat(4)],
        ]
    );
}

#[test]
fn the_defaults_are_those_of_the_model() {
    // maxTokens is the model's 64 (under 256) and overlapTokens 32: windows start every 32 tokens.
    let got = rows(&catalog(), "SELECT start FROM chunks(repeat('ab ', 100), 'fixed')").unwrap();
    assert_eq!(got, [["0"], ["96"], ["192"]]);
    let got = rows(&catalog(), "SELECT ordinal FROM chunks('uno dos', 'array')").unwrap();
    assert_eq!(got, [["0"]]);
}

#[test]
fn a_null_text_has_no_passage() {
    let got = rows(&catalog(), "SELECT count(*) FROM chunks(NULL, 'fixed')").unwrap();
    assert_eq!(got, [["0"]]);
    let got = rows(&catalog(), "SELECT count(*) FROM chunks('', 'fixed')").unwrap();
    assert_eq!(got, [["0"]]);
}

#[test]
fn arguments_the_function_does_not_take_fail_before_any_token_is_counted() {
    let catalog = catalog();
    for (sql, error) in [
        ("SELECT * FROM chunks('x')", "1 arguments"),
        ("SELECT * FROM chunks('x', 'fixed', 16, 0, 'm', 1)", "6 arguments"),
        ("SELECT * FROM chunks('x', 'fixed', 16, 0, 1)", "the model is a text"),
        ("SELECT * FROM chunks(1, 'fixed')", "the text is a text"),
        (
            "SELECT * FROM chunks('x', 'paragraph')",
            "the strategy is fixed, sentence, structure or array",
        ),
        ("SELECT * FROM chunks('x', 'fixed', 'a')", "max_tokens is a whole number"),
        ("SELECT * FROM chunks('x', 'fixed', 16, 1.5)", "overlap_tokens is a whole number"),
        ("SELECT * FROM chunks('x', 'fixed', 65)", "maxTokens must be between 16 and 64, not 65"),
        (
            "SELECT * FROM chunks('x', 'array', 16, 2)",
            "overlapTokens must be 0 with the array strategy",
        ),
    ] {
        let got = plan(&catalog, sql).expect_err(sql);
        assert!(got.contains(error), "{sql}: {got}");
    }
}

/// A model of one token per `per` characters of each word, with a maximum length of `max` tokens.
struct Chars {
    per: usize,
    max: usize,
}

impl PassageModel for Chars {
    fn count(&mut self, text: &str) -> usize {
        text.split_whitespace().map(|w| w.chars().count().div_ceil(self.per)).sum()
    }

    fn max_tokens(&self) -> Option<usize> {
        Some(self.max)
    }
}

/// The node's models: `wide` counts one token per eight characters, the default one per two; another name is not in
/// the catalog. The names asked for are kept in `asked`.
struct Models {
    wide: Chars,
    default: Chars,
    asked: std::rc::Rc<std::cell::RefCell<Vec<Option<String>>>>,
}

impl PassageModels for Models {
    fn model(&mut self, name: Option<&str>) -> PlanResult<&mut dyn PassageModel> {
        self.asked.borrow_mut().push(name.map(str::to_owned));
        match name {
            None => Ok(&mut self.default),
            Some("wide") => Ok(&mut self.wide),
            Some(other) => Err(SqlError::Plan(format!("embedding model {other} not found"))),
        }
    }
}

/// 026 FR-057: with a fifth argument the tokens are those of the model it names, so the passages are those an index
/// of that model makes; without it, or with `NULL`, those of the default model; a model the node refuses fails the
/// statement with the node's error.
#[test]
fn the_named_model_counts_the_tokens() {
    let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let models = Models {
        wide: Chars { per: 8, max: 64 },
        default: Chars { per: 2, max: 64 },
        asked: std::rc::Rc::clone(&asked),
    };
    let named = StatementCatalog::new("shop").with_passage_models(Box::new(models));
    // 40 words of four characters: 40 tokens with the wide model, 80 with the default one, windows of 16 tokens.
    let text = "repeat('abcd ', 40)";
    let count = |sql: String| rows(&named, &sql).map(|r| r[0][0].clone());
    let wide = count(format!("SELECT count(*) FROM chunks({text}, 'fixed', 16, 0, 'wide')"));
    assert_eq!(wide.as_deref(), Ok("3"));
    let default = count(format!("SELECT count(*) FROM chunks({text}, 'fixed', 16, 0)"));
    assert_eq!(default.as_deref(), Ok("5"));
    let null = count(format!("SELECT count(*) FROM chunks({text}, 'fixed', 16, 0, NULL)"));
    assert_eq!(null.as_deref(), Ok("5"));
    let error = plan(&named, "SELECT * FROM chunks('x', 'fixed', 16, 0, 'gone')").unwrap_err();
    assert!(error.contains("embedding model gone not found"), "{error}");
    assert!(asked.borrow().contains(&Some("wide".to_owned())));
    assert!(asked.borrow().contains(&None));
    // A statement with one model only refuses a call that names one.
    let error = plan(&catalog(), "SELECT * FROM chunks('x', 'fixed', 16, 0, 'wide')").unwrap_err();
    assert!(error.contains("without a catalog of models"), "{error}");
}

#[test]
fn without_a_model_the_function_says_it_runs_on_a_node() {
    let error = plan(&StatementCatalog::new("shop"), "SELECT * FROM chunks('x', 'fixed')")
        .expect_err("no node");
    assert!(error.contains("node"), "{error}");
}

#[test]
fn a_table_function_is_not_a_table_of_the_statement() {
    let mut session = Session::new(Vars::default());
    let statement = session
        .analyse("SELECT * FROM chunks('x', 'fixed') AS c JOIN v ON v.n = c.ordinal")
        .expect("parsed")
        .remove(0);
    assert_eq!(statement.tables("shop").expect("tables"), [TableName::new("shop", "v")]);
}

#[test]
fn the_chunks_file_passes() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../teseladb-sqltest/slt/chunks.slt");
    let text = std::fs::read_to_string(path).expect("the file");
    let catalog = catalog();
    let failures = run_file(&text, |sql| rows(&catalog, sql));
    assert!(failures.is_empty(), "{failures:#?}");
}
