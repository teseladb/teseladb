//! `embed(model, text [, mode])` (026 FR-056, FR-071, contracts/sql-vector.md) over a model of the node made here: a
//! column of texts gives a vector a row and NULL for a NULL text, in one call of the model a batch; the mode is
//! `'query'` by default; the type is the model's `VECTOR(n)`; constant arguments with a model of level 1 are computed
//! once when planned; a model of level 2 or 3 embeds at most its rows a statement.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Float32Type};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::{
    ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, col, lit,
};

use super::*;

/// A model of level 1, two dimensions: the characters and the words of the text, plus 100 on the first component in
/// `document` mode.
const NEAR: &str = "near";
/// A model whose texts go out of the process (level 2 or 3), of one dimension and [`CAP`] rows a statement.
const FAR: &str = "far";
const CAP: u64 = 3;

/// Each call of the model: its name, its mode and its texts.
type Calls = Rc<RefCell<Vec<(String, EmbedMode, Vec<String>)>>>;

/// The node's models of the tests, with the texts of each call of the model.
#[derive(Default)]
struct Models {
    calls: Calls,
    /// Gives one component less than the model's dimensions.
    short: bool,
}

impl SqlEmbedder for Models {
    fn model(&mut self, name: &str) -> Result<SqlModel> {
        match name {
            NEAR => Ok(SqlModel { dimensions: 2, at_planning: true, rows_per_statement: None }),
            FAR => {
                Ok(SqlModel { dimensions: 1, at_planning: false, rows_per_statement: Some(CAP) })
            }
            other => Err(SqlError::Plan(format!("embedding model not found: {other}"))),
        }
    }

    fn embed(
        &mut self,
        name: &str,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> Result<()> {
        self.calls.borrow_mut().push((
            name.to_owned(),
            mode,
            texts.iter().map(|t| (*t).to_owned()).collect(),
        ));
        for text in texts {
            let chars = text.chars().count() as f32;
            let first = match mode {
                EmbedMode::Query => chars,
                EmbedMode::Document => chars + 100.0,
            };
            match name {
                NEAR if self.short => out.push(first),
                NEAR => out.extend([first, text.split_whitespace().count() as f32]),
                _ => out.push(first),
            }
        }
        Ok(())
    }
}

fn node() -> (ScalarUDF, Calls) {
    let models = Models::default();
    let calls = Rc::clone(&models.calls);
    (embed_function(Box::new(models)), calls)
}

fn text(value: Option<&str>) -> ColumnarValue {
    ColumnarValue::Scalar(ScalarValue::Utf8(value.map(str::to_owned)))
}

fn texts(values: &[Option<&str>]) -> ColumnarValue {
    let array: ArrayRef = Rc::new(StringArray::from(values.to_vec()));
    ColumnarValue::Array(array)
}

/// The field `function` gives for `args`, whose constants it sees as the planner shows them.
fn field_of(function: &ScalarUDF, args: &[ColumnarValue]) -> Result<Rc<Field>> {
    let fields: Vec<_> =
        args.iter().map(|a| Rc::new(Field::new("a", a.data_type(), true))).collect();
    let scalars: Vec<Option<&ScalarValue>> = args
        .iter()
        .map(|a| match a {
            ColumnarValue::Scalar(s) => Some(s),
            ColumnarValue::Array(_) => None,
        })
        .collect();
    function
        .return_field_from_args(ReturnFieldArgs { arg_fields: &fields, scalar_arguments: &scalars })
}

fn call(function: &ScalarUDF, args: Vec<ColumnarValue>, rows: usize) -> Result<ColumnarValue> {
    let return_field = field_of(function, &args)?;
    let arg_fields = args.iter().map(|a| Rc::new(Field::new("a", a.data_type(), true))).collect();
    function.invoke_with_args(ScalarFunctionArgs {
        args,
        arg_fields,
        number_rows: rows,
        return_field,
        config_options: Rc::new(ConfigOptions::default()),
    })
}

/// The rows of a result: each vector, or `None` for NULL.
fn vectors(value: ColumnarValue, rows: usize) -> Vec<Option<Vec<f32>>> {
    let array = value.into_array(rows).expect("an array");
    let list = array.as_fixed_size_list();
    (0..list.len())
        .map(|row| {
            list.is_valid(row)
                .then(|| list.value(row).as_primitive::<Float32Type>().values().to_vec())
        })
        .collect()
}

#[test]
fn a_column_of_texts_gives_a_vector_a_row_in_one_call_of_the_model() {
    let (embed, calls) = node();
    let rows = [Some("gato"), None, Some("gato negro")];
    let got = call(&embed, vec![text(Some(NEAR)), texts(&rows)], 3).expect("embedded");
    assert!(matches!(got, ColumnarValue::Array(_)));
    assert_eq!(vectors(got, 3), [Some(vec![4.0, 1.0]), None, Some(vec![10.0, 2.0])]);
    // One call for the batch, without its NULL row.
    let calls = calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0],
        (NEAR.to_owned(), EmbedMode::Query, vec!["gato".into(), "gato negro".into()])
    );
}

#[test]
fn the_mode_is_query_by_default_and_document_when_asked() {
    let (embed, calls) = node();
    let query = call(&embed, vec![text(Some(NEAR)), text(Some("gato"))], 1).unwrap();
    let asked = call(&embed, vec![text(Some(NEAR)), text(Some("gato")), text(Some("query"))], 1);
    let document =
        call(&embed, vec![text(Some(NEAR)), text(Some("gato")), text(Some("DOCUMENT"))], 1);
    assert_eq!(vectors(query, 1), [Some(vec![4.0, 1.0])]);
    assert_eq!(vectors(asked.unwrap(), 1), [Some(vec![4.0, 1.0])]);
    assert_eq!(vectors(document.unwrap(), 1), [Some(vec![104.0, 1.0])]);
    let modes: Vec<EmbedMode> = calls.borrow().iter().map(|c| c.1).collect();
    assert_eq!(modes, [EmbedMode::Query, EmbedMode::Query, EmbedMode::Document]);
    let error = call(&embed, vec![text(Some(NEAR)), text(Some("gato")), text(Some("passage"))], 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("'query' or 'document'"), "{error}");
}

#[test]
fn constant_arguments_give_a_constant() {
    let (embed, _) = node();
    let got = call(&embed, vec![text(Some(NEAR)), text(Some("perro"))], 5).unwrap();
    let ColumnarValue::Scalar(ScalarValue::FixedSizeList(list)) = &got else { panic!("{got:?}") };
    assert_eq!(list.value_length(), 2);
    assert_eq!(vectors(got, 1), [Some(vec![5.0, 1.0])]);
    let null = call(&embed, vec![text(Some(NEAR)), text(None)], 5).unwrap();
    assert!(matches!(&null, ColumnarValue::Scalar(s) if s.is_null()), "{null:?}");
}

#[test]
fn the_type_is_the_vector_of_the_model() {
    let (embed, _) = node();
    let field = field_of(&embed, &[text(Some(NEAR)), texts(&[Some("x")])]).unwrap();
    assert_eq!(field.data_type(), &super::super::vector_type(2));
    let field = field_of(&embed, &[text(Some(FAR)), texts(&[Some("x")])]).unwrap();
    assert_eq!(field.data_type(), &super::super::vector_type(1));
    assert!(field.is_nullable());
}

#[test]
fn the_model_and_the_mode_are_constant_texts() {
    let (embed, _) = node();
    let not_constant = field_of(&embed, &[texts(&[Some(NEAR)]), texts(&[Some("x")])]);
    assert!(not_constant.unwrap_err().to_string().contains("the model is a constant text"));
    let null_model = field_of(&embed, &[text(None), texts(&[Some("x")])]);
    assert!(null_model.unwrap_err().to_string().contains("the model is a constant text"));
    let mode = field_of(&embed, &[text(Some(NEAR)), texts(&[Some("x")]), texts(&[Some("query")])]);
    assert!(mode.unwrap_err().to_string().contains("the mode is 'query' or 'document'"));
    let gone = field_of(&embed, &[text(Some("gone")), texts(&[Some("x")])]);
    assert!(gone.unwrap_err().to_string().contains("embedding model not found: gone"));
    for types in
        [vec![DataType::Utf8], vec![DataType::Utf8; 4], vec![DataType::Utf8, DataType::Int64]]
    {
        let error = embed.coerce_types(&types).unwrap_err().to_string();
        assert!(error.contains(SIGNATURE), "{types:?}: {error}");
    }
    let coerced = embed.coerce_types(&[DataType::Utf8View, DataType::LargeUtf8, DataType::Null]);
    assert_eq!(coerced.unwrap(), [DataType::Utf8, DataType::Utf8, DataType::Utf8]);
}

#[test]
fn without_a_node_the_function_says_it_runs_on_one() {
    let embed = ScalarUDF::new_from_impl(Embed::default());
    let error = field_of(&embed, &[text(Some(NEAR)), text(Some("x"))]).unwrap_err().to_string();
    assert!(error.contains("runs the models of a node"), "{error}");
}

/// The simplification of `embed` with `args`.
fn simplified(function: &ScalarUDF, args: Vec<Expr>) -> ExprSimplifyResult {
    function.simplify(args, &SimplifyContext::default()).expect("simplified")
}

#[test]
fn constants_with_a_model_of_level_1_are_computed_once_when_planned() {
    let (embed, calls) = node();
    let args = || vec![lit(NEAR), lit("gato negro"), lit(MODE_DOCUMENT)];
    let ExprSimplifyResult::Simplified(Expr::Literal(value, _)) = simplified(&embed, args()) else {
        panic!("not computed when planned")
    };
    assert_eq!(vectors(ColumnarValue::Scalar(value.clone()), 1), [Some(vec![110.0, 2.0])]);
    // A statement planned twice (for the types of its parameters, then for its rows) embeds the text once.
    let ExprSimplifyResult::Simplified(Expr::Literal(again, _)) = simplified(&embed, args()) else {
        panic!("not computed when planned")
    };
    assert_eq!(again, value);
    assert_eq!(calls.borrow().len(), 1);
    // A NULL text is a NULL vector of the model's type.
    let ExprSimplifyResult::Simplified(Expr::Literal(null, _)) =
        simplified(&embed, vec![lit(NEAR), lit(ScalarValue::Utf8(None))])
    else {
        panic!("not computed when planned")
    };
    assert!(null.is_null());
    assert_eq!(null.data_type(), super::super::vector_type(2));
}

#[test]
fn a_column_or_a_model_out_of_the_process_waits_for_the_rows() {
    let (embed, calls) = node();
    assert!(matches!(
        simplified(&embed, vec![lit(NEAR), col("t")]),
        ExprSimplifyResult::Original(_)
    ));
    assert!(matches!(
        simplified(&embed, vec![lit(FAR), lit("gato")]),
        ExprSimplifyResult::Original(_)
    ));
    assert!(calls.borrow().is_empty());
    // The function is volatile: no fragment of another node carries it, and the planner does not fold it itself.
    assert_eq!(embed.signature().volatility, Volatility::Volatile);
}

#[test]
fn a_model_out_of_the_process_embeds_at_most_its_rows_a_statement() {
    let (embed, calls) = node();
    let two = call(&embed, vec![text(Some(FAR)), texts(&[Some("a"), Some("b")])], 2);
    assert_eq!(vectors(two.unwrap(), 2), [Some(vec![1.0]), Some(vec![1.0])]);
    // NULL rows do not count.
    let one = call(&embed, vec![text(Some(FAR)), texts(&[None, Some("c")])], 2);
    assert_eq!(vectors(one.unwrap(), 2), [None, Some(vec![1.0])]);
    let over = call(&embed, vec![text(Some(FAR)), texts(&[Some("d")])], 1).unwrap_err().to_string();
    assert!(over.contains("at most 3 rows a statement with embedding model far"), "{over}");
    assert_eq!(calls.borrow().len(), 2, "the row past the limit is not sent");
    // A model of level 1 has no such limit.
    let rows: Vec<Option<&str>> = vec![Some("x"); 10];
    assert!(call(&embed, vec![text(Some(NEAR)), texts(&rows)], 10).is_ok());
}

#[test]
fn over_a_column_a_model_with_a_limit_asks_its_operator_to_hold_the_rows() {
    let (embed, calls) = node();
    let far = ScalarValue::Utf8(Some(FAR.to_owned()));
    let near = ScalarValue::Utf8(Some(NEAR.to_owned()));
    let constant = ScalarValue::Utf8(Some("x".to_owned()));
    let limit = embed.rows_per_statement(&[Some(&far), None]).unwrap().expect("a limit");
    assert_eq!(limit.rows, CAP);
    assert!(limit.refusal.contains("at most 3 rows a statement with embedding model far"));
    // A constant text, a model without a limit and a function without a node hold nothing.
    assert_eq!(embed.rows_per_statement(&[Some(&far), Some(&constant)]).unwrap(), None);
    assert_eq!(embed.rows_per_statement(&[Some(&near), None]).unwrap(), None);
    let bare = ScalarUDF::new_from_impl(Embed::default());
    assert_eq!(bare.rows_per_statement(&[Some(&far), None]).unwrap(), None);
    assert!(embed.rows_per_statement(&[None, None]).is_err(), "the model is a constant");
    assert!(calls.borrow().is_empty(), "asking for the limit embeds nothing");
}

#[test]
fn a_model_that_gives_other_dimensions_is_an_error() {
    let models = Models { short: true, ..Models::default() };
    let embed = embed_function(Box::new(models));
    let error = call(&embed, vec![text(Some(NEAR)), texts(&[Some("x")])], 1).unwrap_err();
    assert!(error.to_string().contains("gave 1 components for 1 texts of 2 dimensions"), "{error}");
}
