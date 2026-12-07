//! The definition of a `vectorSearch` index: its `fields`, vectors and filters (011 FR-005),
//! with the errors measured on the reference search server 1.70.6.

use teseladb_bson::{Document, Value};

use super::auto_embed::{
    AutoEmbedField, AutoEmbedForm, EmbedContext, TYPE_AUTO_EMBED, TYPE_TEXT, resolve_vector_fields,
};
use super::chunking::CHUNKING;
use super::fields::{MAX_DIMENSIONS, SIMILARITIES, int32};
use super::graph::{GraphOptions, HNSW_OPTIONS, INDEXING_METHOD, OVERSAMPLING, RESCORE};
use super::{DefinitionError, StoredSource, int_of, join, one_of, string_of, unrecognized};

/// The option of what the index keeps of each document (026 FR-076).
pub const STORED_SOURCE: &str = "storedSource";
/// The option naming the array of embedded documents of nested vectors (026 FR-073).
pub const NESTED_ROOT: &str = "nestedRoot";

/// The field types of a `vectorSearch` index, in the reference search server's order.
pub const VECTOR_FIELD_TYPES: [&str; 5] =
    [TYPE_AUTO_EMBED, "embeddedDocuments", "filter", TYPE_TEXT, "vector"];
/// The quantization of a `vector` field that keeps the whole vectors.
const QUANTIZATION_NONE: &str = "none";
const QUANTIZATIONS: [&str; 3] = ["binary", QUANTIZATION_NONE, "scalar"];

/// A field of a `vectorSearch` index.
#[derive(Clone, Debug, PartialEq)]
pub enum VectorField {
    /// Vectors at `path`.
    Vector {
        /// Path.
        path: String,
        /// Number of dimensions.
        dimensions: i64,
        /// `cosine`, `dotProduct` or `euclidean`.
        similarity: String,
        /// Quantization, as given.
        quantization: Option<String>,
        /// `indexingMethod` and `hnswOptions` (026 FR-074, FR-077).
        graph: GraphOptions,
    },
    /// A field the pre-filter may use.
    Filter {
        /// Path.
        path: String,
    },
    /// Vectors of the text at a path, embedded by the index's model (`autoEmbed`, or its earlier
    /// form `text`).
    AutoEmbed(AutoEmbedField),
    /// A type the reference search server accepts and this engine keeps as given
    /// (`embeddedDocuments`).
    Other(Document),
}

/// The definition of a `vectorSearch` index.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorDefinition {
    /// Fields, in the order given.
    pub fields: Vec<VectorField>,
    /// `nestedRoot`: the path of the array of embedded documents whose elements are each a vector
    /// of their document (026 FR-073).
    pub nested_root: Option<String>,
    /// What the index keeps of each document for `returnStoredSource` (026 FR-076).
    pub stored_source: StoredSource,
}

impl VectorDefinition {
    /// Reads and checks a `vectorSearch` definition without an embedding service: its automatic
    /// embedding fields are refused as the reference search server refuses them without one.
    pub fn parse(def: &Document) -> Result<VectorDefinition, DefinitionError> {
        VectorDefinition::parse_with(def, &EmbedContext::NONE)
    }

    /// Reads and checks a `vectorSearch` definition, its automatic embedding fields against the
    /// catalog and the encrypted paths of `ctx` (026 FR-029, FR-030).
    pub fn parse_with(
        def: &Document,
        ctx: &EmbedContext<'_>,
    ) -> Result<VectorDefinition, DefinitionError> {
        let read = VectorDefinition::read(def)?;
        check_distinct_paths(&read.fields)?;
        Ok(VectorDefinition { fields: resolve_vector_fields(read.fields, ctx)?, ..read })
    }

    /// Reads a `vectorSearch` definition as stored, with its automatic embedding fields as given:
    /// the catalog checked them when the definition was stored, and a query only needs their
    /// paths and models (026 FR-038).
    pub fn read(def: &Document) -> Result<VectorDefinition, DefinitionError> {
        let items = match def.get("fields") {
            None => return Err(DefinitionError::shape("fields", "is required")),
            Some(Value::Array(items)) => items,
            Some(_) => return Err(DefinitionError::shape("fields", "must be an array")),
        };
        let fields = items
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let at = format!("fields[{i}]");
                match v {
                    Value::Document(d) => VectorField::parse(d, &at),
                    _ => Err(DefinitionError::shape(&at, "must be a document")),
                }
            })
            .collect::<Result<Vec<VectorField>, _>>()?;
        let nested_root = string_of(def, "", NESTED_ROOT)?.map(str::to_owned);
        if nested_root.is_some() {
            // Passages and nested elements both make several vectors of one document (026 FR-073).
            let chunked = fields
                .iter()
                .position(|f| matches!(f, VectorField::AutoEmbed(a) if a.chunking.is_some()));
            if let Some(i) = chunked {
                let what = format!("cannot be set in an index with \"{NESTED_ROOT}\"");
                return Err(DefinitionError::extension(&format!("fields[{i}].{CHUNKING}"), what));
            }
        }
        let stored_source = StoredSource::parse(def.get(STORED_SOURCE), STORED_SOURCE)?;
        Ok(VectorDefinition { fields, nested_root, stored_source })
    }

    /// The path of the nested elements that `path` lies in, and its path inside each element:
    /// `Some` for a path under `nestedRoot` (026 FR-073).
    pub fn nested_path<'p>(&self, path: &'p str) -> Option<(&str, &'p str)> {
        let root = self.nested_root.as_deref()?;
        let rest = path.strip_prefix(root)?.strip_prefix('.')?;
        Some((root, rest))
    }

    /// The definition as the reference search server shows it.
    pub fn normalized(&self) -> Document {
        let all = self.fields.iter().map(|f| Value::Document(f.normalized())).collect();
        let mut d = Document::new().with("fields", Value::Array(all));
        if let Some(root) = &self.nested_root {
            d.push(NESTED_ROOT, root.as_str());
        }
        if let Some(s) = self.stored_source.normalized() {
            d.push(STORED_SOURCE, s);
        }
        d
    }
}

/// Refuses, as the reference search server 1.79.1 does (026 T202), a definition whose automatic
/// embedding field shares its path with another field. Checked when an index is defined only:
/// a definition stored before is read as it is.
fn check_distinct_paths(fields: &[VectorField]) -> Result<(), DefinitionError> {
    fn path_of(f: &VectorField) -> Option<&str> {
        match f {
            VectorField::Vector { path, .. } | VectorField::Filter { path } => Some(path.as_str()),
            VectorField::AutoEmbed(a) => Some(a.source.as_str()),
            VectorField::Other(_) => None,
        }
    }
    let shared = fields.iter().enumerate().any(|(i, f)| {
        matches!(f, VectorField::AutoEmbed(_))
            && fields.iter().enumerate().any(|(j, g)| i != j && path_of(g) == path_of(f))
    });
    if shared {
        return Err(DefinitionError::shape(
            "fields",
            "Vector and filter fields should have distinct paths",
        ));
    }
    Ok(())
}

impl VectorField {
    fn parse(d: &Document, at: &str) -> Result<VectorField, DefinitionError> {
        let kind = string_of(d, at, "type")?
            .ok_or_else(|| DefinitionError::shape(&join(at, "type"), "is required"))?;
        if !VECTOR_FIELD_TYPES.contains(&kind) {
            let what = format!("must be one of [{}]", VECTOR_FIELD_TYPES.join(", "));
            return Err(DefinitionError::shape(&join(at, "type"), what));
        }
        let path = || -> Result<String, DefinitionError> {
            string_of(d, at, "path")?
                .map(str::to_owned)
                .ok_or_else(|| DefinitionError::shape(&join(at, "path"), "is required"))
        };
        let only = |allowed: &[&str]| match d.iter().find(|(k, _)| !allowed.contains(k)) {
            Some((k, _)) => Err(unrecognized(at, k)),
            None => Ok(()),
        };
        match kind {
            "vector" => {
                only(&[
                    "type",
                    "path",
                    "numDimensions",
                    "similarity",
                    "quantization",
                    INDEXING_METHOD,
                    HNSW_OPTIONS,
                    OVERSAMPLING,
                    RESCORE,
                ])?;
                let path = path()?;
                let dimensions = int_of(d, at, "numDimensions")?.ok_or_else(|| {
                    DefinitionError::shape(&join(at, "numDimensions"), "is required")
                })?;
                if !(1..=MAX_DIMENSIONS).contains(&dimensions) {
                    let what = format!("must be within bounds [1..{MAX_DIMENSIONS}]");
                    return Err(DefinitionError::shape(&join(at, "numDimensions"), what));
                }
                let similarity = one_of(d, at, "similarity", &SIMILARITIES)?
                    .ok_or_else(|| DefinitionError::shape(&join(at, "similarity"), "is required"))?
                    .to_owned();
                let quantization =
                    one_of(d, at, "quantization", &QUANTIZATIONS)?.map(str::to_owned);
                let graph = GraphOptions::parse(d, at)?;
                let quantized = quantization.as_deref().is_some_and(|q| q != QUANTIZATION_NONE);
                graph.check_rescoring(at, quantized)?;
                Ok(VectorField::Vector { path, dimensions, similarity, quantization, graph })
            }
            "filter" => {
                only(&["type", "path"])?;
                Ok(VectorField::Filter { path: path()? })
            }
            TYPE_AUTO_EMBED => Ok(VectorField::AutoEmbed(AutoEmbedField::parse(
                d,
                at,
                AutoEmbedForm::VectorAutoEmbed,
            )?)),
            TYPE_TEXT => {
                Ok(VectorField::AutoEmbed(AutoEmbedField::parse(d, at, AutoEmbedForm::VectorText)?))
            }
            _ => Ok(VectorField::Other(d.clone())),
        }
    }

    fn normalized(&self) -> Document {
        match self {
            VectorField::Vector { path, dimensions, similarity, quantization, graph } => {
                let mut d = Document::new()
                    .with("type", "vector")
                    .with("path", path.as_str())
                    .with("numDimensions", int32(*dimensions))
                    .with("similarity", similarity.as_str());
                if let Some(q) = quantization {
                    d.push("quantization", q.as_str());
                }
                graph.push_to(&mut d);
                d
            }
            VectorField::Filter { path } => {
                Document::new().with("type", "filter").with("path", path.as_str())
            }
            VectorField::AutoEmbed(f) => f.normalized(),
            VectorField::Other(d) => d.clone(),
        }
    }
}
