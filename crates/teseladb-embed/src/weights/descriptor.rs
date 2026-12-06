//! The descriptor of a model file: the fields of the catalog entry (`data-model.md` §1) except `source`, `state` and
//! `pinnedBy`, in a fixed order.
//!
//! A text is a u32 length and its UTF-8 bytes; an enumeration is its u8 code; `normalize` is one byte, 0 or 1. The
//! executor is a text, so that a file with an executor the node lacks is rejected with its name. `architecture` is a
//! u16 count of parameters, each a key (text), a tag (u8: 0 an unsigned integer as u64, 1 a text, 2 a float32 as the
//! u32 of its bits) and the value. The order of the fields: name, version (u32), level, kind, executor, architecture,
//! dimensions (u32), Matryoshka dimensions (u16 count of u32), tokenizer, tokenizer version (u32), maximum length
//! (u32), pooling, normalize, query prefix, document prefix, license and origin.

use super::format::{Cursor, MAX_DIMENSIONS, MAX_GRAPH_VOCABULARY};
use super::model_file::ModelFileError;

/// Longest text of the descriptor, in bytes.
pub const MAX_TEXT_LEN: usize = 16 * 1024;
/// Most parameters in `architecture`.
pub const MAX_PARAMETERS: usize = 32;
/// Most Matryoshka dimensions.
pub const MAX_MATRYOSHKA: usize = 64;

pub(crate) const TAG_UINT: u8 = 0;
pub(crate) const TAG_TEXT: u8 = 1;
pub(crate) const TAG_FLOAT: u8 = 2;

macro_rules! coded_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $code:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vdoc])* $variant),+
        }

        impl $name {
            /// Every value, in the order of its code.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// Code of the value in the descriptor.
            #[must_use]
            pub const fn code(self) -> u8 {
                match self {
                    $($name::$variant => $code),+
                }
            }

            /// The value of a code, if there is one.
            #[must_use]
            pub fn from_code(code: u8) -> Option<$name> {
                $name::ALL.iter().copied().find(|v| v.code() == code)
            }
        }
    };
}

coded_enum! {
    /// Level of a model: which code computes its vectors. A model of level 3 has no file.
    Level {
        /// The static model: a sum of rows.
        Static = 1,
        /// The in-process encoder.
        Encoder = 2,
    }
}

coded_enum! {
    /// What a model produces.
    Kind {
        /// A dense vector per text.
        Embedding = 0,
        /// A score per pair of query and text.
        CrossEncoder = 1,
        /// A weight per term.
        Sparse = 2,
    }
}

coded_enum! {
    /// How the vectors of the tokens become the vector of the text.
    Pooling {
        /// The graph already gives one vector per text.
        None = 0,
        /// Mean over the tokens that are not padding.
        Mean = 1,
        /// The first token.
        First = 2,
        /// The last token that is not padding.
        Last = 3,
    }
}

coded_enum! {
    /// Algorithm of the tokenizer.
    TokenizerKind {
        /// WordPiece.
        WordPiece = 0,
        /// Byte-pair encoding.
        Bpe = 1,
        /// Unigram.
        Unigram = 2,
    }
}

/// Value of a parameter of `architecture`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParamValue<'a> {
    /// Unsigned integer.
    UInt(u64),
    /// Text.
    Text(&'a str),
    /// float32.
    Float(f32),
}

impl<'a> ParamValue<'a> {
    /// The integer, if it is one.
    #[must_use]
    pub fn as_uint(self) -> Option<u64> {
        match self {
            ParamValue::UInt(v) => Some(v),
            _ => None,
        }
    }

    /// The text, if it is one.
    #[must_use]
    pub fn as_text(self) -> Option<&'a str> {
        match self {
            ParamValue::Text(v) => Some(v),
            _ => None,
        }
    }

    /// The float, if it is one.
    #[must_use]
    pub fn as_f32(self) -> Option<f32> {
        match self {
            ParamValue::Float(v) => Some(v),
            _ => None,
        }
    }
}

/// A parameter the executor reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parameter<'a> {
    /// Its name.
    pub key: &'a str,
    /// Its value.
    pub value: ParamValue<'a>,
}

/// The descriptor of a model file. Its texts are borrowed from the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Descriptor<'a> {
    /// Name in the catalog.
    pub name: &'a str,
    /// Version, which goes up when the weights or the tokenizer change.
    pub version: u32,
    /// Level.
    pub level: Level,
    /// What it produces.
    pub kind: Kind,
    /// Name of the executor that runs the file.
    pub executor: &'a str,
    /// Parameters the executor reads, in the order of the file.
    pub architecture: Vec<Parameter<'a>>,
    /// Dimensions of the output.
    pub dimensions: u32,
    /// Matryoshka dimensions, increasing; empty if the model has none.
    pub matryoshka_dimensions: Vec<u32>,
    /// Algorithm of the tokenizer.
    pub tokenizer: TokenizerKind,
    /// Version of the implementation of the tokenizer.
    pub tokenizer_version: u32,
    /// Maximum length in tokens.
    pub max_tokens: u32,
    /// Pooling.
    pub pooling: Pooling,
    /// Whether the output is normalized.
    pub normalize: bool,
    /// Prefix of a query; empty if the model is symmetric.
    pub query_prefix: &'a str,
    /// Prefix of a document; empty if the model is symmetric.
    pub document_prefix: &'a str,
    /// License.
    pub license: &'a str,
    /// Origin with its revision.
    pub origin: &'a str,
}

impl<'a> Descriptor<'a> {
    /// Value of a parameter of `architecture`.
    #[must_use]
    pub fn parameter(&self, key: &str) -> Option<ParamValue<'a>> {
        self.architecture.iter().find(|p| p.key == key).map(|p| p.value)
    }

    /// Reads a descriptor that takes the whole of `bytes`.
    pub(crate) fn decode(bytes: &'a [u8]) -> Result<Descriptor<'a>, ModelFileError> {
        let mut c = Cursor::new(bytes);
        let name = text(&mut c)?;
        if name.is_empty() {
            return Err(ModelFileError::EmptyModelName);
        }
        let version = num(c.u32())?;
        let level =
            num(c.u8()).and_then(|v| Level::from_code(v).ok_or(ModelFileError::InvalidLevel(v)))?;
        let kind =
            num(c.u8()).and_then(|v| Kind::from_code(v).ok_or(ModelFileError::InvalidKind(v)))?;
        let executor = text(&mut c)?;
        let architecture = parameters(&mut c)?;
        let dimensions = num(c.u32())?;
        if dimensions == 0 || dimensions > dimension_limit(kind) {
            return Err(ModelFileError::DimensionsOutOfRange(dimensions));
        }
        let matryoshka_dimensions = matryoshka(&mut c, dimensions)?;
        let tokenizer = num(c.u8())
            .and_then(|v| TokenizerKind::from_code(v).ok_or(ModelFileError::InvalidTokenizer(v)))?;
        let tokenizer_version = num(c.u32())?;
        let max_tokens = num(c.u32())?;
        if max_tokens == 0 {
            return Err(ModelFileError::MaxTokensOutOfRange(max_tokens));
        }
        let pooling = num(c.u8())
            .and_then(|v| Pooling::from_code(v).ok_or(ModelFileError::InvalidPooling(v)))?;
        let normalize = match num(c.u8())? {
            0 => false,
            1 => true,
            other => return Err(ModelFileError::InvalidFlag(other)),
        };
        let query_prefix = text(&mut c)?;
        let document_prefix = text(&mut c)?;
        let license = text(&mut c)?;
        let origin = text(&mut c)?;
        if c.remaining() != 0 {
            return Err(ModelFileError::DescriptorTrailing);
        }
        Ok(Descriptor {
            name,
            version,
            level,
            kind,
            executor,
            architecture,
            dimensions,
            matryoshka_dimensions,
            tokenizer,
            tokenizer_version,
            max_tokens,
            pooling,
            normalize,
            query_prefix,
            document_prefix,
            license,
            origin,
        })
    }
}

/// The most dimensions a model of `kind` may have: the vocabulary limit for a sparse model, whose dimensions are its
/// vocabulary, and the dimension limit for a dense one (`data-model.md` §1).
#[must_use]
pub const fn dimension_limit(kind: Kind) -> u32 {
    match kind {
        Kind::Sparse => MAX_GRAPH_VOCABULARY,
        Kind::Embedding | Kind::CrossEncoder => MAX_DIMENSIONS,
    }
}

fn num<T>(v: Option<T>) -> Result<T, ModelFileError> {
    v.ok_or(ModelFileError::DescriptorTruncated)
}

fn text<'a>(c: &mut Cursor<'a>) -> Result<&'a str, ModelFileError> {
    let len = usize::try_from(num(c.u32())?).map_err(|_| ModelFileError::TextTooLong)?;
    if len > MAX_TEXT_LEN {
        return Err(ModelFileError::TextTooLong);
    }
    let bytes = num(c.take(len))?;
    std::str::from_utf8(bytes).map_err(|_| ModelFileError::InvalidUtf8)
}

fn parameters<'a>(c: &mut Cursor<'a>) -> Result<Vec<Parameter<'a>>, ModelFileError> {
    let count = usize::from(num(c.u16())?);
    if count > MAX_PARAMETERS {
        return Err(ModelFileError::TooManyParameters(count));
    }
    let mut out: Vec<Parameter<'a>> = Vec::with_capacity(count);
    for _ in 0..count {
        let key = text(c)?;
        if key.is_empty() {
            return Err(ModelFileError::EmptyParameterKey);
        }
        if out.iter().any(|p| p.key == key) {
            return Err(ModelFileError::DuplicateParameter(key.to_owned()));
        }
        let value = match num(c.u8())? {
            TAG_UINT => ParamValue::UInt(num(c.u64())?),
            TAG_TEXT => ParamValue::Text(text(c)?),
            TAG_FLOAT => ParamValue::Float(f32::from_bits(num(c.u32())?)),
            other => return Err(ModelFileError::InvalidParameterTag(other)),
        };
        out.push(Parameter { key, value });
    }
    Ok(out)
}

fn matryoshka(c: &mut Cursor<'_>, dimensions: u32) -> Result<Vec<u32>, ModelFileError> {
    let count = usize::from(num(c.u16())?);
    if count > MAX_MATRYOSHKA {
        return Err(ModelFileError::InvalidMatryoshka);
    }
    let mut out: Vec<u32> = Vec::with_capacity(count);
    for _ in 0..count {
        let d = num(c.u32())?;
        let increasing = out.last().is_none_or(|&prev| d > prev);
        if d == 0 || d > dimensions || !increasing {
            return Err(ModelFileError::InvalidMatryoshka);
        }
        out.push(d);
    }
    Ok(out)
}
