//! `rerank(model, query, text)` (026 FR-087, FR-088, `contracts/rerank.md`) over a rerank model of the node made here:
//! a score a row, NULL for a NULL query or text, the rows of one query in one call of the model; the model resolved
//! when planned, its errors before any text is scored; and at most 1,000 rows a statement.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_columns::array::{AsArray, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Float64Type};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs};

use super::*;
use crate::scalar::vector::embed::{EmbedMode, SqlEmbedder, SqlModel};

/// The rerank model of the tests: the score of a text is the number of its words in the query.
const WORDS: &str = "words";

/// Each call of the model: its query and its texts.
type Calls = Rc<RefCell<Vec<(String, Vec<String>)>>>;

struct Models(Calls);

impl SqlEmbedder for Models {
    fn model(&mut self, name: &str) -> Result<SqlModel> {
        Err(SqlError::Plan(format!("embedding model not found: {name}")))
    }

    fn embed(&mut self, _: &str, _: EmbedMode, _: &[&str], _: &mut Vec<f32>) -> Result<()> {
        Err(SqlError::Plan("no embedding model here".to_owned()))
    }

    fn rerank_model(&mut self, name: &str) -> Result<()> {
        match name {
            WORDS => Ok(()),
            other => Err(SqlError::Plan(format!("rerank model not found: {other}"))),
        }
    }

    fn rerank(
        &mut self,
        name: &str,
        query: &str,
        texts: &[&str],
        out: &mut Vec<f64>,
    ) -> Result<()> {
        self.rerank_model(name)?;
        self.0
            .borrow_mut()
            .push((query.to_owned(), texts.iter().map(|t| (*t).to_owned()).collect()));
        let asked: Vec<&str> = query.split_whitespace().collect();
        out.extend(
            texts.iter().map(|t| t.split_whitespace().filter(|w| asked.contains(w)).count() as f64),
        );
        Ok(())
    }
}

fn function() -> (ScalarUDF, Calls) {
    let calls = Calls::default();
    let shared: SharedEmbedder = Rc::new(RefCell::new(Box::new(Models(Rc::clone(&calls)))));
    (rerank_function(shared), calls)
}

fn text(s: Option<&str>) -> ScalarValue {
    ScalarValue::Utf8(s.map(str::to_owned))
}

fn column(values: &[Option<&str>]) -> ColumnarValue {
    ColumnarValue::Array(Rc::new(StringArray::from(values.to_vec())))
}

fn invoke(f: &ScalarUDF, args: Vec<ColumnarValue>, rows: usize) -> Result<ColumnarValue> {
    let arg_fields = args.iter().map(|_| Rc::new(Field::new("a", DataType::Utf8, true))).collect();
    f.invoke_with_args(ScalarFunctionArgs {
        args,
        arg_fields,
        number_rows: rows,
        return_field: Rc::new(Field::new(RERANK, DataType::Float64, true)),
        config_options: Rc::new(ConfigOptions::default()),
    })
}

fn scores(v: &ColumnarValue) -> Vec<Option<f64>> {
    match v {
        ColumnarValue::Array(a) => a.as_primitive::<Float64Type>().iter().collect(),
        ColumnarValue::Scalar(ScalarValue::Float64(s)) => vec![*s],
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_column_gives_a_score_a_row_and_null_for_a_null_text() {
    let (f, calls) = function();
    let model = ColumnarValue::Scalar(text(Some(WORDS)));
    let query = ColumnarValue::Scalar(text(Some("gato negro")));
    let texts = column(&[Some("un gato"), None, Some("gato negro"), Some("perro")]);
    let got = invoke(&f, vec![model, query, texts], 4).unwrap();
    assert_eq!(scores(&got), [Some(1.0), None, Some(2.0), Some(0.0)]);
    assert_eq!(
        *calls.borrow(),
        [(
            "gato negro".to_owned(),
            vec!["un gato".to_owned(), "gato negro".into(), "perro".into()]
        )],
        "one call for the rows of the query, in their order, without the NULL"
    );
}

#[test]
fn the_rows_of_each_query_go_to_the_model_together() {
    let (f, calls) = function();
    let model = ColumnarValue::Scalar(text(Some(WORDS)));
    let queries = column(&[Some("a"), Some("b"), Some("a"), None]);
    let texts = column(&[Some("a a"), Some("a"), Some("b a"), Some("a")]);
    let got = invoke(&f, vec![model, queries, texts], 4).unwrap();
    assert_eq!(scores(&got), [Some(2.0), Some(0.0), Some(1.0), None]);
    let calls = calls.borrow();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls.contains(&("a".to_owned(), vec!["a a".to_owned(), "b a".into()])));
    assert!(calls.contains(&("b".to_owned(), vec!["a".to_owned()])));
}

#[test]
fn constants_give_a_constant_score() {
    let (f, _) = function();
    let args = |t| {
        vec![
            ColumnarValue::Scalar(text(Some(WORDS))),
            ColumnarValue::Scalar(text(Some("hola mundo"))),
            ColumnarValue::Scalar(text(t)),
        ]
    };
    assert_eq!(scores(&invoke(&f, args(Some("mundo")), 1).unwrap()), [Some(1.0)]);
    assert_eq!(scores(&invoke(&f, args(None), 1).unwrap()), [None]);
}

#[test]
fn a_statement_scores_at_most_a_thousand_rows() {
    let (f, calls) = function();
    let model = || ColumnarValue::Scalar(text(Some(WORDS)));
    let query = || ColumnarValue::Scalar(text(Some("x")));
    let many: Vec<Option<&str>> = vec![Some("x"); 600];
    assert!(invoke(&f, vec![model(), query(), column(&many)], 600).is_ok());
    let sent = calls.borrow().len();
    let more: Vec<Option<&str>> = vec![Some("x"); 401];
    let e = invoke(&f, vec![model(), query(), column(&more)], 401).unwrap_err().to_string();
    assert!(e.contains("at most 1000 rows"), "{e}");
    assert_eq!(calls.borrow().len(), sent, "refused before any text goes to the model");
    // The NULL rows do not count.
    let nulls: Vec<Option<&str>> = vec![None; 500];
    assert!(invoke(&f, vec![model(), query(), column(&nulls)], 500).is_ok());
    let rest: Vec<Option<&str>> = vec![Some("x"); 400];
    assert!(invoke(&f, vec![model(), query(), column(&rest)], 400).is_ok());
    // Over a column the operator holds the rows up to the limit.
    let held = f.inner().rows_per_statement(&[Some(&text(Some(WORDS))), None, None]).unwrap();
    assert_eq!(held.map(|h| h.rows), Some(ROWS_PER_STATEMENT));
    let constant = text(Some("t"));
    let none = f.inner().rows_per_statement(&[Some(&constant), Some(&constant), Some(&constant)]);
    assert!(none.unwrap().is_none(), "constants are one row");
}

#[test]
fn the_model_is_resolved_when_planned() {
    let (f, calls) = function();
    let field = |name: &str| {
        let model = text(Some(name));
        let utf8 = Rc::new(Field::new("a", DataType::Utf8, true));
        f.return_field_from_args(ReturnFieldArgs {
            arg_fields: &[Rc::clone(&utf8), Rc::clone(&utf8), utf8],
            scalar_arguments: &[Some(&model), None, None],
        })
    };
    assert_eq!(field(WORDS).unwrap().data_type(), &DataType::Float64);
    let e = field("gone").unwrap_err().to_string();
    assert!(e.contains("rerank model not found: gone"), "{e}");
    assert!(calls.borrow().is_empty());
}

#[test]
fn arguments_the_function_does_not_take() {
    let (f, _) = function();
    let e = f.coerce_types(&[DataType::Utf8, DataType::Utf8]).unwrap_err().to_string();
    assert!(e.contains("2 arguments"), "{e}");
    let e = f.coerce_types(&[DataType::Utf8, DataType::Int64, DataType::Utf8]).unwrap_err();
    assert!(e.to_string().contains("takes texts"), "{e}");
    let column_model = vec![
        column(&[Some(WORDS)]),
        ColumnarValue::Scalar(text(Some("q"))),
        ColumnarValue::Scalar(text(Some("t"))),
    ];
    let e = invoke(&f, column_model, 1).unwrap_err().to_string();
    assert!(e.contains("the model is a constant text"), "{e}");
}

#[test]
fn without_a_node_the_function_says_it_runs_on_one() {
    let f = ScalarUDF::new_from_impl(Rerank::default());
    let args = vec![
        ColumnarValue::Scalar(text(Some(WORDS))),
        ColumnarValue::Scalar(text(Some("q"))),
        ColumnarValue::Scalar(text(Some("t"))),
    ];
    let e = invoke(&f, args, 1).unwrap_err().to_string();
    assert!(e.contains("runs the models of a node"), "{e}");
}
