//! `chunks(text, strategy [, max_tokens, overlap_tokens [, model]])` in `FROM` (026 FR-057, contracts/sql-vector.md):
//! the passages of a text with the chunkers of `teseladb_embed::chunk`, as a table of `ordinal`, `start`, `end` (bytes
//! in the text, on character boundaries) and `text`.
//!
//! The planner reads the arguments as constants and checks them with the limits of `contracts/chunking.md` before any
//! token is counted ([`chunks_call`]); the tokens are those of the [`PassageModel`] the node's [`PassageModels`] gives
//! for `model`, a `READY` model of the catalog, or for its default model without one, so that the passages are those
//! an index of that model makes. The model's maximum length bounds `max_tokens` and gives its default. `structure`
//! reads the text as Markdown. A `NULL` or empty text has no passage, and a statement planned without a node has no
//! model and refuses the function.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_embed::chunk::{
    ChunkingSpec, STRATEGY_ARRAY, STRATEGY_FIXED, STRATEGY_SENTENCE, STRATEGY_STRUCTURE, Strategy,
    TokenCounter, chunk_text,
};
use teseladb_sqlplan::common::{Result as PlanResult, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{Expr, TableSource};

use crate::table_search::{literal_source, text_of, whole_of};

/// The name of the function.
pub const CHUNKS: &str = "chunks";
/// Its signature, in its errors.
pub const SIGNATURE: &str = "chunks(text, strategy [, max_tokens, overlap_tokens [, model]])";
/// Its columns.
pub const CHUNK_COLUMNS: [&str; 4] = ["ordinal", "start", "end", "text"];

/// A model whose tokens `chunks()` counts.
pub trait PassageModel {
    /// The tokens of `text`.
    fn count(&mut self, text: &str) -> usize;

    /// The model's maximum length in tokens, `None` if it has none.
    fn max_tokens(&self) -> Option<usize>;
}

/// The models `chunks()` counts with on a node: the one a call names, or the default model.
pub trait PassageModels {
    /// The model named `name`, the default model when `None`.
    ///
    /// # Errors
    ///
    /// The node's error for a model it cannot count with (one that does not exist, is not `READY`, or whose
    /// tokenizer is not on the node).
    fn model(&mut self, name: Option<&str>) -> PlanResult<&mut dyn PassageModel>;
}

/// One model for every call: what a statement gets from [`crate::catalog::StatementCatalog::with_passage_model`].
/// A call that names a model is refused: there is no catalog to look it up in.
pub struct OneModel(pub Box<dyn PassageModel>);

impl PassageModels for OneModel {
    fn model(&mut self, name: Option<&str>) -> PlanResult<&mut dyn PassageModel> {
        match name {
            None => Ok(self.0.as_mut()),
            Some(name) => Err(SqlError::Plan(format!(
                "{CHUNKS} cannot count with model {name}: this statement runs without a catalog of models"
            ))),
        }
    }
}

/// Whether `name` is a table function the planner reads as a table: a search function or `chunks()`.
pub fn is_table_function(name: &str) -> bool {
    crate::table_search::SearchFunction::of(name).is_some() || name.eq_ignore_ascii_case(CHUNKS)
}

/// A call of `chunks()` with its arguments checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunksCall {
    /// The text, `None` for `NULL`.
    pub text: Option<String>,
    /// The chunking, before the model's defaults and limits.
    pub spec: ChunkingSpec,
    /// The model it names, `None` for the default model.
    pub model: Option<String>,
}

fn bad(what: &str) -> SqlError {
    SqlError::Plan(format!("{what}: {SIGNATURE}"))
}

/// An optional whole argument named `what`, `None` if absent or `NULL`.
fn optional_whole(value: Option<&ScalarValue>, what: &str) -> PlanResult<Option<i64>> {
    match value.filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => whole_of(v).map(Some).ok_or_else(|| bad(&format!("{what} is a whole number"))),
    }
}

/// The call of `chunks()` with the constants `args`.
///
/// # Errors
///
/// Another number of arguments, or an argument the function does not take.
pub fn chunks_call(args: &[ScalarValue]) -> PlanResult<ChunksCall> {
    if !(2..=5).contains(&args.len()) {
        return Err(bad(&format!("{} arguments", args.len())));
    }
    let text = match &args[0] {
        value if value.is_null() => None,
        value => Some(text_of(value).ok_or_else(|| bad("the text is a text"))?.to_owned()),
    };
    let strategies = format!(
        "the strategy is {STRATEGY_FIXED}, {STRATEGY_SENTENCE}, {STRATEGY_STRUCTURE} or {STRATEGY_ARRAY}"
    );
    let strategy = text_of(&args[1])
        .and_then(|name| Strategy::parse(&name.to_ascii_lowercase()))
        .ok_or_else(|| bad(&strategies))?;
    let spec = ChunkingSpec {
        strategy,
        max_tokens: optional_whole(args.get(2), "max_tokens")?,
        overlap_tokens: optional_whole(args.get(3), "overlap_tokens")?,
        format: None,
    };
    let model = match args.get(4).filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(text_of(v).ok_or_else(|| bad("the model is a text"))?.to_owned()),
    };
    Ok(ChunksCall { text, spec, model })
}

/// The schema of the table of `chunks()`.
pub fn schema() -> Schema {
    Schema::new(vec![
        Field::new(CHUNK_COLUMNS[0], DataType::Int64, false),
        Field::new(CHUNK_COLUMNS[1], DataType::Int64, false),
        Field::new(CHUNK_COLUMNS[2], DataType::Int64, false),
        Field::new(CHUNK_COLUMNS[3], DataType::Utf8, false),
    ])
}

/// Counts with a [`PassageModel`].
struct Counter<'m>(&'m mut dyn PassageModel);

impl TokenCounter for Counter<'_> {
    fn count(&mut self, text: &str) -> usize {
        self.0.count(text)
    }
}

/// The table of `call`, its passages counted with `model`.
///
/// # Errors
///
/// A chunking outside the limits of the model.
pub fn chunks_source(
    call: &ChunksCall,
    model: &mut dyn PassageModel,
) -> PlanResult<Rc<dyn TableSource>> {
    let config = call
        .spec
        .resolve(model.max_tokens())
        .map_err(|e| SqlError::Plan(format!("{e}: {SIGNATURE}")))?;
    let schema: SchemaRef = Rc::new(schema());
    let Some(text) = call.text.as_deref() else {
        return literal_source(schema, Vec::new());
    };
    let whole = |n: usize| Expr::Literal(ScalarValue::Int64(Some(n as i64)), None);
    let rows = chunk_text(text, &config, &mut Counter(model))
        .passages
        .iter()
        .map(|p| {
            vec![
                whole(p.ordinal as usize),
                whole(p.start),
                whole(p.end),
                Expr::Literal(ScalarValue::Utf8(Some(text[p.start..p.end].to_owned())), None),
            ]
        })
        .collect();
    literal_source(schema, rows)
}
