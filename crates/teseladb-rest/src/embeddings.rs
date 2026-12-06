//! `POST /v1/embeddings` (026 FR-099, `contracts/rest-embeddings.md`): the vectors of the texts of a body with a model
//! of the catalog. The route reads and checks the body, asks the node for the vectors
//! ([`crate::api::Executor::embeddings`], which authorizes the caller, holds the tenant's limits, embeds and leaves the
//! audit line) and answers in the shape of the contract, or with the problem of the contract's status.

use teseladb_bson::{Document, Value};
use teseladb_http::server::Response;
use teseladb_wire::error::{
    BAD_VALUE, CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_NOT_FOUND,
    EMBEDDING_MODEL_NOT_READY, EMBEDDING_PROVIDER_UNAVAILABLE, EMBEDDING_QUOTA_EXCEEDED,
};

use crate::api::{Executor, error_response, http_error, json};
use crate::media::Format;
use crate::problem::{PROBLEM_JSON, problem};

/// The texts a request embeds at most.
pub const MAX_TEXTS: usize = 256;
/// The bytes of all the texts of a request at most.
pub const MAX_INPUT_BYTES: usize = 1 << 20;
/// The seconds `Retry-After` gives a request past the tenant's `embedTokensPerSecond`.
pub const RETRY_AFTER_SECONDS: u64 = 1;

/// `input_type` of a query.
pub const QUERY: &str = "query";
/// `input_type` of a document, the default.
pub const DOCUMENT: &str = "document";
/// `encoding_format` of numbers, the default.
pub const FLOAT: &str = "float";
/// `encoding_format` of the little-endian bytes of the floats in base64.
pub const BASE64: &str = "base64";

/// The mode the texts are embedded in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputType {
    /// As the text of a search.
    Query,
    /// As the text of a stored document.
    Document,
}

/// How the answer writes each vector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    /// An array of numbers.
    Float,
    /// The little-endian bytes of its floats, in base64.
    Base64,
}

/// What the node is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingsAsk {
    /// The model's name.
    pub model: String,
    /// The texts, in their order.
    pub texts: Vec<String>,
    /// Their mode.
    pub input_type: InputType,
    /// The dimensions of the vectors; `None`: the model's own.
    pub dimensions: Option<usize>,
}

/// What the node gives back.
#[derive(Clone, Debug, PartialEq)]
pub struct Embedded {
    /// One vector per text, in their order.
    pub vectors: Vec<Vec<f32>>,
    /// The tokens of the texts, which the tenant's `embedTokensPerSecond` counted.
    pub tokens: u64,
}

fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::new(BAD_VALUE, msg)
}

/// Why the route refuses a body itself.
enum Refused {
    /// A field the contract does not take: 400 with the reason.
    Bad(CommandError),
    /// Past the texts or the bytes of a request: 413.
    TooLarge,
}

/// The texts of `input`: one text or a list of them, at least one.
fn texts(input: Option<&Value>) -> Result<Vec<String>, Refused> {
    let texts = match input {
        Some(Value::String(t)) => vec![t.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| match v {
                Value::String(t) => Ok(t.clone()),
                _ => Err(Refused::Bad(bad("input must be a text or a list of texts"))),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(Refused::Bad(bad("input must be a text or a list of texts"))),
        None => return Err(Refused::Bad(bad("input is required"))),
    };
    if texts.is_empty() {
        return Err(Refused::Bad(bad("input holds no text")));
    }
    if texts.len() > MAX_TEXTS || texts.iter().map(String::len).sum::<usize>() > MAX_INPUT_BYTES {
        return Err(Refused::TooLarge);
    }
    Ok(texts)
}

/// The dimensions of `v`: a whole number of one or more.
fn dimensions(v: Option<&Value>) -> Result<Option<usize>, Refused> {
    let n = match v {
        None => return Ok(None),
        Some(Value::Int32(n)) => i64::from(*n),
        Some(Value::Int64(n)) => *n,
        Some(Value::Double(x)) if x.fract() == 0.0 && x.is_finite() => *x as i64,
        Some(_) => return Err(Refused::Bad(bad("dimensions must be a whole number"))),
    };
    match usize::try_from(n) {
        Ok(n) if n > 0 => Ok(Some(n)),
        _ => Err(Refused::Bad(bad("dimensions must be one or more"))),
    }
}

/// The ask and the encoding of `body`.
fn parse(body: &Document) -> Result<(EmbeddingsAsk, Encoding), Refused> {
    let model = match body.get("model") {
        Some(Value::String(m)) if !m.is_empty() => m.clone(),
        Some(_) => return Err(Refused::Bad(bad("model must be the name of a model"))),
        None => return Err(Refused::Bad(bad("model is required"))),
    };
    let input_type = match body.get("input_type") {
        None => InputType::Document,
        Some(Value::String(t)) if t == DOCUMENT => InputType::Document,
        Some(Value::String(t)) if t == QUERY => InputType::Query,
        Some(_) => {
            return Err(Refused::Bad(bad(format!("input_type must be {QUERY} or {DOCUMENT}"))));
        }
    };
    let encoding = match body.get("encoding_format") {
        None => Encoding::Float,
        Some(Value::String(e)) if e == FLOAT => Encoding::Float,
        Some(Value::String(e)) if e == BASE64 => Encoding::Base64,
        Some(_) => {
            return Err(Refused::Bad(bad(format!("encoding_format must be {FLOAT} or {BASE64}"))));
        }
    };
    let dimensions = dimensions(body.get("dimensions"))?;
    let texts = texts(body.get("input"))?;
    Ok((EmbeddingsAsk { model, texts, input_type, dimensions }, encoding))
}

/// The contract's status of an error of the node.
fn status_of(e: &CommandError) -> u16 {
    let is = |c: teseladb_wire::error::Code| c.code == e.code.code;
    if is(EMBEDDING_MODEL_NOT_FOUND) || is(EMBEDDING_MODEL_NOT_READY) {
        404
    } else if is(EMBEDDING_QUOTA_EXCEEDED) {
        429
    } else if is(EMBEDDING_PROVIDER_UNAVAILABLE) || is(EMBEDDING_INFERENCE_UNAVAILABLE) {
        503
    } else {
        crate::problem::status(e)
    }
}

/// The problem of an error of the node, with `Retry-After` past the tenant's tokens.
fn node_error(e: &CommandError) -> Response {
    let status = status_of(e);
    let (_, mut d) = problem(e);
    d.insert("status", i32::from(status));
    let mut r = json(status, &d);
    for (k, v) in &mut r.headers {
        if k == "Content-Type" {
            PROBLEM_JSON.clone_into(v);
        }
    }
    if status == 429 {
        r.headers.push(("Retry-After".to_owned(), RETRY_AFTER_SECONDS.to_string()));
    }
    r
}

/// One vector as the answer writes it.
fn written(vector: &[f32], encoding: Encoding) -> Value {
    match encoding {
        Encoding::Float => {
            Value::Array(vector.iter().map(|x| Value::Double(f64::from(*x))).collect())
        }
        Encoding::Base64 => {
            let bytes: Vec<u8> = vector.iter().flat_map(|x| x.to_le_bytes()).collect();
            Value::from(teseladb_bson::extjson::base64::encode(&bytes))
        }
    }
}

/// The answer of the contract for `model` and what the node gave.
fn answer(model: &str, embedded: &Embedded, encoding: Encoding) -> Document {
    let data = embedded
        .vectors
        .iter()
        .enumerate()
        .map(|(i, v)| {
            Value::Document(
                Document::new()
                    .with("object", "embedding")
                    .with("index", i32::try_from(i).unwrap_or(i32::MAX))
                    .with("embedding", written(v, encoding)),
            )
        })
        .collect::<Vec<_>>();
    let tokens = i32::try_from(embedded.tokens).unwrap_or(i32::MAX);
    Document::new()
        .with("object", "list")
        .with("model", model)
        .with("data", Value::Array(data))
        .with("usage", Document::new().with("prompt_tokens", tokens).with("total_tokens", tokens))
}

/// `POST /v1/embeddings` of `body` (`format` is the one `Accept` asks for; the answer is JSON unless it asks for
/// BSON).
pub fn handle<E: Executor + ?Sized>(body: &Document, exec: &mut E, format: Format) -> Response {
    let (ask, encoding) = match parse(body) {
        Ok(p) => p,
        Err(Refused::Bad(e)) => return error_response(&e, format),
        Err(Refused::TooLarge) => return http_error(413),
    };
    let embedded = match exec.embeddings(&ask) {
        Ok(e) => e,
        Err(e) => return node_error(&e),
    };
    if embedded.vectors.len() != ask.texts.len() {
        let e = CommandError::new(
            teseladb_wire::error::INTERNAL_ERROR,
            "the node gave another number of vectors than texts",
        );
        return node_error(&e);
    }
    json(200, &answer(&ask.model, &embedded, encoding))
}
