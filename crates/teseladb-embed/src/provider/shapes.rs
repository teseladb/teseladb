//! The two forms of a provider's API and the body of an embeddings request (`contracts/provider.md`, «Formas de la
//! API»).
//!
//! Both forms take `POST <endpoint>/v1/embeddings` with the texts and the model and answer a vector per text with its
//! index and the tokens used. The form with a mode also takes the mode (`input_type`), whether the provider may cut a
//! text that is too long (`truncation`: yes when indexing, no in a query, as the reference sends it, `research.md`
//! R8), the dimensions and the type of the output; the plain form takes the dimensions only when they are not the
//! model's own. Both ask for the vectors in base64, so as not to depend on the provider's default; the client reads a
//! list of numbers too.

use teseladb_json::{Object, Value};

/// The path of the embeddings, after the endpoint's own path.
pub const EMBEDDINGS_PATH: &str = "/v1/embeddings";
/// The type of the body of a request.
pub const CONTENT_TYPE: &str = "application/json";

/// The field of the texts.
pub const FIELD_INPUT: &str = "input";
/// The field of the model.
pub const FIELD_MODEL: &str = "model";
/// The field of the mode, in the form with a mode.
pub const FIELD_INPUT_TYPE: &str = "input_type";
/// Whether the provider may cut a text that is too long, in the form with a mode.
pub const FIELD_TRUNCATION: &str = "truncation";
/// The dimensions, in the form with a mode.
pub const FIELD_OUTPUT_DIMENSION: &str = "output_dimension";
/// The type of each value of the output, in the form with a mode.
pub const FIELD_OUTPUT_DTYPE: &str = "output_dtype";
/// The dimensions, in the plain form.
pub const FIELD_DIMENSIONS: &str = "dimensions";
/// How the vectors come back.
pub const FIELD_ENCODING_FORMAT: &str = "encoding_format";

/// `input_type` of a query.
pub const INPUT_TYPE_QUERY: &str = "query";
/// `input_type` of a document.
pub const INPUT_TYPE_DOCUMENT: &str = "document";
/// `output_dtype`: 32-bit floating point numbers.
pub const OUTPUT_DTYPE_FLOAT: &str = "float";
/// `encoding_format`: the little-endian bytes of the numbers, in base64.
pub const ENCODING_BASE64: &str = "base64";

/// The form of a provider's API: the server maps the configuration's `api` to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiShape {
    /// Embeds with a mode (`query` or `document`), a truncation flag and the type of the output.
    WithMode,
    /// Embeds the texts with the model and, when asked, the dimensions.
    Plain,
}

/// What a text is embedded for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The text of a query, of `embed()`, of `POST /v1/embeddings` or of a rerank.
    Query,
    /// The text of a document the index embeds.
    Document,
}

/// Which of the provider's keys a request takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyChoice {
    /// `indexingKey`.
    Indexing,
    /// `queryKey`.
    Query,
}

impl Mode {
    /// The value of `input_type`.
    #[must_use]
    pub fn input_type(self) -> &'static str {
        match self {
            Mode::Query => INPUT_TYPE_QUERY,
            Mode::Document => INPUT_TYPE_DOCUMENT,
        }
    }

    /// Whether the provider may cut a text that is too long: when indexing; a query is refused instead.
    #[must_use]
    pub fn truncation(self) -> bool {
        match self {
            Mode::Query => false,
            Mode::Document => true,
        }
    }

    /// The key its requests take.
    #[must_use]
    pub fn key(self) -> KeyChoice {
        match self {
            Mode::Query => KeyChoice::Query,
            Mode::Document => KeyChoice::Indexing,
        }
    }
}

/// The path of the embeddings under an endpoint whose own path is `base_path` (empty or starting with `/`).
#[must_use]
pub fn embeddings_path(base_path: &str) -> String {
    format!("{}{EMBEDDINGS_PATH}", base_path.trim_end_matches('/'))
}

/// What a request names besides its texts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodySpec<'a> {
    /// The form of the API.
    pub shape: ApiShape,
    /// The provider's name of the model.
    pub model: &'a str,
    /// The dimensions the index takes.
    pub dimensions: u32,
    /// The model's own dimensions.
    pub model_dimensions: u32,
    /// What the texts are embedded for.
    pub mode: Mode,
}

/// The JSON body of a request that embeds `texts`.
#[must_use]
pub fn request_body(spec: &BodySpec<'_>, texts: &[&str]) -> String {
    let mut o = Object::new();
    let input: Vec<Value> = texts.iter().map(|t| Value::String((*t).to_owned())).collect();
    o.insert(FIELD_INPUT, Value::Array(input));
    o.insert(FIELD_MODEL, Value::String(spec.model.to_owned()));
    match spec.shape {
        ApiShape::WithMode => {
            o.insert(FIELD_INPUT_TYPE, Value::String(spec.mode.input_type().to_owned()));
            o.insert(FIELD_TRUNCATION, Value::Bool(spec.mode.truncation()));
            o.insert(FIELD_OUTPUT_DIMENSION, number(spec.dimensions));
            o.insert(FIELD_OUTPUT_DTYPE, Value::String(OUTPUT_DTYPE_FLOAT.to_owned()));
        }
        ApiShape::Plain => {
            if spec.dimensions != spec.model_dimensions {
                o.insert(FIELD_DIMENSIONS, number(spec.dimensions));
            }
        }
    }
    o.insert(FIELD_ENCODING_FORMAT, Value::String(ENCODING_BASE64.to_owned()));
    // A body of strings, a boolean and integers always writes.
    teseladb_json::to_string(&Value::Object(o)).unwrap_or_default()
}

fn number(n: u32) -> Value {
    Value::Number(teseladb_json::Number::Int(i64::from(n)))
}
