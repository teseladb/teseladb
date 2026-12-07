//! `chunking` in an `autoEmbed` field (026 FR-017, FR-022, FR-030, `contracts/chunking.md`): its
//! strategy, `maxTokens`, `overlapTokens` and, with `structure`, `format`, read with the shape errors
//! of the other options, then checked against the model's maximum length with the chunker's
//! defaults and limits. The stored definition pins the chunker version ([`pin_chunker_version`]),
//! so that a later binary cuts an index's texts as the one that created it.

use teseladb_bson::{Document, Value};
use teseladb_embed::chunk::{
    CHUNKER_VERSION, ChunkingSpec, FORMAT_HTML, FORMAT_MARKDOWN, Format, STRATEGY_ARRAY,
    STRATEGY_FIXED, STRATEGY_SENTENCE, STRATEGY_STRUCTURE, Strategy,
};

use super::auto_embed::TYPE_AUTO_EMBED;
use super::fields::int32;
use super::{DefinitionError, int_of, join, one_of, unrecognized};

/// The option of an `autoEmbed` field that holds its `chunking`.
pub(crate) const CHUNKING: &str = "chunking";
const STRATEGY: &str = "strategy";
const MAX_TOKENS: &str = "maxTokens";
const OVERLAP_TOKENS: &str = "overlapTokens";
const FORMAT: &str = "format";
const VERSION: &str = "version";
const OPTIONS: [&str; 5] = [STRATEGY, MAX_TOKENS, OVERLAP_TOKENS, FORMAT, VERSION];
const STRATEGIES: [&str; 4] =
    [STRATEGY_FIXED, STRATEGY_SENTENCE, STRATEGY_STRUCTURE, STRATEGY_ARRAY];
const FORMATS: [&str; 2] = [FORMAT_MARKDOWN, FORMAT_HTML];
/// The chunker versions this binary runs.
const VERSIONS: [u32; 1] = [CHUNKER_VERSION];

/// The `chunking` of an automatic embedding field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chunking {
    /// How the text is cut.
    pub strategy: Strategy,
    /// `maxTokens`, as given or, once checked, with its default.
    pub max_tokens: Option<i64>,
    /// `overlapTokens`, as given or, once checked, with its default.
    pub overlap_tokens: Option<i64>,
    /// `format`, as given or, once checked, with its default under `structure`.
    pub format: Option<Format>,
    /// The chunker version the stored definition pins; once checked, this node's when the
    /// definition names none.
    pub version: Option<u32>,
}

impl Chunking {
    /// The `chunking` of field `d` at `at`, if it has one.
    pub(crate) fn parse(d: &Document, at: &str) -> Result<Option<Chunking>, DefinitionError> {
        // `chunking` is TeselaDB's own option: its shape errors are `BadValue` (`contracts/embed-index.md`).
        Self::read(d, &join(at, CHUNKING)).map_err(DefinitionError::of_extension)
    }

    /// The `chunking` of field `d`, whose path is `at`, with the shape errors of the other options.
    fn read(d: &Document, at: &str) -> Result<Option<Chunking>, DefinitionError> {
        let at = at.to_owned();
        let c = match d.get(CHUNKING) {
            None => return Ok(None),
            Some(Value::Document(c)) => c,
            Some(_) => return Err(DefinitionError::shape(&at, "must be a document")),
        };
        if let Some((k, _)) = c.iter().find(|(k, _)| !OPTIONS.contains(k)) {
            return Err(unrecognized(&at, k));
        }
        let strategy = one_of(c, &at, STRATEGY, &STRATEGIES)?
            .and_then(Strategy::parse)
            .ok_or_else(|| DefinitionError::shape(&join(&at, STRATEGY), "is required"))?;
        let format = one_of(c, &at, FORMAT, &FORMATS)?.and_then(Format::parse);
        // A version outside u32 is no version any node runs: the check refuses it as one.
        let version = int_of(c, &at, VERSION)?.map(|v| u32::try_from(v).unwrap_or(u32::MAX));
        Ok(Some(Chunking {
            strategy,
            max_tokens: int_of(c, &at, MAX_TOKENS)?,
            overlap_tokens: int_of(c, &at, OVERLAP_TOKENS)?,
            format,
            version,
        }))
    }

    /// The `chunking` of the field at `source` checked for a model of `model_max` tokens (`None`
    /// for a model without a maximum length of its own), with its defaults and this node's
    /// chunker version when it names none.
    pub(crate) fn resolve(
        &self,
        source: &str,
        model_max: Option<usize>,
    ) -> Result<Chunking, DefinitionError> {
        let refuse =
            |what: String| DefinitionError::Invalid(format!("chunking of {source}: {what}"));
        let version = self.version.unwrap_or(CHUNKER_VERSION);
        if !VERSIONS.contains(&version) {
            let runs: Vec<String> = VERSIONS.iter().map(u32::to_string).collect();
            return Err(refuse(format!(
                "chunker version {version} is not one this node runs; it runs [{}]",
                runs.join(", ")
            )));
        }
        let spec = ChunkingSpec {
            strategy: self.strategy,
            max_tokens: self.max_tokens,
            overlap_tokens: self.overlap_tokens,
            format: self.format,
        };
        let config = spec.resolve(model_max).map_err(|e| refuse(e.to_string()))?;
        let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        Ok(Chunking {
            strategy: config.strategy,
            max_tokens: Some(count(config.max_tokens)),
            overlap_tokens: Some(count(config.overlap_tokens)),
            format: (config.strategy == Strategy::Structure).then_some(config.format),
            version: Some(version),
        })
    }

    /// The `chunking` as the definition shows it.
    pub(crate) fn normalized(&self) -> Document {
        let mut d = Document::new().with(STRATEGY, self.strategy.as_str());
        if let Some(n) = self.max_tokens {
            d.push(MAX_TOKENS, int32(n));
        }
        if let Some(n) = self.overlap_tokens {
            d.push(OVERLAP_TOKENS, int32(n));
        }
        if let Some(f) = self.format {
            d.push(FORMAT, f.as_str());
        }
        if let Some(v) = self.version {
            d.push(VERSION, int32(i64::from(v)));
        }
        d
    }
}

/// `def` with this node's chunker version pinned in each `chunking` of an `autoEmbed` field that
/// names none (026 FR-017): the definition the catalog stores, read back by a later binary.
#[must_use]
pub fn pin_chunker_version(def: &Document) -> Document {
    let auto_embed = matches!(def.get("type"), Some(Value::String(t)) if t == TYPE_AUTO_EMBED);
    let mut out = Document::new();
    for (k, v) in def.iter() {
        let v = match v {
            Value::Document(c) if auto_embed && k == CHUNKING && c.get(VERSION).is_none() => {
                let version = int32(i64::from(CHUNKER_VERSION));
                Value::Document(c.clone().with(VERSION, version))
            }
            other => pinned_value(other),
        };
        out.push(k, v);
    }
    out
}

fn pinned_value(v: &Value) -> Value {
    match v {
        Value::Document(d) => Value::Document(pin_chunker_version(d)),
        Value::Array(items) => Value::Array(items.iter().map(pinned_value).collect()),
        other => other.clone(),
    }
}
