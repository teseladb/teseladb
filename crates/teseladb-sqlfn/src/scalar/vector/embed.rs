//! `embed(model, text [, mode])` (026 FR-056, FR-071, contracts/sql-vector.md): the vector of a text with a model of the
//! node's catalog, as a `VECTOR(n)` of the model's dimensions. `mode` is `'query'`, the default, or `'document'`, which
//! gives the vector the model gives the documents of an index.
//!
//! The models are the node's: a statement gets them as a [`SqlEmbedder`] ([`embed_function`]), which resolves a name
//! with the node's catalog, embeds a batch of texts and counts their tokens against the tenant's
//! `embedTokensPerSecond`. The model and the mode are constant texts, so that the type is known when the statement is
//! planned; the text may be a column. A NULL text gives NULL and goes to no model.
//!
//! With constant arguments and a model of level 1, which runs in the process in microseconds, the vector is computed
//! once when the statement is planned ([`ScalarUDFImpl::simplify`]): the plan holds it as a constant, and a statement
//! planned more than once (for the types of its parameters, then for its rows) embeds the text once. Over a column the
//! projection evaluates the rows its step budget pays for (025 FR-027), so the texts go to the model in batches of
//! that size and a step never embeds a whole table. A model whose texts leave the process (levels 2 and 3) embeds at
//! most [`ROWS_PER_STATEMENT`] rows a statement: over a column, the operator that evaluates the call holds its rows
//! until it has them all ([`ScalarUDFImpl::rows_per_statement`]), so a statement past the limit fails before any of
//! its texts leaves.
//!
//! The function is volatile: no fragment carries it to another node, where the statement's models and its tenant's
//! account are not, and the planner does not fold it on its own. A statement planned without a node has no models and
//! refuses it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, FixedSizeListArray, Float32Array};
use teseladb_columns::buffer::NullBuffer;
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{DataType, Field, FieldRef};
pub use teseladb_embed::cache::EmbedMode;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::{
    ColumnarValue, Expr, ReturnFieldArgs, RowsPerStatement, ScalarFunctionArgs, ScalarUDF,
    ScalarUDFImpl, Signature, Volatility,
};

use super::{vector_element, vector_type};

/// The name of the function.
pub const EMBED: &str = "embed";
/// Its signature, in its errors.
pub const SIGNATURE: &str = "embed(model, text [, mode])";
/// The mode of a query, the default.
pub const MODE_QUERY: &str = "query";
/// The mode of a document.
pub const MODE_DOCUMENT: &str = "document";
/// The rows a statement embeds at most with a model of level 2 or 3 (contracts/sql-vector.md).
pub const ROWS_PER_STATEMENT: u64 = 1_000;

/// What the function needs to know of a model when the statement is planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlModel {
    /// The dimensions of its vectors.
    pub dimensions: usize,
    /// Whether it runs in this process (level 1): a call with constant arguments is computed when planned.
    pub at_planning: bool,
    /// The rows a statement embeds at most with it, `None` without a limit.
    pub rows_per_statement: Option<u64>,
}

/// The node's models, for one statement.
pub trait SqlEmbedder {
    /// The model named `name`.
    ///
    /// # Errors
    ///
    /// The node's error for a model it cannot embed with: one it does not have, one that is not ready, or one of a
    /// level or a provider it cannot run.
    fn model(&mut self, name: &str) -> Result<SqlModel>;

    /// The vectors of `texts` with model `name` in `mode`, one after the other in `out`, each of the model's
    /// dimensions; their tokens count against the tenant's `embedTokensPerSecond`.
    ///
    /// # Errors
    ///
    /// The tenant past its `embedTokensPerSecond`, a text the model refuses, or the node's error for the model.
    fn embed(
        &mut self,
        name: &str,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> Result<()>;

    /// The provider whose model `name` is, for the audit of the texts sent out of the cluster (026 FR-078); `None`
    /// for a model of the cluster.
    fn provider_of(&mut self, _name: &str) -> Option<String> {
        None
    }

    /// The tokens of the texts of the last [`SqlEmbedder::embed`] that answered: counted with the model's own
    /// tokenizer for a model of the cluster (levels 1 and 2), estimated as the client of the providers does for a
    /// provider's (026 FR-099, the usage of `POST /v1/embeddings`). `None` by default and before any call.
    fn embedded_tokens(&self) -> Option<u64> {
        None
    }

    /// Resolves the rerank model `name` of `rerank()` (026 FR-087): a rerank model of the tenant's provider or a cross
    /// encoder of the node's catalog, with the caller's privileges on it checked.
    ///
    /// # Errors
    ///
    /// The node's error for a model it cannot score with; by default every name is one it does not have.
    fn rerank_model(&mut self, name: &str) -> Result<()> {
        Err(SqlError::Plan(format!("rerank model not found: {name}")))
    }

    /// The scores of `texts` against `query` with the rerank model `name`, one per text in their order, in `out`;
    /// within the statement's time and the tenant's `embedTokensPerSecond` (026 FR-087, FR-088).
    ///
    /// # Errors
    ///
    /// The errors of [`SqlEmbedder::rerank_model`], the tenant past its limit, the time run out, or the node's error
    /// for the model.
    fn rerank(
        &mut self,
        name: &str,
        _query: &str,
        _texts: &[&str],
        _out: &mut Vec<f64>,
    ) -> Result<()> {
        self.rerank_model(name)
    }
}

/// A statement's embedder, which its `embed` and `rerank` share.
pub type SharedEmbedder = Rc<RefCell<Box<dyn SqlEmbedder>>>;

/// `embed` with the models of `embedder`, a statement's.
pub fn embed_function(embedder: Box<dyn SqlEmbedder>) -> ScalarUDF {
    embed_function_shared(Rc::new(RefCell::new(embedder)))
}

/// `embed` with the models of `embedder`, which other functions of the statement share.
pub fn embed_function_shared(embedder: SharedEmbedder) -> ScalarUDF {
    let node = Node {
        embedder,
        rows: RefCell::new(BTreeMap::new()),
        planned: RefCell::new(BTreeMap::new()),
    };
    ScalarUDF::new_from_impl(Embed { node: Some(Rc::new(node)), ..Embed::default() })
}

/// The models of a statement and what the function kept of them.
struct Node {
    embedder: SharedEmbedder,
    /// The rows each model with a limit embedded in the statement.
    rows: RefCell<BTreeMap<String, u64>>,
    /// The vectors computed when planned, by model, mode and text.
    planned: RefCell<BTreeMap<(String, EmbedMode, Option<String>), ScalarValue>>,
}

/// `embed`: without a node (the node's catalogue of functions lists it) or with a statement's models.
pub struct Embed {
    signature: Signature,
    node: Option<Rc<Node>>,
}

impl Default for Embed {
    fn default() -> Self {
        Self { signature: Signature::user_defined(Volatility::Volatile), node: None }
    }
}

impl std::fmt::Debug for Embed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Embed").field("node", &self.node.is_some()).finish()
    }
}

impl PartialEq for Embed {
    fn eq(&self, other: &Self) -> bool {
        match (&self.node, &other.node) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for Embed {}

impl Hash for Embed {
    fn hash<H: Hasher>(&self, state: &mut H) {
        EMBED.hash(state);
        self.node.as_ref().map(|n| Rc::as_ptr(n) as usize).hash(state);
    }
}

/// The error of a statement past the `cap` rows model `name` embeds in one.
fn refusal(cap: u64, name: &str) -> String {
    format!("{EMBED} embeds at most {cap} rows a statement with embedding model {name}")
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

/// The mode of a call: `'query'` without the argument or with NULL.
fn mode_of(args: usize, value: Option<&ScalarValue>) -> Result<EmbedMode> {
    let wrong = || bad("the mode is 'query' or 'document'");
    if args < 3 {
        return Ok(EmbedMode::Query);
    }
    let value = value.ok_or_else(wrong)?;
    if value.is_null() {
        return Ok(EmbedMode::Query);
    }
    match text_of(value).map(str::to_ascii_lowercase).as_deref() {
        Some(MODE_QUERY) => Ok(EmbedMode::Query),
        Some(MODE_DOCUMENT) => Ok(EmbedMode::Document),
        _ => Err(wrong()),
    }
}

/// The type of the vectors of `model`.
fn type_of(model: &SqlModel) -> Result<DataType> {
    let dimensions = i32::try_from(model.dimensions)
        .ok()
        .filter(|d| *d > 0)
        .ok_or_else(|| SqlError::Plan(format!("a model of {} dimensions", model.dimensions)))?;
    Ok(vector_type(dimensions))
}

/// The rows of a column of vectors of `dimensions` components, from `values`, with `valid` saying which rows hold one.
fn vectors_of(values: Vec<f32>, dimensions: usize, valid: Vec<bool>) -> Result<ArrayRef> {
    let width = i32::try_from(dimensions).map_err(|e| SqlError::Plan(e.to_string()))?;
    let nulls = valid.iter().any(|v| !v).then(|| NullBuffer::from(valid));
    let values = Rc::new(Float32Array::from(values));
    Ok(Rc::new(FixedSizeListArray::try_new(vector_element(), width, values, nulls)?))
}

impl Node {
    /// The vectors of `texts` with `model` (`name`), within the model's rows a statement.
    fn embed(
        &self,
        name: &str,
        model: &SqlModel,
        mode: EmbedMode,
        texts: &[&str],
    ) -> Result<Vec<f32>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let n = texts.len() as u64;
        if let Some(cap) = model.rows_per_statement {
            let done = self.rows.borrow().get(name).copied().unwrap_or(0);
            if done + n > cap {
                return Err(SqlError::Plan(refusal(cap, name)));
            }
        }
        let mut out = Vec::with_capacity(texts.len() * model.dimensions);
        self.embedder.borrow_mut().embed(name, mode, texts, &mut out)?;
        if out.len() != texts.len() * model.dimensions {
            return Err(SqlError::Internal(format!(
                "embedding model {name} gave {} components for {} texts of {} dimensions",
                out.len(),
                texts.len(),
                model.dimensions
            )));
        }
        if model.rows_per_statement.is_some() {
            *self.rows.borrow_mut().entry(name.to_owned()).or_insert(0) += n;
        }
        Ok(out)
    }

    /// The vector of one constant text, `NULL` for a NULL text.
    fn constant(
        &self,
        name: &str,
        model: &SqlModel,
        mode: EmbedMode,
        text: Option<&str>,
    ) -> Result<ScalarValue> {
        let Some(text) = text else { return ScalarValue::try_from(&type_of(model)?) };
        let values = self.embed(name, model, mode, &[text])?;
        let list = vectors_of(values, model.dimensions, vec![true])?;
        ScalarValue::try_from_array(list.as_ref(), 0)
    }
}

impl Embed {
    fn node(&self) -> Result<&Node> {
        self.node.as_deref().ok_or_else(|| {
            SqlError::Plan(format!(
                "{EMBED} runs the models of a node, and this statement runs without one: {SIGNATURE}"
            ))
        })
    }
}

impl ScalarUDFImpl for Embed {
    fn name(&self) -> &str {
        EMBED
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        if !(2..=3).contains(&arg_types.len()) {
            return Err(bad(&format!("{} arguments", arg_types.len())));
        }
        arg_types
            .iter()
            .map(|t| match t {
                DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View | DataType::Null => {
                    Ok(DataType::Utf8)
                }
                other => Err(bad(&format!("{EMBED} takes texts, not {other}"))),
            })
            .collect()
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Err(SqlError::Plan(format!("the type of {EMBED} is the vector of the model it names")))
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let node = self.node()?;
        let constants = args.scalar_arguments;
        let name = model_of(constants.first().copied().flatten())?;
        mode_of(constants.len(), constants.get(2).copied().flatten())?;
        let model = node.embedder.borrow_mut().model(name)?;
        Ok(Rc::new(Field::new(EMBED, type_of(&model)?, true)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let node = self.node()?;
        let constant = |i: usize| match args.args.get(i) {
            Some(ColumnarValue::Scalar(s)) => Some(s),
            _ => None,
        };
        let name = model_of(constant(0))?;
        let mode = mode_of(args.args.len(), constant(2))?;
        let model = node.embedder.borrow_mut().model(name)?;
        let texts = match args.args.get(1) {
            Some(ColumnarValue::Scalar(text)) => {
                let text = if text.is_null() { None } else { text_of(text) };
                return Ok(ColumnarValue::Scalar(node.constant(name, &model, mode, text)?));
            }
            Some(ColumnarValue::Array(texts)) => texts,
            None => return Err(bad("1 arguments")),
        };
        let texts = match texts.data_type() {
            DataType::Utf8 => Rc::clone(texts),
            _ => cast(texts.as_ref(), &DataType::Utf8)?,
        };
        let texts = texts.as_string::<i32>();
        let present: Vec<&str> = texts.iter().flatten().collect();
        let embedded = node.embed(name, &model, mode, &present)?;
        // The rows in place, a NULL row as zeros under its NULL.
        let mut values = Vec::with_capacity(texts.len() * model.dimensions);
        let mut chunks = embedded.chunks_exact(model.dimensions.max(1));
        for row in 0..texts.len() {
            match texts.is_valid(row).then(|| chunks.next()).flatten() {
                Some(vector) => values.extend_from_slice(vector),
                None => values.resize(values.len() + model.dimensions, 0.0),
            }
        }
        let valid = (0..texts.len()).map(|row| texts.is_valid(row)).collect();
        Ok(ColumnarValue::Array(vectors_of(values, model.dimensions, valid)?))
    }

    fn simplify(&self, args: Vec<Expr>, _info: &SimplifyContext) -> Result<ExprSimplifyResult> {
        let Some(node) = &self.node else { return Ok(ExprSimplifyResult::Original(args)) };
        let constants: Option<Vec<&ScalarValue>> = args
            .iter()
            .map(|arg| match arg {
                Expr::Literal(value, _) => Some(value),
                _ => None,
            })
            .collect();
        let Some(constants) = constants.filter(|c| c.len() >= 2) else {
            return Ok(ExprSimplifyResult::Original(args));
        };
        let name = model_of(Some(constants[0]))?.to_owned();
        let mode = mode_of(constants.len(), constants.get(2).copied())?;
        let model = node.embedder.borrow_mut().model(&name)?;
        if !model.at_planning {
            return Ok(ExprSimplifyResult::Original(args));
        }
        let text = (!constants[1].is_null()).then(|| text_of(constants[1])).flatten();
        let key = (name, mode, text.map(str::to_owned));
        if let Some(value) = node.planned.borrow().get(&key) {
            return Ok(ExprSimplifyResult::Simplified(Expr::Literal(value.clone(), None)));
        }
        let value = node.constant(&key.0, &model, mode, key.2.as_deref())?;
        node.planned.borrow_mut().insert(key, value.clone());
        Ok(ExprSimplifyResult::Simplified(Expr::Literal(value, None)))
    }

    /// Over a column, a model with a limit of rows a statement (levels 2 and 3): the operator holds the rows until it
    /// has them all, so a statement past the limit fails before any text leaves (026 FR-056, FR-078).
    fn rows_per_statement(
        &self,
        literal_arguments: &[Option<&ScalarValue>],
    ) -> Result<Option<RowsPerStatement>> {
        let Some(node) = &self.node else { return Ok(None) };
        if literal_arguments.get(1).copied().flatten().is_some() {
            return Ok(None);
        }
        let name = model_of(literal_arguments.first().copied().flatten())?;
        let model = node.embedder.borrow_mut().model(name)?;
        Ok(model
            .rows_per_statement
            .map(|cap| RowsPerStatement { rows: cap, refusal: refusal(cap, name) }))
    }

    fn documentation(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Vector Functions"),
                "The vector of a text with an embedding model of the node, as a VECTOR of the model's dimensions.",
                SIGNATURE,
            )
            .with_argument("model", "The name of a model of the node's catalog, as a constant text.")
            .with_argument("text", "The text to embed; NULL gives NULL.")
            .with_argument("mode", "'query', the default, or 'document', as a constant text.")
            .build()
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
