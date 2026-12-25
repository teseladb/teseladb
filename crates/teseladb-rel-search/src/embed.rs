//! The models of 026 in SQL: the vector of a text, how well a text answers another and the texts of an index by their
//! meaning. The node that serves the session runs the models, with the limits and the permissions of its tenant.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::FLOAT4OID;
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};

use crate::query::PARTS;
use crate::wrong;

/// What a text is for: some models read a query in another way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// A text to find.
    Document,
    /// What is looked for.
    Query,
}

/// The models of a node. An unknown model, a limit and a missing permission are its errors.
pub trait Models {
    /// Waits, before a text goes to a model, until the database of the session may send one.
    fn turn(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    /// Counts, once a text has its vector, what it took to the database of the session.
    fn paid(&mut self, _: &mut Session) {}

    /// How many numbers the vectors of a model have.
    fn dimensions(&mut self, model: &str) -> SqlResult<usize>;
    /// The vector of a text.
    fn embed(&mut self, model: &str, text: &str, what_for: Use) -> SqlResult<Vec<f32>>;
    /// How well a text answers a query: more is better.
    fn rerank(&mut self, model: &str, query: &str, text: &str) -> SqlResult<f64>;
}

/// The models of the session, in its slot.
#[derive(Clone, Default)]
pub struct SessionModels(pub Option<Rc<RefCell<dyn Models>>>);

/// The operator with the vectors of an index.
const VECTOR_SEARCH: &str = "vectorSearch";
/// What the name of the field with the vectors of a column has before that of the column.
const VECTOR_OF: &str = "$vector$";

/// The field with the vectors of a column.
pub fn vector_field(column: &str) -> String {
    format!("{VECTOR_OF}{column}")
}

/// The vector of a text, when it is its turn.
fn embedded(s: &mut Session, model: &str, text: &str, what_for: Use) -> SqlResult<Vec<f32>> {
    let models = models(s)?;
    models.borrow_mut().turn(s)?;
    let vector = models.borrow_mut().embed(model, text, what_for)?;
    models.borrow_mut().paid(s);
    Ok(vector)
}

fn models(s: &mut Session) -> SqlResult<Rc<RefCell<dyn Models>>> {
    s.slot::<SessionModels>().0.clone().ok_or_else(|| {
        SqlError::new(states::FEATURE_NOT_SUPPORTED, "this server has no embedding models")
    })
}

/// How many numbers the vectors of a model have.
pub fn dimensions(s: &mut Session, model: &str) -> SqlResult<usize> {
    models(s)?.borrow_mut().dimensions(model)
}

/// The vector of a text as a value of the search.
pub fn vector(s: &mut Session, model: &str, text: &str, what_for: Use) -> SqlResult<Value> {
    let vector = embedded(s, model, text, what_for)?;
    Ok(Value::Array(vector.into_iter().map(|v| Value::Double(f64::from(v))).collect()))
}

/// A query with the vectors of its texts in the place of them. The fields it names are columns with vectors, and `column`
/// is the one of those without a field.
pub fn with_vectors(
    s: &mut Session,
    query: &Document,
    column: &str,
    model: Option<&str>,
) -> SqlResult<Document> {
    let mut out = Document::new();
    for (name, options) in query.iter() {
        let options = match options {
            Value::Document(options) if name == VECTOR_SEARCH && options.get("query").is_some() => {
                let model = model.ok_or_else(|| {
                    wrong("the search index has no vectors")
                        .hint("Create it with the option \"model\".")
                })?;
                Value::Document(nearest(s, options, column, model)?)
            }
            Value::Document(options) if name == "compound" => {
                let mut parts = Document::new();
                for (part, value) in options.iter() {
                    let value = match value {
                        Value::Array(some) if PARTS.contains(&part) => {
                            let mut each = Vec::with_capacity(some.len());
                            for one in some {
                                each.push(within(s, one, column, model)?);
                            }
                            Value::Array(each)
                        }
                        one if PARTS.contains(&part) => within(s, one, column, model)?,
                        other => other.clone(),
                    };
                    parts.push(part, value);
                }
                Value::Document(parts)
            }
            other => other.clone(),
        };
        out.push(name, options);
    }
    Ok(out)
}

fn within(s: &mut Session, value: &Value, column: &str, model: Option<&str>) -> SqlResult<Value> {
    match value {
        Value::Document(query) => with_vectors(s, query, column, model).map(Value::Document),
        other => Ok(other.clone()),
    }
}

fn nearest(s: &mut Session, options: &Document, column: &str, model: &str) -> SqlResult<Document> {
    let Some(Value::String(text)) = options.get("query") else {
        return Err(wrong("the text of a search by meaning is not a string"));
    };
    let vector = vector(s, model, text, Use::Query)?;
    let column = match options.get("path") {
        Some(Value::String(path)) => path,
        _ => column,
    };
    let mut out = Document::new().with("path", vector_field(column)).with("queryVector", vector);
    for (name, value) in options.iter().filter(|(name, _)| !["path", "query"].contains(name)) {
        out.push(name, value.clone());
    }
    Ok(out)
}

/// `tesela_embed(model, input, for_query)`
pub fn embed(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let what_for = if c.arg(2)?.as_bool()? { Use::Query } else { Use::Document };
    let vector = embedded(s, c.arg_str(0)?, c.arg_str(1)?, what_for)?;
    let layout = s.type_info(FLOAT4OID)?.layout;
    let values = vector.into_iter().map(|v| Some(v.into())).collect();
    Array::vector(FLOAT4OID, values).to_datum(layout).map(Some)
}

/// `tesela_rerank(model, query, document)`
pub fn rerank(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let score = models(s)?.borrow_mut().rerank(c.arg_str(0)?, c.arg_str(1)?, c.arg_str(2)?)?;
    Ok(Some(score.into()))
}
