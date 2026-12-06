//! `rerank(model, query, text)` (026 FR-087, FR-088, `contracts/rerank.md`, «`rerank()` en SQL»): the score the rerank
//! model gives the pair of `query` and `text`, as a `Float64` a row. The model is a rerank model of the tenant's provider
//! or a cross encoder of the node's catalog, named by a constant text; the query and the text may be columns.
//!
//! The function has the limits of `$rerank`: a statement scores at most [`ROWS_PER_STATEMENT`] rows, the operator that
//! evaluates the call over a column holding its rows until it has them all, so that a statement past the limit fails
//! before any of its texts leaves ([`ScalarUDFImpl::rows_per_statement`]); the time and the tokens are the node's, which
//! scores within the statement's `maxTimeMS` and the tenant's `embedTokensPerSecond`; and the privileges are those of
//! the stage, which the node checks when it resolves the model, before any text is scored. A NULL query or text gives
//! NULL and goes to no model. The rows of one query go to the model together, in the order they came.
//!
//! The function is volatile and runs on the node of the statement, as `embed` does ([`super::embed`]).

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, Float64Array, StringArray};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{
    ColumnarValue, RowsPerStatement, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature,
    Volatility,
};

use super::embed::SharedEmbedder;

/// The name of the function.
pub const RERANK: &str = "rerank";
/// Its signature, in its errors.
pub const SIGNATURE: &str = "rerank(model, query, text)";
/// The rows a statement scores at most, the documents of one `$rerank` (`contracts/rerank.md`, «Topes y presupuestos»).
pub const ROWS_PER_STATEMENT: u64 = 1_000;

/// `rerank` with the models of `embedder`, a statement's, which `embed` of the same statement shares.
pub fn rerank_function(embedder: SharedEmbedder) -> ScalarUDF {
    let node = Node { embedder, rows: std::cell::Cell::new(0) };
    ScalarUDF::new_from_impl(Rerank { node: Some(Rc::new(node)), ..Rerank::default() })
}

/// The models of a statement and the rows the function scored in it.
struct Node {
    embedder: SharedEmbedder,
    rows: std::cell::Cell<u64>,
}

/// `rerank`: without a node (the node's catalogue of functions lists it) or with a statement's models.
pub struct Rerank {
    signature: Signature,
    node: Option<Rc<Node>>,
}

impl Default for Rerank {
    fn default() -> Self {
        Self { signature: Signature::user_defined(Volatility::Volatile), node: None }
    }
}

impl std::fmt::Debug for Rerank {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rerank").field("node", &self.node.is_some()).finish()
    }
}

impl PartialEq for Rerank {
    fn eq(&self, other: &Self) -> bool {
        match (&self.node, &other.node) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for Rerank {}

impl Hash for Rerank {
    fn hash<H: Hasher>(&self, state: &mut H) {
        RERANK.hash(state);
        self.node.as_ref().map(|n| Rc::as_ptr(n) as usize).hash(state);
    }
}

/// The error of a statement past the rows it may score.
fn refusal() -> String {
    format!("{RERANK} scores at most {ROWS_PER_STATEMENT} rows a statement")
}

fn bad(what: &str) -> SqlError {
    SqlError::Plan(format!("{what}: {SIGNATURE}"))
}

/// The text of a constant, `None` for anything else.
fn text_of(value: &ScalarValue) -> Option<&str> {
    match value {
        ScalarValue::Utf8(Some(s))
        | ScalarValue::LargeUtf8(Some(s))
        | ScalarValue::Utf8View(Some(s)) => Some(s),
        _ => None,
    }
}

/// The model a call names: a constant text.
fn model_of(value: Option<&ScalarValue>) -> Result<&str> {
    value.and_then(text_of).ok_or_else(|| bad("the model is a constant text"))
}

/// An argument as a column of texts of `rows` rows.
fn texts_of(value: &ColumnarValue, rows: usize) -> Result<ArrayRef> {
    let array = value.to_array(rows)?;
    Ok(match array.data_type() {
        DataType::Utf8 => array,
        _ => cast(array.as_ref(), &DataType::Utf8)?,
    })
}

impl Node {
    /// The scores of `pairs`, a query and a text each, `None` where either is NULL: the rows of each query go to the
    /// model together, within the statement's rows.
    fn score(
        &self,
        name: &str,
        pairs: &[(Option<&str>, Option<&str>)],
    ) -> Result<Vec<Option<f64>>> {
        let mut by_query: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (row, pair) in pairs.iter().enumerate() {
            if let (Some(query), Some(_)) = pair {
                by_query.entry(query).or_default().push(row);
            }
        }
        let n: u64 = by_query.values().map(|rows| rows.len() as u64).sum();
        if self.rows.get() + n > ROWS_PER_STATEMENT {
            return Err(SqlError::Plan(refusal()));
        }
        let mut scores = vec![None; pairs.len()];
        for (query, rows) in by_query {
            let texts: Vec<&str> = rows.iter().filter_map(|&r| pairs[r].1).collect();
            let mut out = Vec::with_capacity(texts.len());
            self.embedder.borrow_mut().rerank(name, query, &texts, &mut out)?;
            if out.len() != texts.len() {
                return Err(SqlError::Internal(format!(
                    "rerank model {name} gave {} scores for {} texts",
                    out.len(),
                    texts.len()
                )));
            }
            for (&row, score) in rows.iter().zip(out) {
                scores[row] = Some(score);
            }
        }
        self.rows.set(self.rows.get() + n);
        Ok(scores)
    }
}

impl Rerank {
    fn node(&self) -> Result<&Node> {
        self.node.as_deref().ok_or_else(|| {
            SqlError::Plan(format!(
                "{RERANK} runs the models of a node, and this statement runs without one: {SIGNATURE}"
            ))
        })
    }
}

impl ScalarUDFImpl for Rerank {
    fn name(&self) -> &str {
        RERANK
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        if arg_types.len() != 3 {
            return Err(bad(&format!("{} arguments", arg_types.len())));
        }
        arg_types
            .iter()
            .map(|t| match t {
                DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View | DataType::Null => {
                    Ok(DataType::Utf8)
                }
                other => Err(bad(&format!("{RERANK} takes texts, not {other}"))),
            })
            .collect()
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Float64)
    }

    fn return_field_from_args(
        &self,
        args: teseladb_sqlplan::expr::ReturnFieldArgs,
    ) -> Result<teseladb_columns::datatypes::FieldRef> {
        let node = self.node()?;
        let name = model_of(args.scalar_arguments.first().copied().flatten())?;
        // The model is resolved, and the caller's privileges on it checked, before any text is scored.
        node.embedder.borrow_mut().rerank_model(name)?;
        Ok(Rc::new(teseladb_columns::datatypes::Field::new(RERANK, DataType::Float64, true)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let node = self.node()?;
        let [model, query, text] = args.args.as_slice() else {
            return Err(bad(&format!("{} arguments", args.args.len())));
        };
        let ColumnarValue::Scalar(model) = model else {
            return Err(bad("the model is a constant text"));
        };
        let name = model_of(Some(model))?;
        if let (ColumnarValue::Scalar(q), ColumnarValue::Scalar(t)) = (query, text) {
            let pair = [(text_of(q), text_of(t))];
            let score = node.score(name, &pair)?.remove(0);
            return Ok(ColumnarValue::Scalar(ScalarValue::Float64(score)));
        }
        let rows = args.number_rows;
        let (queries, texts) = (texts_of(query, rows)?, texts_of(text, rows)?);
        let (queries, texts): (&StringArray, &StringArray) =
            (queries.as_string::<i32>(), texts.as_string::<i32>());
        let pairs: Vec<(Option<&str>, Option<&str>)> = (0..rows)
            .map(|r| {
                (
                    queries.is_valid(r).then(|| queries.value(r)),
                    texts.is_valid(r).then(|| texts.value(r)),
                )
            })
            .collect();
        let scores = node.score(name, &pairs)?;
        Ok(ColumnarValue::Array(Rc::new(Float64Array::from(scores))))
    }

    /// Over a column, every model: the operator holds the rows until it has them all, so a statement past the limit
    /// fails before any text leaves (026 FR-088).
    fn rows_per_statement(
        &self,
        literal_arguments: &[Option<&ScalarValue>],
    ) -> Result<Option<RowsPerStatement>> {
        if self.node.is_none() || literal_arguments.iter().skip(1).all(Option::is_some) {
            return Ok(None);
        }
        model_of(literal_arguments.first().copied().flatten())?;
        Ok(Some(RowsPerStatement { rows: ROWS_PER_STATEMENT, refusal: refusal() }))
    }

    fn documentation(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Vector Functions"),
                "The score a rerank model gives a query and a text, as a DOUBLE.",
                SIGNATURE,
            )
            .with_argument(
                "model",
                "A rerank model of the tenant's provider or a cross encoder of the node's catalog, as a constant text.",
            )
            .with_argument("query", "The query; NULL gives NULL.")
            .with_argument("text", "The text scored against the query; NULL gives NULL.")
            .build()
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
