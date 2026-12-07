//! The automatic embedding fields (026 FR-029, FR-030, `contracts/embed-index.md`): `autoEmbed`
//! and its earlier form `text` in a `vectorSearch` index, `autoEmbed` and its earlier form
//! `autoEmbedVector` in the mappings of a `search` index. A field names its model; the model comes
//! from TeselaDB's catalog or from the tenant's provider, both handed in as an [`EmbedContext`]
//! with the paths encrypted in use, so that checking a definition does no I/O.

use teseladb_bson::{Document, Value};

use super::chunking::{CHUNKING, Chunking};
use super::fields::{Dynamic, FieldMapping, Mapping, SIMILARITIES, int32};
use super::graph::{
    CANDIDATE_DIMENSIONS, GraphOptions, HNSW_OPTIONS, INDEXING_METHOD, OVERSAMPLING, RESCORE,
};
use super::{
    DefinitionError, StoredSource, embedding_model, int_of, join, no_embedding_service, one_of,
    string_of, unrecognized,
};

/// The `autoEmbed` field type, of both kinds of index.
pub const TYPE_AUTO_EMBED: &str = "autoEmbed";
/// The earlier form of `autoEmbed` in a `vectorSearch` index.
pub const TYPE_TEXT: &str = "text";
/// The earlier form of `autoEmbed` in a `search` index, measured on the reference search server
/// 1.70.6 (011 T052).
pub const TYPE_AUTO_EMBED_VECTOR: &str = "autoEmbedVector";
/// The learned sparse vector of a `search` index, a TeselaDB extension (026 FR-095, DV-126).
pub const TYPE_AUTO_EMBED_SPARSE: &str = "autoEmbedSparse";
/// The one modality the fields take.
pub const MODALITY_TEXT: &str = "text";
const MODALITIES: [&str; 1] = [MODALITY_TEXT];
/// The fields of an `autoEmbed` field of a `vectorSearch` index that the reference search server 1.79.1 lists when it
/// meets another, in its order (026 T202). TeselaDB's own extensions of the form are not in its list.
const REFERENCE_AUTO_EMBED_FIELDS: [&str; 9] = [
    HNSW_OPTIONS,
    INDEXING_METHOD,
    "modality",
    "model",
    "numDimensions",
    "path",
    "quantization",
    "similarity",
    "type",
];

/// `modality` of field `d` at `at`: `text`, the only one, or the reference search server 1.79.1's
/// error naming it (026 T202).
fn modality_of(d: &Document, at: &str) -> Result<Option<String>, DefinitionError> {
    match d.get("modality") {
        Some(Value::String(m)) if !MODALITIES.contains(&m.as_str()) => {
            Err(DefinitionError::shape(&join(at, "modality"), format!("must be '{MODALITY_TEXT}'")))
        }
        _ => Ok(one_of(d, at, "modality", &MODALITIES)?.map(str::to_owned)),
    }
}

const SIMILARITY_COSINE: &str = SIMILARITIES[0];
const SIMILARITY_DOT_PRODUCT: &str = SIMILARITIES[1];
const SIMILARITY_EUCLIDEAN: &str = SIMILARITIES[2];

/// The dimensions a provider's model takes, as the documentation lists them, and its default.
const PROVIDER_DIMENSIONS: [i64; 4] = [256, 512, 1024, 2048];
/// The dimensions of a field of a provider's model that names none.
pub const PROVIDER_DEFAULT_DIMENSIONS: i64 = 1024;

/// How the segment keeps the vectors of a field (011).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quantization {
    /// The whole vector, the default (measured on the reference search server 1.79.1, which
    /// completes `float` where the documentation says `scalar`).
    Float,
    /// One byte a dimension.
    Scalar,
    /// One bit a dimension, rescored with the whole vector.
    Binary,
    /// One bit a dimension, without rescoring.
    BinaryNoRescore,
}

impl Quantization {
    /// Every value, in the order of the reference search server's error.
    pub const ALL: [Quantization; 4] = [
        Quantization::Binary,
        Quantization::BinaryNoRescore,
        Quantization::Float,
        Quantization::Scalar,
    ];

    /// Its name in a definition.
    pub fn name(self) -> &'static str {
        match self {
            Quantization::Float => "float",
            Quantization::Scalar => "scalar",
            Quantization::Binary => "binary",
            Quantization::BinaryNoRescore => "binaryNoRescore",
        }
    }

    fn from_name(name: &str) -> Option<Quantization> {
        Quantization::ALL.into_iter().find(|q| q.name() == name)
    }

    /// The similarity a field takes when it names none: `dotProduct` with `float` and `scalar`,
    /// `euclidean` with the binary ones, as in the documentation.
    pub(crate) fn default_similarity(self) -> &'static str {
        match self {
            Quantization::Float | Quantization::Scalar => SIMILARITY_DOT_PRODUCT,
            Quantization::Binary | Quantization::BinaryNoRescore => SIMILARITY_EUCLIDEAN,
        }
    }

    /// The similarity a field of `model` takes when it names none: [`Self::default_similarity`],
    /// except `cosine` in place of `dotProduct` for a model whose vectors are not normalized,
    /// which is the similarity the original pipeline of the static models declares.
    fn default_similarity_of(self, model: &CatalogModel) -> &'static str {
        match self.default_similarity() {
            SIMILARITY_DOT_PRODUCT if !model.normalized => SIMILARITY_COSINE,
            other => other,
        }
    }
}

/// The model's level, kind and state, as Group 0's catalog keeps them (`data-model.md` §1 of 026).
pub use teseladb_types::{ModelKind, ModelLevel, ModelState};

/// A model as the catalog lists it to a tenant: the cluster's models and its provider's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogModel {
    /// Name.
    pub name: String,
    /// Tier.
    pub level: ModelLevel,
    /// What it gives.
    pub kind: ModelKind,
    /// State.
    pub state: ModelState,
    /// Dimensions of its output.
    pub dimensions: i64,
    /// Shorter dimensions it was trained for, in rising order.
    pub matryoshka_dimensions: Vec<i64>,
    /// Its maximum length in tokens, which bounds `chunking.maxTokens`; `None` for a model
    /// without one of its own (a provider's).
    pub max_tokens: Option<usize>,
    /// Whether its vectors come out of unit length: a field of a model whose vectors do not takes
    /// `cosine` when it names no similarity. A provider's model is taken as normalized, as the
    /// documentation's default `dotProduct` assumes.
    pub normalized: bool,
}

/// What checking an automatic embedding field needs besides the definition.
#[derive(Clone, Copy, Debug)]
pub struct EmbedContext<'a> {
    /// The catalog the tenant sees.
    pub models: &'a [CatalogModel],
    /// Whether the tenant has a provider configured.
    pub provider_configured: bool,
    /// Whether the cluster has inference threads for the models of tier 2.
    pub inference_threads: bool,
    /// The paths encrypted in use (017) of the collection.
    pub encrypted_paths: &'a [String],
}

impl EmbedContext<'static> {
    /// Nothing: no catalog, no provider, no inference threads, no encrypted field.
    pub const NONE: EmbedContext<'static> = EmbedContext {
        models: &[],
        provider_configured: false,
        inference_threads: false,
        encrypted_paths: &[],
    };
}

/// Which form a field takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoEmbedForm {
    /// `autoEmbed` of a `vectorSearch` index.
    VectorAutoEmbed,
    /// `text` of a `vectorSearch` index.
    VectorText,
    /// `autoEmbed` of a `search` index.
    SearchAutoEmbed,
    /// `autoEmbedVector` of a `search` index.
    SearchAutoEmbedVector,
    /// `autoEmbedSparse` of a `search` index: the terms of a sparse model with their weights.
    SearchAutoEmbedSparse,
}

impl AutoEmbedForm {
    fn type_name(self) -> &'static str {
        match self {
            AutoEmbedForm::VectorAutoEmbed | AutoEmbedForm::SearchAutoEmbed => TYPE_AUTO_EMBED,
            AutoEmbedForm::VectorText => TYPE_TEXT,
            AutoEmbedForm::SearchAutoEmbedVector => TYPE_AUTO_EMBED_VECTOR,
            AutoEmbedForm::SearchAutoEmbedSparse => TYPE_AUTO_EMBED_SPARSE,
        }
    }

    /// The options the reference search server asks for, in its order.
    fn required(self) -> &'static [&'static str] {
        match self {
            AutoEmbedForm::VectorAutoEmbed | AutoEmbedForm::SearchAutoEmbed => {
                &["model", "modality"]
            }
            AutoEmbedForm::VectorText => &[],
            AutoEmbedForm::SearchAutoEmbedVector => &["model", "modality", "sourceField"],
            AutoEmbedForm::SearchAutoEmbedSparse => &["model", "sourceField"],
        }
    }

    fn allowed(self) -> &'static [&'static str] {
        match self {
            // `chunking` is TeselaDB's extension of the `autoEmbed` form (026 FR-022); the earlier
            // forms keep the reference search server's options.
            AutoEmbedForm::VectorAutoEmbed => &[
                "type",
                "path",
                "model",
                "modality",
                "numDimensions",
                "similarity",
                "quantization",
                CHUNKING,
                INDEXING_METHOD,
                HNSW_OPTIONS,
                OVERSAMPLING,
                RESCORE,
                CANDIDATE_DIMENSIONS,
            ],
            AutoEmbedForm::VectorText => &[
                "type",
                "path",
                "model",
                "modality",
                "numDimensions",
                "similarity",
                "quantization",
            ],
            AutoEmbedForm::SearchAutoEmbed => &[
                "type",
                "model",
                "modality",
                "numDimensions",
                "similarity",
                "quantization",
                CHUNKING,
                INDEXING_METHOD,
                HNSW_OPTIONS,
            ],
            AutoEmbedForm::SearchAutoEmbedVector => &[
                "type",
                "model",
                "modality",
                "sourceField",
                "numDimensions",
                "similarity",
                "quantization",
            ],
            AutoEmbedForm::SearchAutoEmbedSparse => &["type", "model", "sourceField"],
        }
    }

    /// The kind of model the field takes.
    fn model_kind(self) -> ModelKind {
        match self {
            AutoEmbedForm::SearchAutoEmbedSparse => ModelKind::Sparse,
            AutoEmbedForm::VectorAutoEmbed
            | AutoEmbedForm::VectorText
            | AutoEmbedForm::SearchAutoEmbed
            | AutoEmbedForm::SearchAutoEmbedVector => ModelKind::Embedding,
        }
    }
}

/// An automatic embedding field. Once checked against the catalog its dimensions, similarity and
/// quantization are filled in.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoEmbedField {
    /// Its form.
    pub form: AutoEmbedForm,
    /// The path of the text: `path` in a `vectorSearch` index, the mapped field in a `search`
    /// index, `sourceField` in `autoEmbedVector`.
    pub source: String,
    /// The model, as named.
    pub model: String,
    /// `text`, when given.
    pub modality: Option<String>,
    /// Dimensions of the vectors.
    pub dimensions: Option<i64>,
    /// `cosine`, `dotProduct` or `euclidean`.
    pub similarity: Option<String>,
    /// How the segment keeps the vectors.
    pub quantization: Option<Quantization>,
    /// How the text is cut into passages, when the field asks for it (an `autoEmbed` field only).
    pub chunking: Option<Chunking>,
    /// `indexingMethod` and `hnswOptions` (026 FR-074, FR-077).
    pub graph: GraphOptions,
}

/// A model of the field that the tenant's provider would give, had it one.
pub(crate) struct NeedsProvider(pub(crate) String);

impl AutoEmbedField {
    /// Reads field `d` at `at` of form `form`; a `search` field's source is set by its mapping.
    pub(crate) fn parse(
        d: &Document,
        at: &str,
        form: AutoEmbedForm,
    ) -> Result<AutoEmbedField, DefinitionError> {
        embedding_model(d, at, form.required())?;
        if let Some((k, _)) = d.iter().find(|(k, _)| !form.allowed().contains(k)) {
            if form == AutoEmbedForm::VectorAutoEmbed {
                // The reference search server 1.79.1 lists the fields it takes (026 T202).
                let what = format!(
                    "unrecognized field \"{k}\". Expected fields are: {}",
                    REFERENCE_AUTO_EMBED_FIELDS.join(", ")
                );
                return Err(DefinitionError::shape(at, what));
            }
            return Err(unrecognized(at, k));
        }
        let source = match form {
            AutoEmbedForm::VectorAutoEmbed | AutoEmbedForm::VectorText => string_of(d, at, "path")?
                .ok_or_else(|| DefinitionError::shape(&join(at, "path"), "is required"))?
                .to_owned(),
            AutoEmbedForm::SearchAutoEmbedVector | AutoEmbedForm::SearchAutoEmbedSparse => {
                string_of(d, at, "sourceField")?.unwrap_or_default().to_owned()
            }
            AutoEmbedForm::SearchAutoEmbed => String::new(),
        };
        // Only `text` may leave `model` out: the reference search server's default model.
        let model = string_of(d, at, "model")?
            .unwrap_or(teseladb_names::SEARCH_DEFAULT_EMBEDDING_MODEL)
            .to_owned();
        let quantization = match string_of(d, at, "quantization")? {
            None => None,
            Some(q) => Some(Quantization::from_name(q).ok_or_else(|| {
                let names: Vec<&str> = Quantization::ALL.iter().map(|q| q.name()).collect();
                let what = format!("must be one of [{}]", names.join(", "));
                DefinitionError::shape(&join(at, "quantization"), what)
            })?),
        };
        let graph = GraphOptions::parse(d, at)?;
        let whole = matches!(quantization, None | Some(Quantization::Float));
        graph.check_rescoring(at, !whole)?;
        Ok(AutoEmbedField {
            form,
            source,
            model,
            modality: modality_of(d, at)?,
            dimensions: int_of(d, at, "numDimensions")?,
            similarity: one_of(d, at, "similarity", &SIMILARITIES)?.map(str::to_owned),
            quantization,
            chunking: Chunking::parse(d, at)?,
            graph,
        })
    }

    /// The field checked against `ctx`, with its defaults: an `Err(Ok(_))` is a model only a
    /// provider the tenant lacks would give, which an update takes (011 T052).
    pub(crate) fn resolve(
        &self,
        ctx: &EmbedContext<'_>,
    ) -> Result<AutoEmbedField, Result<NeedsProvider, DefinitionError>> {
        let wanted = self.catalog_name();
        let Some(model) = ctx.models.iter().find(|m| m.name == wanted) else {
            let ours = wanted.starts_with(teseladb_names::MODEL_PREFIX) || wanted.contains('/');
            if ours || ctx.provider_configured {
                return Err(Err(invalid(format!("embedding model not found: {}", self.model))));
            }
            return Err(Ok(NeedsProvider(self.model.clone())));
        };
        check_model(model, &self.model, self.form.model_kind(), ctx).map_err(Err)?;
        let sparse = self.form == AutoEmbedForm::SearchAutoEmbedSparse;
        let dimensions = if sparse {
            None
        } else {
            let dimensions = self.dimensions_of(model).map_err(Err)?;
            self.check_candidate_dimensions(model, dimensions).map_err(Err)?;
            Some(dimensions)
        };
        if let Some(p) = encrypted(&self.source, ctx.encrypted_paths) {
            return Err(Err(invalid(format!("cannot embed an encrypted field: {p}"))));
        }
        let Some(dimensions) = dimensions else {
            // A sparse vector has a weight per term of the vocabulary: no dimensions, similarity or quantization.
            return Ok(self.clone());
        };
        let chunking = match &self.chunking {
            None => None,
            Some(c) => Some(c.resolve(&self.source, model.max_tokens).map_err(Err)?),
        };
        let quantization = self.quantization.unwrap_or(Quantization::Float);
        let similarity = self
            .similarity
            .clone()
            .unwrap_or_else(|| quantization.default_similarity_of(model).to_owned());
        Ok(AutoEmbedField {
            dimensions: Some(dimensions),
            similarity: Some(similarity),
            quantization: Some(quantization),
            chunking,
            ..self.clone()
        })
    }

    /// The name the catalog lists the field's model under: the default model's alias names the
    /// static model.
    #[must_use]
    pub fn catalog_name(&self) -> &str {
        if self.model == teseladb_names::MODEL_DEFAULT {
            teseladb_names::MODEL_STATIC_MULTILINGUAL_1
        } else {
            self.model.as_str()
        }
    }

    /// The dimensions asked for, or the model's: one of the model's own, its Matryoshka ones, or
    /// with a provider's model one of those the documentation lists.
    fn dimensions_of(&self, model: &CatalogModel) -> Result<i64, DefinitionError> {
        let (allowed, default) = match model.level {
            ModelLevel::Provider => (PROVIDER_DIMENSIONS.to_vec(), PROVIDER_DEFAULT_DIMENSIONS),
            ModelLevel::Static | ModelLevel::Encoder => {
                let mut all = model.matryoshka_dimensions.clone();
                all.push(model.dimensions);
                all.sort_unstable();
                all.dedup();
                (all, model.dimensions)
            }
        };
        let Some(asked) = self.dimensions else { return Ok(default) };
        if allowed.contains(&asked) {
            return Ok(asked);
        }
        // The reference search server 1.79.1's words (026 T202).
        let list: Vec<String> = allowed.iter().map(i64::to_string).collect();
        Err(invalid(format!(
            "numDimensions {asked} for autoEmbed path \"{}\" is not supported by model {}. Supported values: [{}].",
            self.source,
            self.model,
            list.join(", ")
        )))
    }

    /// Checks `candidateDimensions` (026 FR-093): one of the model's Matryoshka dimensions below
    /// the field's `dimensions`, those its first components keep the meaning of.
    fn check_candidate_dimensions(
        &self,
        model: &CatalogModel,
        dimensions: i64,
    ) -> Result<(), DefinitionError> {
        let Some(asked) = self.graph.candidate_dimensions else { return Ok(()) };
        let shorter: Vec<i64> =
            model.matryoshka_dimensions.iter().copied().filter(|&n| n < dimensions).collect();
        if shorter.contains(&asked) {
            return Ok(());
        }
        let list: Vec<String> = shorter.iter().map(i64::to_string).collect();
        Err(invalid(format!(
            "{CANDIDATE_DIMENSIONS} {asked} is not a Matryoshka dimension of embedding model {} below numDimensions {dimensions}; it takes [{}]",
            self.model,
            list.join(", ")
        )))
    }

    /// The field as the definition shows it.
    pub fn normalized(&self) -> Document {
        let mut d = Document::new().with("type", self.form.type_name());
        match self.form {
            AutoEmbedForm::VectorAutoEmbed | AutoEmbedForm::VectorText => {
                d.push("path", self.source.as_str());
            }
            AutoEmbedForm::SearchAutoEmbedVector | AutoEmbedForm::SearchAutoEmbedSparse => {
                d.push("sourceField", self.source.as_str());
            }
            AutoEmbedForm::SearchAutoEmbed => {}
        }
        d.push("model", self.model.as_str());
        if let Some(m) = &self.modality {
            d.push("modality", m.as_str());
        }
        if let Some(n) = self.dimensions {
            d.push("numDimensions", int32(n));
        }
        if let Some(s) = &self.similarity {
            d.push("similarity", s.as_str());
        }
        if let Some(q) = self.quantization {
            d.push("quantization", q.name());
        }
        if let Some(c) = &self.chunking {
            d.push(CHUNKING, c.normalized());
        }
        self.graph.push_to(&mut d);
        d
    }
}

/// `def`, a definition of a `vectorSearch` index when `vector_search` and of a `search` index
/// otherwise, with the dimensions of its model pinned in each automatic embedding field that names
/// none (026 FR-017, `contracts/embed-index.md`): the definition the catalog stores, from which the
/// segments and the queries take the length of the field's vectors. A field whose model `ctx` does
/// not list (a provider's model the tenant has no provider for yet) is kept as given.
#[must_use]
pub fn pin_dimensions(def: &Document, vector_search: bool, ctx: &EmbedContext<'_>) -> Document {
    let mut out = Document::new();
    for (k, v) in def.iter() {
        let v = match (k, v) {
            ("fields", Value::Array(items)) if vector_search => Value::Array(
                items
                    .iter()
                    .map(|item| match item {
                        Value::Document(d) => Value::Document(pinned_field(d, true, ctx)),
                        other => other.clone(),
                    })
                    .collect(),
            ),
            ("mappings", Value::Document(m)) if !vector_search => {
                Value::Document(pinned_mapping(m, ctx))
            }
            _ => v.clone(),
        };
        out.push(k, v);
    }
    out
}

/// Every document under the `mappings` of a `search` definition, its automatic embedding fields
/// with their dimensions pinned.
fn pinned_mapping(d: &Document, ctx: &EmbedContext<'_>) -> Document {
    let d = pinned_field(d, false, ctx);
    let mut out = Document::new();
    for (k, v) in d.iter() {
        out.push(k, pinned_mapping_value(v, ctx));
    }
    out
}

fn pinned_mapping_value(v: &Value, ctx: &EmbedContext<'_>) -> Value {
    match v {
        Value::Document(d) => Value::Document(pinned_mapping(d, ctx)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|x| pinned_mapping_value(x, ctx)).collect())
        }
        other => other.clone(),
    }
}

/// Field `d` with `numDimensions` set to its model's when it is an automatic embedding field that
/// names none and `ctx` lists its model, and with `similarity` set when it names none and its
/// model's vectors are not normalized (the stored definition is read without the catalog);
/// otherwise `d` as it is.
fn pinned_field(d: &Document, vector_search: bool, ctx: &EmbedContext<'_>) -> Document {
    let form = match (d.get("type"), vector_search) {
        (Some(Value::String(t)), true) if t == TYPE_AUTO_EMBED => AutoEmbedForm::VectorAutoEmbed,
        (Some(Value::String(t)), true) if t == TYPE_TEXT => AutoEmbedForm::VectorText,
        (Some(Value::String(t)), false) if t == TYPE_AUTO_EMBED => AutoEmbedForm::SearchAutoEmbed,
        (Some(Value::String(t)), false) if t == TYPE_AUTO_EMBED_VECTOR => {
            AutoEmbedForm::SearchAutoEmbedVector
        }
        // A sparse field has no dimensions to pin.
        _ => return d.clone(),
    };
    let Ok(field) = AutoEmbedField::parse(d, "", form) else { return d.clone() };
    let wanted = field.catalog_name();
    let Some(model) = ctx.models.iter().find(|m| m.name == wanted) else { return d.clone() };
    let mut out = d.clone();
    if d.get("numDimensions").is_none()
        && let Ok(n) = field.dimensions_of(model)
    {
        out.push("numDimensions", int32(n));
    }
    let quantization = field.quantization.unwrap_or(Quantization::Float);
    let similarity = quantization.default_similarity_of(model);
    if field.similarity.is_none() && similarity != quantization.default_similarity() {
        out.push("similarity", similarity);
    }
    out
}

fn invalid(message: String) -> DefinitionError {
    DefinitionError::Invalid(message)
}

/// A model an embedding field may use: `READY`, of kind `embedding`, and of tier 2 only with
/// inference threads.
fn check_model(
    model: &CatalogModel,
    named: &str,
    kind: ModelKind,
    ctx: &EmbedContext<'_>,
) -> Result<(), DefinitionError> {
    if model.state != ModelState::Ready {
        return Err(invalid(format!(
            "embedding model not ready: {named} is {}",
            model.state.name()
        )));
    }
    if model.kind != kind {
        return Err(invalid(format!(
            "embedding model kind mismatch: {named} is {}",
            model.kind.name()
        )));
    }
    if model.level == ModelLevel::Encoder && !ctx.inference_threads {
        return Err(invalid("no inference threads configured".to_owned()));
    }
    Ok(())
}

/// `source` when it is or lies under a path encrypted in use.
fn encrypted<'a>(source: &'a str, paths: &[String]) -> Option<&'a str> {
    paths
        .iter()
        .any(|p| source == p || source.strip_prefix(p.as_str()).is_some_and(|r| r.starts_with('.')))
        .then_some(source)
}

/// The fields of a `vectorSearch` index checked against `ctx`: the first refusal in their order,
/// and the `text` fields' provider models refused together, as the reference search server lists
/// them.
pub(crate) fn resolve_vector_fields(
    fields: Vec<super::VectorField>,
    ctx: &EmbedContext<'_>,
) -> Result<Vec<super::VectorField>, DefinitionError> {
    let mut needs_provider: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(fields.len());
    for field in fields {
        let super::VectorField::AutoEmbed(f) = &field else {
            out.push(field);
            continue;
        };
        match f.resolve(ctx) {
            Ok(done) => out.push(super::VectorField::AutoEmbed(done)),
            Err(Ok(NeedsProvider(model))) if f.form == AutoEmbedForm::VectorText => {
                needs_provider.push(model);
            }
            Err(Ok(NeedsProvider(model))) => {
                return Err(DefinitionError::Unsupported(format!(
                    "CanonicalModel: {model} not registered yet, supported models are: []"
                )));
            }
            Err(Err(e)) => return Err(e),
        }
    }
    if needs_provider.is_empty() { Ok(out) } else { Err(no_embedding_service(&needs_provider)) }
}

/// The parts of a `search` definition an automatic embedding field constrains.
pub(crate) struct SearchParts<'a> {
    pub(crate) mappings: &'a Mapping,
    pub(crate) stored_source: &'a StoredSource,
    pub(crate) type_sets: &'a [(String, Vec<FieldMapping>)],
}

/// The mappings of a `search` definition with their automatic embedding fields checked against
/// the limits of the type (no dynamic mapping, no `storedSource`, not inside `embeddedDocuments`
/// or a type set, not beside `document`, `embeddedDocuments` or `geo`, one source path once) and
/// then against `ctx`; the provider models the tenant lacks are refused together.
pub(crate) fn resolve_search(
    parts: &SearchParts<'_>,
    ctx: &EmbedContext<'_>,
) -> Result<Mapping, DefinitionError> {
    for (i, (_, types)) in parts.type_sets.iter().enumerate() {
        if let Some(j) = types.iter().position(|t| matches!(t, FieldMapping::AutoEmbed(_))) {
            let at = format!("typeSets[{i}].types[{j}]");
            return Err(DefinitionError::shape(&at, "autoEmbed must not be in a typeSet"));
        }
    }
    let mut walk = Walk::default();
    walk.mapping(parts.mappings, "", "mappings", false)?;
    if walk.sources.is_empty() && walk.sparse == 0 {
        return Ok(parts.mappings.clone());
    }
    if let (Some(at), false) = (walk.dynamic.first(), walk.sources.is_empty()) {
        return Err(DefinitionError::shape(at, "must be false in an index with autoEmbed fields"));
    }
    if *parts.stored_source != StoredSource::None && !walk.sources.is_empty() {
        let what = "must not be set in an index with autoEmbed fields";
        return Err(DefinitionError::shape("storedSource", what));
    }
    let mut needs_provider: Vec<String> = Vec::new();
    let mapping = resolve_mapping(parts.mappings, "", ctx, &mut needs_provider)?;
    if needs_provider.is_empty() { Ok(mapping) } else { Err(no_embedding_service(&needs_provider)) }
}

/// What a walk of the mappings found: the source paths embedded and the mappings with dynamic
/// indexing, by their place in the definition.
#[derive(Default)]
struct Walk {
    sources: Vec<String>,
    dynamic: Vec<String>,
    /// The `autoEmbedSparse` fields.
    sparse: usize,
}

impl Walk {
    fn mapping(
        &mut self,
        m: &Mapping,
        prefix: &str,
        at: &str,
        in_embedded: bool,
    ) -> Result<(), DefinitionError> {
        if m.dynamic != Dynamic::Off {
            self.dynamic.push(join(at, "dynamic"));
        }
        for (name, types) in &m.fields {
            let field_at = join(&join(at, "fields"), name);
            let source = join(prefix, name);
            self.field(types, &source, &field_at, in_embedded)?;
            for t in types {
                match t {
                    FieldMapping::Document(inner) => {
                        self.mapping(inner, &source, &field_at, in_embedded)?;
                    }
                    FieldMapping::EmbeddedDocuments(inner) => {
                        self.mapping(inner, &source, &field_at, true)?;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn field(
        &mut self,
        types: &[FieldMapping],
        source: &str,
        at: &str,
        in_embedded: bool,
    ) -> Result<(), DefinitionError> {
        let autos: Vec<&AutoEmbedField> = types
            .iter()
            .filter_map(|t| match t {
                FieldMapping::AutoEmbed(f) => Some(f),
                _ => None,
            })
            .collect();
        if autos.is_empty() {
            return Ok(());
        }
        if in_embedded {
            return Err(DefinitionError::shape(
                at,
                "autoEmbed must not be inside embeddedDocuments",
            ));
        }
        let beside = types.iter().find_map(|t| match t {
            FieldMapping::Document(_) => Some("document"),
            FieldMapping::EmbeddedDocuments(_) => Some("embeddedDocuments"),
            FieldMapping::Geo { .. } => Some("geo"),
            _ => None,
        });
        if let Some(kind) = beside {
            let what = format!("autoEmbed must not be combined with {kind}");
            return Err(DefinitionError::shape(at, what));
        }
        for f in autos {
            let embedded = match f.form {
                // A sparse field is an extension outside the type's limits: it may expand a text a dense field
                // embeds, for a hybrid search.
                AutoEmbedForm::SearchAutoEmbedSparse => {
                    self.sparse += 1;
                    continue;
                }
                AutoEmbedForm::SearchAutoEmbedVector => f.source.clone(),
                _ => source.to_owned(),
            };
            if self.sources.contains(&embedded) {
                let what =
                    format!("source field {embedded} is embedded by another autoEmbed field");
                return Err(DefinitionError::shape(at, what));
            }
            self.sources.push(embedded);
        }
        Ok(())
    }
}

/// `m` with each automatic embedding field checked against `ctx`; a field's source is its path
/// under `prefix` unless it names its `sourceField`.
fn resolve_mapping(
    m: &Mapping,
    prefix: &str,
    ctx: &EmbedContext<'_>,
    needs_provider: &mut Vec<String>,
) -> Result<Mapping, DefinitionError> {
    let fields = m
        .fields
        .iter()
        .map(|(name, types)| {
            let source = join(prefix, name);
            let types = types
                .iter()
                .map(|t| resolve_type(t, &source, ctx, needs_provider))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((name.clone(), types))
        })
        .collect::<Result<Vec<_>, DefinitionError>>()?;
    Ok(Mapping { fields, ..m.clone() })
}

fn resolve_type(
    t: &FieldMapping,
    source: &str,
    ctx: &EmbedContext<'_>,
    needs_provider: &mut Vec<String>,
) -> Result<FieldMapping, DefinitionError> {
    Ok(match t {
        FieldMapping::AutoEmbed(f) => {
            let f = match f.form {
                AutoEmbedForm::SearchAutoEmbed => {
                    AutoEmbedField { source: source.to_owned(), ..f.clone() }
                }
                _ => f.clone(),
            };
            match f.resolve(ctx) {
                Ok(done) => FieldMapping::AutoEmbed(done),
                Err(Ok(NeedsProvider(model))) => {
                    needs_provider.push(model);
                    FieldMapping::AutoEmbed(f)
                }
                Err(Err(e)) => return Err(e),
            }
        }
        FieldMapping::Document(inner) => {
            FieldMapping::Document(resolve_mapping(inner, source, ctx, needs_provider)?)
        }
        FieldMapping::EmbeddedDocuments(inner) => {
            FieldMapping::EmbeddedDocuments(resolve_mapping(inner, source, ctx, needs_provider)?)
        }
        other => other.clone(),
    })
}
