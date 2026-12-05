//! The search functions in `FROM` (026 FR-054, FR-055, contracts/sql-vector.md): `vector_search()` over
//! `$vectorSearch`, `text_search()` over `$search` and `hybrid_search()` over the fusion of both, as 010's
//! `$rankFusion` and `$scoreFusion` fuse them.
//!
//! The planner reads a call's arguments as constants and checks them ([`search_call`]) before anything is searched;
//! the node's [`TableSearcher`] runs the search once per call, at the statement's mark, and its rows become the table
//! of the call: `_id` and `score`, and for `vector_search()` the columns of the best passage of each document, `NULL`
//! over a `vector` field, which has no passages (026 FR-041). A catalogue without a searcher (a statement planned without a node) refuses
//! the functions.

use std::borrow::Cow;
use std::rc::Rc;

use teseladb_bson::Document;
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::{DFSchema, Result as PlanResult, ScalarValue, SqlError};
use teseladb_sqlplan::expr::execution_props::ExecutionProps;
use teseladb_sqlplan::expr::logical_plan::EmptyRelation;
use teseladb_sqlplan::expr::logical_plan::builder::LogicalPlanBuilder;
use teseladb_sqlplan::expr::physical_planning_context::PhysicalPlanningContext;
use teseladb_sqlplan::expr::{Expr, LogicalPlan, TableSource};
use teseladb_sqlplan::optimizer::evaluator::create_physical_expr;

use crate::source::BatchDecoder;

/// `vector_search(table, index, query, k [, filter, num_candidates, exact])`.
pub const VECTOR_SEARCH: &str = "vector_search";
/// `text_search(table, index, query, k)`.
pub const TEXT_SEARCH: &str = "text_search";
/// `hybrid_search(table, vector_index, text_index, query, k [, method])`.
pub const HYBRID_SEARCH: &str = "hybrid_search";
/// The method of `hybrid_search()` that fuses by rank, the default.
pub const METHOD_RRF: &str = "rrf";
/// The method of `hybrid_search()` that fuses by score.
pub const METHOD_SCORE: &str = "score";

/// The columns of the rows of a search: the document's `_id` and its score.
pub const ID_COLUMN: &str = "_id";
/// See [`ID_COLUMN`].
pub const SCORE_COLUMN: &str = "score";
/// The columns of the passage of a row of `vector_search()`: its ordinal, its offsets and its text.
pub const PASSAGE_COLUMNS: [&str; 4] =
    ["passage_ordinal", "passage_start", "passage_end", "passage_text"];

/// The candidates of an approximate search when the call gives none: ten times k, as an order by a distance takes
/// them (`vector_candidates`), within the bounds of `numCandidates`.
pub const CANDIDATES_PER_ROW: usize = 10;
/// The most candidates `$vectorSearch` takes.
pub const MAX_CANDIDATES: usize = 10_000;

/// Which search function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFunction {
    /// `vector_search()`.
    Vector,
    /// `text_search()`.
    Text,
    /// `hybrid_search()`.
    Hybrid,
}

impl SearchFunction {
    /// The function of `name`, in any case; `None` for a name of no search function.
    pub fn of(name: &str) -> Option<SearchFunction> {
        match name.to_ascii_lowercase().as_str() {
            VECTOR_SEARCH => Some(SearchFunction::Vector),
            TEXT_SEARCH => Some(SearchFunction::Text),
            HYBRID_SEARCH => Some(SearchFunction::Hybrid),
            _ => None,
        }
    }

    /// Its name.
    pub fn name(self) -> &'static str {
        match self {
            SearchFunction::Vector => VECTOR_SEARCH,
            SearchFunction::Text => TEXT_SEARCH,
            SearchFunction::Hybrid => HYBRID_SEARCH,
        }
    }

    /// The arguments it takes, as its error writes them, and how many at least and at most.
    fn signature(self) -> (&'static str, usize, usize) {
        match self {
            SearchFunction::Vector => {
                ("vector_search(table, index, query, k [, filter, num_candidates, exact])", 4, 7)
            }
            SearchFunction::Text => ("text_search(table, index, query, k)", 4, 4),
            SearchFunction::Hybrid => {
                ("hybrid_search(table, vector_index, text_index, query, k [, method])", 5, 6)
            }
        }
    }

    /// The schema of its rows, with `_id` of type `id`.
    pub fn schema(self, id: DataType) -> Schema {
        let mut fields = vec![
            Field::new(ID_COLUMN, id, true),
            Field::new(SCORE_COLUMN, DataType::Float64, true),
        ];
        if self == SearchFunction::Vector {
            let [ordinal, start, end, text] = PASSAGE_COLUMNS;
            fields.extend([
                Field::new(ordinal, DataType::Int64, true),
                Field::new(start, DataType::Int64, true),
                Field::new(end, DataType::Int64, true),
                Field::new(text, DataType::Utf8, true),
            ]);
        }
        Schema::new(fields)
    }
}

/// What a search looks for: a text, which the index's model embeds for a vector index, or a vector.
#[derive(Debug, Clone, PartialEq)]
pub enum SearchQuery {
    /// A text.
    Text(String),
    /// A vector, finite components.
    Vector(Vec<f32>),
}

/// How `hybrid_search()` fuses its two searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fusion {
    /// By reciprocal rank, as `$rankFusion` (`rrf`).
    Rank,
    /// By the scores of each search normalized, as `$scoreFusion` (`score`).
    Score,
}

/// A call of a search function, its arguments read and checked.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchCall {
    /// The function.
    pub function: SearchFunction,
    /// The table searched, in the session's database.
    pub table: String,
    /// The index: the vector index of `vector_search()` and `hybrid_search()`, the text index of `text_search()`.
    pub index: String,
    /// The text index of `hybrid_search()`.
    pub text_index: Option<String>,
    /// What it looks for.
    pub query: SearchQuery,
    /// The rows it gives at most, one or more.
    pub k: usize,
    /// The filter of `$vectorSearch`, given as JSON text.
    pub filter: Option<Document>,
    /// The candidates of the approximate search, when given.
    pub num_candidates: Option<usize>,
    /// Whether the vector search compares every vector.
    pub exact: bool,
    /// How `hybrid_search()` fuses; [`Fusion::Rank`] for the other functions.
    pub fusion: Fusion,
}

impl SearchCall {
    /// The candidates of its approximate vector search: those it gives, or ten times k, within `numCandidates`.
    pub fn candidates(&self) -> usize {
        self.num_candidates
            .unwrap_or(self.k.saturating_mul(CANDIDATES_PER_ROW))
            .clamp(self.k.min(MAX_CANDIDATES), MAX_CANDIDATES)
    }
}

/// What runs the searches of a statement: the node's, made for the thread the statement runs in.
pub trait TableSearcher {
    /// The rows of `call` over a table of `database`, best first: documents with `_id` and `score`, and for
    /// `vector_search()` the fields of [`PASSAGE_COLUMNS`] when the index scores passages.
    ///
    /// # Errors
    ///
    /// The search's own, with its code, and the user's authorization on the table.
    fn search(&mut self, database: &str, call: &SearchCall) -> PlanResult<Vec<Document>>;

    /// Makes the searches read at the statement's mark, `(physical, logical)`, once the node chose it. Nothing by
    /// default: a searcher that reads at the command's mark.
    fn read_at(&mut self, _mark: (u64, u32)) {}
}

/// The error of an argument of `function` that the function does not take.
fn bad(function: SearchFunction, what: &str) -> SqlError {
    SqlError::Plan(format!("{what}: {}", function.signature().0))
}

pub(crate) fn text_of(value: &ScalarValue) -> Option<&str> {
    match value {
        ScalarValue::Utf8(Some(s))
        | ScalarValue::LargeUtf8(Some(s))
        | ScalarValue::Utf8View(Some(s)) => Some(s),
        _ => None,
    }
}

pub(crate) fn whole_of(value: &ScalarValue) -> Option<i64> {
    if !value.data_type().is_integer() {
        return None;
    }
    match value.cast_to(&DataType::Int64).ok()? {
        ScalarValue::Int64(n) => n,
        _ => None,
    }
}

/// `value` as a count of one or more, or the error that names it `what`.
fn count_of(function: SearchFunction, value: &ScalarValue, what: &str) -> PlanResult<usize> {
    whole_of(value)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n >= 1)
        .ok_or_else(|| bad(function, &format!("{what} is a whole number of one or more")))
}

fn query_of(function: SearchFunction, value: &ScalarValue) -> PlanResult<SearchQuery> {
    if let Some(text) = text_of(value) {
        return Ok(SearchQuery::Text(text.to_owned()));
    }
    let vector = matches!(value.data_type(), DataType::FixedSizeList(..) | DataType::List(_))
        .then(|| teseladb_sqlexec::physical_planner::query_vector(value).ok())
        .flatten();
    match (function, vector) {
        (SearchFunction::Vector, Some(vector)) => Ok(SearchQuery::Vector(vector)),
        (SearchFunction::Vector, None) => Err(bad(function, "the query is a text or a vector")),
        _ => Err(bad(function, "the query is a text")),
    }
}

fn filter_of(function: SearchFunction, value: &ScalarValue) -> PlanResult<Option<Document>> {
    if value.is_null() {
        return Ok(None);
    }
    let text = text_of(value).ok_or_else(|| bad(function, "the filter is JSON text"))?;
    let parsed = teseladb_bson::extjson::parse(text)
        .map_err(|e| bad(function, &format!("the filter is not a JSON document ({e:?})")))?;
    Ok(Some(parsed))
}

/// The call of `function` with the constants `args`.
///
/// # Errors
///
/// An argument the function does not take, or another number of arguments.
pub fn search_call(function: SearchFunction, args: &[ScalarValue]) -> PlanResult<SearchCall> {
    let (_, least, most) = function.signature();
    if args.len() < least || args.len() > most {
        return Err(bad(function, &format!("{} arguments", args.len())));
    }
    let name = |i: usize, what: &str| {
        text_of(&args[i])
            .map(str::to_owned)
            .ok_or_else(|| bad(function, &format!("the {what} is a text")))
    };
    let table = name(0, "table")?;
    let index = name(1, "index")?;
    let (text_index, rest) = match function {
        SearchFunction::Hybrid => (Some(name(2, "text index")?), &args[3..]),
        _ => (None, &args[2..]),
    };
    let query = query_of(function, &rest[0])?;
    let k = count_of(function, &rest[1], "k")?;
    let optional = |i: usize| rest.get(i).filter(|value| !value.is_null());
    let mut call = SearchCall {
        function,
        table,
        index,
        text_index,
        query,
        k,
        filter: None,
        num_candidates: None,
        exact: false,
        fusion: Fusion::Rank,
    };
    match function {
        SearchFunction::Vector => {
            call.filter =
                rest.get(2).map(|value| filter_of(function, value)).transpose()?.flatten();
            call.num_candidates =
                optional(3).map(|value| count_of(function, value, "num_candidates")).transpose()?;
            call.exact = match optional(4) {
                None => false,
                Some(ScalarValue::Boolean(Some(exact))) => *exact,
                Some(_) => return Err(bad(function, "exact is a boolean")),
            };
        }
        SearchFunction::Hybrid => {
            call.fusion = match optional(2).map(|value| text_of(value).map(str::to_ascii_lowercase))
            {
                None => Fusion::Rank,
                Some(Some(method)) if method == METHOD_RRF => Fusion::Rank,
                Some(Some(method)) if method == METHOD_SCORE => Fusion::Score,
                Some(_) => {
                    return Err(bad(
                        function,
                        &format!("the method is '{METHOD_RRF}' or '{METHOD_SCORE}'"),
                    ));
                }
            };
        }
        SearchFunction::Text => {}
    }
    Ok(call)
}

/// The value of the constant `expr`, an argument of `function`.
///
/// # Errors
///
/// An argument that is not constant, or whose evaluation fails.
pub fn constant_of(function: SearchFunction, expr: &Expr) -> PlanResult<ScalarValue> {
    constant(expr, function.signature().0)
}

/// The value of the constant `expr`, an argument of the table function of `signature`.
///
/// # Errors
///
/// An argument that is not constant, or whose evaluation fails.
pub(crate) fn constant(expr: &Expr, signature: &str) -> PlanResult<ScalarValue> {
    if let Expr::Literal(value, _) = expr {
        return Ok(value.clone());
    }
    let not_constant =
        |e: SqlError| SqlError::Plan(format!("its arguments are constants ({e}): {signature}"));
    let schema = DFSchema::empty();
    let physical = create_physical_expr(
        expr,
        &schema,
        &ExecutionProps::new(),
        &PhysicalPlanningContext::default(),
    )
    .map_err(not_constant)?;
    let options = RecordBatchOptions::new().with_row_count(Some(1));
    let row = RecordBatch::try_new_with_options(Rc::new(Schema::empty()), Vec::new(), &options)?;
    let array = physical.evaluate(&row).and_then(|v| v.into_array(1)).map_err(not_constant)?;
    ScalarValue::try_from_array(&array, 0)
}

/// The rows of a search as the table of its call: what the planner reads in place of the call.
#[derive(Debug)]
struct SearchRows {
    schema: SchemaRef,
    plan: LogicalPlan,
}

impl TableSource for SearchRows {
    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn get_logical_plan(&'_ self) -> Option<Cow<'_, LogicalPlan>> {
        Some(Cow::Borrowed(&self.plan))
    }
}

/// The table of the rows `found` of `function`, whose `_id` is of type `id`.
///
/// # Errors
///
/// A row that does not decode into the columns of the function.
pub fn rows_source(
    function: SearchFunction,
    found: &[Document],
    id: DataType,
) -> PlanResult<Rc<dyn TableSource>> {
    let schema: SchemaRef = Rc::new(function.schema(id));
    if found.is_empty() {
        return literal_source(schema, Vec::new());
    }
    let mut decoder = BatchDecoder::new(Rc::clone(&schema), None);
    for row in found {
        let bytes = row.to_bytes().map_err(|e| SqlError::Execution(format!("{e:?}")))?;
        decoder.push_row(&bytes).map_err(|e| SqlError::Execution(e.to_string()))?;
    }
    let batch = decoder.finish().map_err(|e| SqlError::Execution(e.to_string()))?;
    let values = (0..batch.num_rows())
        .map(|row| {
            batch
                .columns()
                .iter()
                .map(|column| Ok(Expr::Literal(ScalarValue::try_from_array(column, row)?, None)))
                .collect::<PlanResult<Vec<Expr>>>()
        })
        .collect::<PlanResult<Vec<_>>>()?;
    literal_source(schema, values)
}

/// The table of the rows `values`, literals in the columns of `schema`, as the planner reads a table function's.
///
/// # Errors
///
/// A row whose values do not fit the columns.
pub(crate) fn literal_source(
    schema: SchemaRef,
    values: Vec<Vec<Expr>>,
) -> PlanResult<Rc<dyn TableSource>> {
    let df_schema = Rc::new(DFSchema::try_from(Rc::clone(&schema))?);
    if values.is_empty() {
        let plan =
            LogicalPlan::EmptyRelation(EmptyRelation { produce_one_row: false, schema: df_schema });
        return Ok(Rc::new(SearchRows { schema, plan }));
    }
    // A `VALUES` names its columns `column1`, `column2`…: a projection gives them the function's names.
    let named = schema.fields().iter().enumerate().map(|(i, field)| {
        teseladb_sqlplan::expr::col(format!("column{}", i + 1)).alias(field.name())
    });
    let plan =
        LogicalPlanBuilder::values_with_schema(values, &df_schema)?.project(named)?.build()?;
    Ok(Rc::new(SearchRows { schema, plan }))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn call(k: usize, num_candidates: Option<usize>) -> SearchCall {
        SearchCall {
            function: SearchFunction::Vector,
            table: "t".into(),
            index: "i".into(),
            text_index: None,
            query: SearchQuery::Text("x".into()),
            k,
            filter: None,
            num_candidates,
            exact: false,
            fusion: Fusion::Rank,
        }
    }

    #[test]
    fn the_candidates_are_ten_per_row_within_the_bounds_of_the_stage() {
        assert_eq!(call(10, None).candidates(), 100);
        assert_eq!(call(10, Some(40)).candidates(), 40);
        assert_eq!(call(10, Some(3)).candidates(), 10, "never fewer than k");
        assert_eq!(call(5_000, None).candidates(), MAX_CANDIDATES);
        assert_eq!(call(20_000, None).candidates(), MAX_CANDIDATES);
    }

    #[test]
    fn the_names_of_the_functions_are_read_in_any_case() {
        assert_eq!(SearchFunction::of("Vector_Search"), Some(SearchFunction::Vector));
        assert_eq!(SearchFunction::of("text_search"), Some(SearchFunction::Text));
        assert_eq!(SearchFunction::of("HYBRID_SEARCH"), Some(SearchFunction::Hybrid));
        assert_eq!(SearchFunction::of("generate_series"), None);
        assert_eq!(SearchFunction::Hybrid.name(), HYBRID_SEARCH);
    }

    #[test]
    fn an_empty_search_is_a_table_without_rows() {
        let source = rows_source(SearchFunction::Text, &[], DataType::Int64).expect("a source");
        let plan = source.get_logical_plan().expect("a plan");
        assert!(matches!(plan.as_ref(), LogicalPlan::EmptyRelation(_)));
        assert_eq!(source.schema().fields().len(), 2);
    }
}
