//! Definitions as the reference search server 1.70.6 checks and shows them (measured on a 9.0.4 replica set,
//! 01-11-2026).

use teseladb_bson::{Document, Value};

use super::*;

fn mappings(fields: Document) -> Document {
    Document::new().with("mappings", Document::new().with("fields", fields))
}

fn one(name: &str, field: Document) -> Document {
    mappings(Document::new().with(name, field))
}

fn ty(t: &str) -> Document {
    Document::new().with("type", t)
}

fn string_defaults() -> Document {
    Document::new()
        .with("type", "string")
        .with("indexOptions", "offsets")
        .with("store", true)
        .with("norms", "include")
}

fn normalized(def: &Document) -> Document {
    Definition::parse(def).expect("a valid definition").normalized()
}

fn error(def: &Document) -> String {
    Definition::parse(def).expect_err("an invalid definition").message("userCommand.indexes[0].")
}

fn normalized_fields(fields: Document) -> Document {
    Document::new().with("mappings", Document::new().with("dynamic", false).with("fields", fields))
}

#[test]
fn mappings_get_their_defaults() {
    let dynamic = Document::new().with("mappings", Document::new().with("dynamic", true));
    let want = Document::new()
        .with("mappings", Document::new().with("dynamic", true).with("fields", Document::new()));
    assert_eq!(normalized(&dynamic), want);
    let t = one("t", ty("string"));
    assert_eq!(normalized(&t), normalized_fields(Document::new().with("t", string_defaults())));
    let english = Document::new()
        .with("type", "string")
        .with("analyzer", teseladb_names::ANALYZER_ENGLISH)
        .with("indexOptions", "offsets")
        .with("store", true)
        .with("norms", "include");
    let multi = one(
        "t",
        ty("string").with(
            "multi",
            Document::new()
                .with("en", ty("string").with("analyzer", teseladb_names::ANALYZER_ENGLISH)),
        ),
    );
    let want = string_defaults().with("multi", Document::new().with("en", english));
    assert_eq!(normalized(&multi), normalized_fields(Document::new().with("t", want)));
    let both = one("t", Document::new());
    let both = mappings(
        Document::new().with("t", Value::Array(vec![ty("string").into(), ty("token").into()])),
    )
    .with("unused", both);
    let want = Value::Array(vec![string_defaults().into(), ty("token").into()]);
    assert_eq!(normalized(&both), normalized_fields(Document::new().with("t", want)));
}

#[test]
fn each_type_shows_its_defaults() {
    let cases = vec![
        (
            ty("number"),
            ty("number")
                .with("representation", "double")
                .with("indexDoubles", true)
                .with("indexIntegers", true),
        ),
        (
            ty("number")
                .with("representation", "int64")
                .with("indexIntegers", true)
                .with("indexDoubles", false),
            ty("number")
                .with("representation", "int64")
                .with("indexDoubles", false)
                .with("indexIntegers", true),
        ),
        (ty("date"), ty("date")),
        (ty("boolean"), ty("boolean")),
        (ty("objectId"), ty("objectId")),
        (ty("uuid"), ty("uuid")),
        (ty("token"), ty("token")),
        (ty("token").with("normalizer", "lowercase"), ty("token").with("normalizer", "lowercase")),
        (
            ty("autocomplete"),
            ty("autocomplete")
                .with("minGrams", 2)
                .with("maxGrams", 15)
                .with("foldDiacritics", true)
                .with("tokenization", "edgeGram"),
        ),
        (
            ty("autocomplete").with("analyzer", teseladb_names::ANALYZER_ENGLISH),
            ty("autocomplete")
                .with("minGrams", 2)
                .with("maxGrams", 15)
                .with("foldDiacritics", true)
                .with("tokenization", "edgeGram")
                .with("analyzer", teseladb_names::ANALYZER_ENGLISH),
        ),
        (ty("geo").with("indexShapes", true), ty("geo").with("indexShapes", true)),
        (
            ty("document").with("dynamic", true),
            ty("document").with("dynamic", true).with("fields", Document::new()),
        ),
        (
            ty("embeddedDocuments").with("storedSource", true),
            ty("embeddedDocuments")
                .with("dynamic", false)
                .with("fields", Document::new())
                .with("storedSource", true),
        ),
        (
            ty("knnVector").with("dimensions", 3).with("similarity", "cosine"),
            ty("knnVector").with("dimensions", 3).with("similarity", "cosine"),
        ),
        (
            ty("string")
                .with("searchAnalyzer", teseladb_names::ANALYZER_SIMPLE)
                .with("indexOptions", "docs")
                .with("store", false)
                .with("norms", "omit")
                .with("ignoreAbove", 10),
            ty("string")
                .with("searchAnalyzer", teseladb_names::ANALYZER_SIMPLE)
                .with("ignoreAbove", 10)
                .with("indexOptions", "docs")
                .with("store", false)
                .with("norms", "omit"),
        ),
    ];
    for (given, want) in cases {
        assert_eq!(
            normalized(&one("f", given.clone())),
            normalized_fields(Document::new().with("f", want)),
            "{given:?}"
        );
    }
}

#[test]
fn the_top_options_are_kept_and_unknown_ones_dropped() {
    let def = Document::new()
        .with("analyzer", teseladb_names::ANALYZER_ENGLISH)
        .with("searchAnalyzer", teseladb_names::ANALYZER_ENGLISH)
        .with("mappings", Document::new().with("dynamic", true))
        .with("storedSource", Document::new().with("include", Value::Array(vec!["t".into()])))
        .with("numPartitions", 1)
        .with("foo", 1);
    let want = Document::new()
        .with("analyzer", teseladb_names::ANALYZER_ENGLISH)
        .with("searchAnalyzer", teseladb_names::ANALYZER_ENGLISH)
        .with("mappings", Document::new().with("dynamic", true).with("fields", Document::new()))
        .with("storedSource", Document::new().with("include", Value::Array(vec!["t".into()])));
    assert_eq!(normalized(&def), want);
    let custom = Document::new()
        .with("name", "my")
        .with("tokenizer", Document::new().with("type", "whitespace"));
    let def = one("t", ty("string").with("analyzer", "my"))
        .with("analyzers", Value::Array(vec![custom.clone().into()]));
    assert_eq!(normalized(&def).get("analyzers"), Some(&Value::Array(vec![custom.into()])));
    let synonyms = Document::new()
        .with("name", "syn")
        .with("analyzer", teseladb_names::ANALYZER_STANDARD)
        .with("source", Document::new().with("collection", "syncoll"));
    let def = Document::new()
        .with("mappings", Document::new().with("dynamic", true))
        .with("synonyms", Value::Array(vec![synonyms.into()]));
    let want = Document::new()
        .with("name", "syn")
        .with("source", Document::new().with("collection", "syncoll"))
        .with("analyzer", teseladb_names::ANALYZER_STANDARD);
    assert_eq!(normalized(&def).get("synonyms"), Some(&Value::Array(vec![want.into()])));
    let def = Document::new()
        .with("mappings", Document::new().with("dynamic", Document::new().with("typeSet", "ts")))
        .with(
            "typeSets",
            Value::Array(vec![
                Document::new()
                    .with("name", "ts")
                    .with("types", Value::Array(vec![ty("string").into()]))
                    .into(),
            ]),
        );
    let want = Value::Array(vec![
        Document::new()
            .with("name", "ts")
            .with("types", Value::Array(vec![string_defaults().into()]))
            .into(),
    ]);
    assert_eq!(normalized(&def).get("typeSets"), Some(&want));
}

#[test]
fn errors_name_the_path_as_the_reference_does() {
    let p = "\"userCommand.indexes[0].";
    let cases = vec![
        (
            one("t", ty("nope")),
            format!(
                "{p}mappings.fields.t.type\" must be one of [autoEmbed, autoEmbedVector, autocomplete, boolean, date, document, embeddedDocuments, geo, knnVector, number, objectId, string, token, uuid, vector]"
            ),
        ),
        (
            one("t", ty("string").with("foo", 1)),
            format!("{p}mappings.fields.t\" unrecognized field \"foo\""),
        ),
        (
            one("v", ty("knnVector").with("dimensions", 0).with("similarity", "cosine")),
            format!("{p}mappings.fields.v.dimensions\" must be within bounds [1..8192]"),
        ),
        (
            Document::new().with("mappings", Document::new().with("fields", 5)),
            format!("{p}mappings.fields\" must be a document"),
        ),
        (
            one("t", Document::new().with("analyzer", teseladb_names::ANALYZER_STANDARD)),
            format!("{p}mappings.fields.t.type\" is required"),
        ),
        (
            one("t", ty("string").with("analyzer", 5)),
            format!("{p}mappings.fields.t.analyzer\" must be a string"),
        ),
        (
            one("t", ty("string").with("indexOptions", "nope")),
            format!(
                "{p}mappings.fields.t.indexOptions\" must be one of [docs, freqs, offsets, positions]"
            ),
        ),
        (
            one("t", ty("string").with("norms", "nope")),
            format!("{p}mappings.fields.t.norms\" must be one of [include, omit]"),
        ),
        (
            one("t", ty("string").with("store", 5)),
            format!("{p}mappings.fields.t.store\" must be a boolean"),
        ),
        (
            one("k", ty("token").with("normalizer", "x")),
            format!("{p}mappings.fields.k.normalizer\" must be one of [lowercase, none]"),
        ),
        (
            one("n", ty("number").with("representation", "x")),
            format!("{p}mappings.fields.n.representation\" must be one of [double, int64]"),
        ),
        (
            one("a", ty("autocomplete").with("minGrams", 0)),
            format!("{p}mappings.fields.a.minGrams\" must be positive"),
        ),
        (
            one("v", ty("knnVector").with("dimensions", 3).with("similarity", "x")),
            format!(
                "{p}mappings.fields.v.similarity\" must be one of [cosine, dotProduct, euclidean]"
            ),
        ),
        (
            Document::new()
                .with("mappings", Document::new().with("dynamic", Document::new().with("foo", 1))),
            format!("{p}mappings.dynamic.typeSet\" is required"),
        ),
        (
            Document::new().with("mappings", Document::new().with("dynamic", "x")),
            format!("{p}mappings.dynamic\" must be a boolean or document"),
        ),
        (
            Document::new().with("fields", Value::Array(vec![])),
            format!("{p}mappings\" is required"),
        ),
        (
            one("t", ty("string").with("analyzer", "nope1").with("searchAnalyzer", "nope2")),
            "references non-existent analyzers: nope1, nope2".to_owned(),
        ),
        (
            Document::new()
                .with("analyzer", "nopeTop")
                .with("mappings", Document::new().with("dynamic", true)),
            "references non-existent analyzers: nopeTop".to_owned(),
        ),
    ];
    for (def, want) in cases {
        assert_eq!(error(&def), want, "{def:?}");
    }
    let shape = DefinitionError::shape("mappings.dynamic", "must be a boolean or document");
    assert_eq!(shape.message(""), "\"mappings.dynamic\" must be a boolean or document");
}

fn vector(path: &str, dims: i32, similarity: &str) -> Document {
    Document::new()
        .with("type", "vector")
        .with("path", path)
        .with("numDimensions", dims)
        .with("similarity", similarity)
}

fn vector_def(fields: Vec<Document>) -> Document {
    Document::new().with("fields", Value::Array(fields.into_iter().map(Value::Document).collect()))
}

#[test]
fn vector_definitions_are_checked_as_the_reference_does() {
    let basic = vector_def(vec![vector("v", 3, "cosine")]);
    let parsed = VectorDefinition::parse(&basic).expect("valid");
    let want = vector_def(vec![
        Document::new()
            .with("type", "vector")
            .with("path", "v")
            .with("numDimensions", 3)
            .with("similarity", "cosine"),
    ]);
    assert_eq!(parsed.normalized(), want);
    let quant = vector_def(vec![
        vector("v", 3, "dotProduct").with("quantization", "scalar"),
        Document::new().with("type", "filter").with("path", "f"),
    ]);
    assert_eq!(VectorDefinition::parse(&quant).expect("valid").fields.len(), 2);
    assert!(VectorDefinition::parse(&vector_def(vec![])).is_ok());
    let p = "\"userCommand.indexes[0].";
    let err = |d: &Document| {
        VectorDefinition::parse(d).expect_err("invalid").message("userCommand.indexes[0].")
    };
    let cases = vec![
        (
            vector_def(vec![vector("v", 3, "nope")]),
            format!("{p}fields[0].similarity\" must be one of [cosine, dotProduct, euclidean]"),
        ),
        (
            vector_def(vec![vector("v", 0, "cosine")]),
            format!("{p}fields[0].numDimensions\" must be within bounds [1..8192]"),
        ),
        (
            vector_def(vec![
                Document::new()
                    .with("type", "vector")
                    .with("numDimensions", 3)
                    .with("similarity", "cosine"),
            ]),
            format!("{p}fields[0].path\" is required"),
        ),
        (
            vector_def(vec![Document::new().with("type", "string").with("path", "v")]),
            format!(
                "{p}fields[0].type\" must be one of [autoEmbed, embeddedDocuments, filter, text, vector]"
            ),
        ),
        (
            vector_def(vec![
                Document::new().with("type", "filter").with("path", "f").with("foo", 1),
            ]),
            format!("{p}fields[0]\" unrecognized field \"foo\""),
        ),
        (Document::new().with("mappings", Document::new()), format!("{p}fields\" is required")),
    ];
    for (def, want) in cases {
        assert_eq!(err(&def), want, "{def:?}");
    }
}

/// `returnStoredSource` (measured on the reference search server 1.70.6 with `include: ["t"]`, scenario
/// `search-type-objectId`): `_id` and the fields kept.
#[test]
fn stored_source_keeps_the_id_and_the_fields_it_names() {
    let doc = Document::new()
        .with("_id", 1)
        .with("o", 2)
        .with("t", "red fox")
        .with("a", Document::new().with("b", 1).with("c", 2))
        .with("s", "x");
    let names = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let include = StoredSource::Include(names(&["t", "a.c", "s.z"]));
    assert_eq!(
        include.project(&doc),
        Document::new().with("_id", 1).with("t", "red fox").with("a", Document::new().with("c", 2))
    );
    let exclude = StoredSource::Exclude(names(&["o", "a.b", "t.z"]));
    assert_eq!(
        exclude.project(&doc),
        Document::new()
            .with("_id", 1)
            .with("t", "red fox")
            .with("a", Document::new().with("c", 2))
            .with("s", "x")
    );
    assert_eq!(StoredSource::All.project(&doc), doc);
    assert_eq!(
        StoredSource::Include(names(&["a.z"])).project(&doc),
        Document::new().with("_id", 1)
    );
}

/// Synonyms, type sets, `storedSource` and whole-number options as the reference search server 1.70.6 checks them
/// (`scratchpad/lane3p/m63.js`, 02-11-2026).
#[test]
fn synonyms_type_sets_and_stored_source_errors_as_the_reference_gives_them() {
    let p = "\"userCommand.indexes[0].";
    let dynamic = || Document::new().with("dynamic", true);
    let def = |k: &str, v: Value| Document::new().with("mappings", dynamic()).with(k, v);
    let syn = |s: Document| def("synonyms", Value::Array(vec![s.into()]));
    let source = Document::new().with("collection", "s");
    let named = |n: bool, a: bool| {
        let mut d = Document::new();
        if n {
            d.insert("name", "x");
        }
        if a {
            d.insert("analyzer", teseladb_names::ANALYZER_STANDARD);
        }
        d
    };
    let cases: Vec<(Document, String)> = vec![
        (
            syn(named(false, true).with("source", source.clone())),
            format!("{p}synonyms[0].name\" is required"),
        ),
        (
            syn(named(true, false).with("source", source.clone())),
            format!("{p}synonyms[0].analyzer\" is required"),
        ),
        (
            syn(named(true, true).with("source", Document::new())),
            format!("{p}synonyms[0].source.collection\" is required"),
        ),
        (
            syn(named(true, true).with("source", 1)),
            format!("{p}synonyms[0].source\" must be a document"),
        ),
        (syn(named(true, true)), format!("{p}synonyms[0].source\" is required")),
        (
            def(
                "typeSets",
                Value::Array(vec![
                    Document::new().with("types", Value::Array(vec![ty("string").into()])).into(),
                ]),
            ),
            format!("{p}typeSets[0].name\" is required"),
        ),
        (
            def(
                "storedSource",
                Document::new().with("include", Value::Array(vec![1.into()])).into(),
            ),
            format!("{p}storedSource.include[0]\" must be a string"),
        ),
        (
            def("storedSource", Document::new().with("include", "a").into()),
            format!("{p}storedSource.include\" must be a array"),
        ),
        (
            def("storedSource", Document::new().into()),
            format!("{p}storedSource\" one of [include, exclude] must be present"),
        ),
        (def("storedSource", 1.into()), format!("{p}storedSource\" must be a boolean or document")),
        (
            def(
                "storedSource",
                Document::new()
                    .with("include", Value::Array(vec!["a".into()]))
                    .with("exclude", Value::Array(vec!["b".into()]))
                    .into(),
            ),
            format!("{p}storedSource\" only one of [include, exclude] may be present"),
        ),
        (
            one("t", ty("string").with("ignoreAbove", 1.5)),
            format!("{p}mappings.fields.t.ignoreAbove\" must be an integer"),
        ),
    ];
    for (d, want) in cases {
        assert_eq!(error(&d), want);
    }
    assert!(Definition::parse(&one("t", ty("string").with("ignoreAbove", 2.0))).is_ok());
}

/// The automatic embedding types as the reference search server 1.70.6 checks them without an embedding service
/// (`scratchpad/lane3p/m70.js` to `m72.js`): the options it asks for, then the models refused.
#[test]
fn automatic_embedding_needs_a_service_this_engine_lacks() {
    let p = "\"userCommand.indexes[0].";
    let model = teseladb_names::PROVIDER_MODEL_GEN4;
    let auto = |extra: &[(&str, &str)]| {
        let mut f = ty("autoEmbedVector");
        for (k, v) in extra {
            f.insert(*k, *v);
        }
        one("t", f)
    };
    assert_eq!(error(&auto(&[])), format!("{p}mappings.fields.t.model\" is required"));
    assert_eq!(
        error(&auto(&[("model", model)])),
        format!("{p}mappings.fields.t.modality\" is required")
    );
    assert_eq!(
        error(&auto(&[("model", model), ("modality", "text")])),
        format!("{p}mappings.fields.t.sourceField\" is required")
    );
    let refused = format!(
        "The following embedding model(s) are not supported: {model}. Supported models: none \
         (embedding service not configured)."
    );
    assert_eq!(
        error(&auto(&[("model", model), ("modality", "text"), ("sourceField", "s")])),
        refused
    );
    let vector = |fields: Vec<Document>| {
        let def = Document::new()
            .with("fields", Value::Array(fields.into_iter().map(Value::Document).collect()));
        VectorDefinition::parse(&def).expect_err("refused").message("userCommand.indexes[0].")
    };
    let field = |kind: &str| Document::new().with("type", kind).with("path", "t");
    assert_eq!(vector(vec![field("autoEmbed")]), format!("{p}fields[0].model\" is required"));
    assert_eq!(
        vector(vec![field("autoEmbed").with("model", "m")]),
        format!("{p}fields[0].modality\" is required")
    );
    assert_eq!(
        vector(vec![field("autoEmbed").with("model", model).with("modality", "text")]),
        format!("CanonicalModel: {model} not registered yet, supported models are: []")
    );
    assert_eq!(vector(vec![field("text").with("model", model)]), refused);
    assert_eq!(
        vector(vec![
            field("text"),
            Document::new().with("type", "text").with("path", "u").with("model", "m2")
        ]),
        format!(
            "The following embedding model(s) are not supported: {}, m2. Supported models: none \
             (embedding service not configured).",
            teseladb_names::SEARCH_DEFAULT_EMBEDDING_MODEL
        )
    );
}

// ---- 026 FR-029 and FR-030: the automatic embedding fields with TeselaDB's model catalog --------------------------

use teseladb_names::{
    MODEL_CROSS_ENCODER_EN_1, MODEL_DEFAULT, MODEL_ENCODER_EN_1, MODEL_ENCODER_EN_2,
    MODEL_STATIC_MULTILINGUAL_1, PROVIDER_MODEL_GEN4,
};

const STATIC_DIMENSIONS: i32 = 256;
const ENCODER_DIMENSIONS: i32 = 384;
/// The maximum length of the catalog's models in these tests; a provider's model has none.
const MODEL_MAX_TOKENS: usize = 512;

#[path = "chunking_tests.rs"]
mod chunking;
#[path = "sparse_tests.rs"]
mod sparse;

fn catalog_model(
    name: &str,
    level: ModelLevel,
    kind: ModelKind,
    state: ModelState,
    dimensions: i64,
    matryoshka: &[i64],
) -> CatalogModel {
    CatalogModel {
        name: name.to_owned(),
        level,
        kind,
        state,
        dimensions,
        matryoshka_dimensions: matryoshka.to_vec(),
        max_tokens: (level != ModelLevel::Provider).then_some(MODEL_MAX_TOKENS),
        // As in the closed list: the static models' vectors are not normalized, the encoders' are.
        normalized: level != ModelLevel::Static,
    }
}

/// A catalog with a static model, a ready encoder, an encoder still registering, a cross-encoder and, when the
/// tenant has its provider, one of the provider's models.
fn catalog(provider: bool) -> Vec<CatalogModel> {
    let mut models = vec![
        catalog_model(
            MODEL_STATIC_MULTILINGUAL_1,
            ModelLevel::Static,
            ModelKind::Embedding,
            ModelState::Ready,
            i64::from(STATIC_DIMENSIONS),
            &[64, 128],
        ),
        catalog_model(
            MODEL_ENCODER_EN_1,
            ModelLevel::Encoder,
            ModelKind::Embedding,
            ModelState::Ready,
            i64::from(ENCODER_DIMENSIONS),
            &[],
        ),
        catalog_model(
            MODEL_ENCODER_EN_2,
            ModelLevel::Encoder,
            ModelKind::Embedding,
            ModelState::Registering,
            i64::from(ENCODER_DIMENSIONS),
            &[],
        ),
        catalog_model(
            MODEL_CROSS_ENCODER_EN_1,
            ModelLevel::Encoder,
            ModelKind::CrossEncoder,
            ModelState::Ready,
            1,
            &[],
        ),
    ];
    if provider {
        models.push(catalog_model(
            PROVIDER_MODEL_GEN4,
            ModelLevel::Provider,
            ModelKind::Embedding,
            ModelState::Ready,
            1024,
            &[],
        ));
    }
    models
}

/// The node's catalog, with inference threads and without encrypted fields.
fn context<'a>(models: &'a [CatalogModel], encrypted: &'a [String]) -> EmbedContext<'a> {
    EmbedContext {
        models,
        provider_configured: models.iter().any(|m| m.level == ModelLevel::Provider),
        inference_threads: true,
        encrypted_paths: encrypted,
    }
}

fn auto_field(model: &str) -> Document {
    Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "body")
        .with("model", model)
        .with("modality", MODALITY_TEXT)
}

fn vector_with(field: Document, ctx: &EmbedContext<'_>) -> Result<Document, DefinitionError> {
    VectorDefinition::parse_with(&vector_def(vec![field]), ctx).map(|d| d.normalized())
}

fn invalid(message: &str) -> DefinitionError {
    DefinitionError::Invalid(message.to_owned())
}

fn first_field(def: &Document) -> Document {
    match def.get("fields") {
        Some(Value::Array(items)) => match items.first() {
            Some(Value::Document(d)) => d.clone(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_catalog_model_fills_dimensions_similarity_and_float_quantization() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let got =
        first_field(&vector_with(auto_field(MODEL_STATIC_MULTILINGUAL_1), &ctx).expect("valid"));
    // The static model's vectors are not normalized: the field takes `cosine`, the similarity its
    // original pipeline declares (026 `contracts/embed-index.md`).
    let want = auto_field(MODEL_STATIC_MULTILINGUAL_1)
        .with("numDimensions", STATIC_DIMENSIONS)
        .with("similarity", "cosine")
        .with("quantization", Quantization::Float.name());
    assert_eq!(got, want);
    let encoder = first_field(&vector_with(auto_field(MODEL_ENCODER_EN_1), &ctx).expect("valid"));
    assert_eq!(encoder.get("similarity"), Some(&Value::from("dotProduct")), "normalized");
    // The alias of the default model resolves to the model it names.
    assert!(vector_with(auto_field(MODEL_DEFAULT), &ctx).is_ok());
    // A Matryoshka dimension of the model is taken; one the model lacks is refused with the ones it has.
    let short = auto_field(MODEL_STATIC_MULTILINGUAL_1).with("numDimensions", 128);
    assert_eq!(
        first_field(&vector_with(short, &ctx).expect("valid")).get("numDimensions"),
        Some(&Value::Int32(128))
    );
    let wrong = auto_field(MODEL_STATIC_MULTILINGUAL_1).with("numDimensions", 100);
    assert_eq!(
        vector_with(wrong, &ctx),
        Err(invalid(&format!(
            "numDimensions 100 for autoEmbed path \"body\" is not supported by model {MODEL_STATIC_MULTILINGUAL_1}. Supported values: [64, 128, 256]."
        )))
    );
}

/// 026 `contracts/embed-index.md`: the definition the catalog stores pins the similarity of a field
/// of a model whose vectors are not normalized, so the segments and the queries that read it
/// without the catalog score with `cosine`; a field of a normalized model or one that names its
/// similarity is kept as given.
#[test]
fn the_stored_definition_pins_cosine_for_a_model_that_does_not_normalize() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let pinned =
        |field: Document| first_field(&pin_dimensions(&vector_def(vec![field]), true, &ctx));
    let got = pinned(auto_field(MODEL_DEFAULT));
    assert_eq!(got.get("similarity"), Some(&Value::from("cosine")));
    assert_eq!(got.get("numDimensions"), Some(&Value::Int32(STATIC_DIMENSIONS)));
    let given = pinned(auto_field(MODEL_STATIC_MULTILINGUAL_1).with("similarity", "euclidean"));
    assert_eq!(given.get("similarity"), Some(&Value::from("euclidean")));
    let binary = pinned(auto_field(MODEL_STATIC_MULTILINGUAL_1).with("quantization", "binary"));
    assert_eq!(binary.get("similarity"), None, "binary keeps its documented default");
    assert_eq!(pinned(auto_field(MODEL_ENCODER_EN_1)).get("similarity"), None);
    // The pinned similarity holds whatever the catalog says when the definition is read again.
    let normalized: Vec<CatalogModel> =
        models.iter().map(|m| CatalogModel { normalized: true, ..m.clone() }).collect();
    let later = context(&normalized, &[]);
    let stored = vector_with(got, &later).expect("valid");
    assert_eq!(first_field(&stored).get("similarity"), Some(&Value::from("cosine")));
}

/// The stored definition of a `search` index pins the dimensions of each automatic embedding field
/// of its mappings, at any depth and in a list of types; other fields, and a field whose model the
/// catalog does not list, are kept as given.
#[test]
fn the_stored_search_definition_pins_its_auto_embed_fields_at_any_depth() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let earlier = ty(TYPE_AUTO_EMBED_VECTOR)
        .with("model", MODEL_ENCODER_EN_1)
        .with("modality", MODALITY_TEXT)
        .with("sourceField", "body");
    let unknown = search_auto("not-a-model");
    let def = mappings(
        Document::new()
            .with("body", search_auto(MODEL_STATIC_MULTILINGUAL_1))
            .with("v", earlier.clone())
            .with("meta", ty("document").with("fields", Document::new().with("x", unknown.clone())))
            .with(
                "both",
                Value::Array(vec![search_auto(MODEL_ENCODER_EN_1).into(), ty("string").into()]),
            ),
    );
    let pinned = pin_dimensions(&def, false, &ctx);
    let fields = |d: &Document| match d.get("mappings") {
        Some(Value::Document(m)) => match m.get("fields") {
            Some(Value::Document(f)) => f.clone(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let got = fields(&pinned);
    let want_body = search_auto(MODEL_STATIC_MULTILINGUAL_1)
        .with("numDimensions", STATIC_DIMENSIONS)
        .with("similarity", "cosine");
    assert_eq!(got.get("body"), Some(&Value::Document(want_body)));
    let want_v = earlier.with("numDimensions", ENCODER_DIMENSIONS);
    assert_eq!(got.get("v"), Some(&Value::Document(want_v)));
    let want_meta = ty("document").with("fields", Document::new().with("x", unknown));
    assert_eq!(got.get("meta"), Some(&Value::Document(want_meta)));
    let want_both = Value::Array(vec![
        search_auto(MODEL_ENCODER_EN_1).with("numDimensions", ENCODER_DIMENSIONS).into(),
        ty("string").into(),
    ]);
    assert_eq!(got.get("both"), Some(&want_both));
    // Read as a `vectorSearch` definition, the mappings are not its fields: nothing changes.
    assert_eq!(pin_dimensions(&def, true, &ctx), def);
    // And a `search` definition has no `fields` list of vector fields to pin.
    let listed = vector_def(vec![auto_field(MODEL_ENCODER_EN_1), Document::new()]);
    assert_eq!(pin_dimensions(&listed, false, &ctx), listed);
    // A `vector` field is kept; the earlier `text` form is pinned; given dimensions are kept.
    let vector = ty("vector").with("path", "v").with("numDimensions", 3);
    let text = ty(TYPE_TEXT).with("path", "body").with("model", MODEL_ENCODER_EN_1);
    let sized = auto_field(MODEL_ENCODER_EN_1).with("numDimensions", ENCODER_DIMENSIONS);
    let listed = vector_def(vec![vector.clone(), text.clone(), sized.clone()]);
    let want = vector_def(vec![vector, text.with("numDimensions", ENCODER_DIMENSIONS), sized]);
    assert_eq!(pin_dimensions(&listed, true, &ctx), want);
    // A field the parser refuses is kept as given.
    let bad = auto_field(MODEL_ENCODER_EN_1).with("numDimensions", "many");
    let bad_def = vector_def(vec![bad]);
    assert_eq!(pin_dimensions(&bad_def, true, &ctx), bad_def);
}

#[test]
fn each_quantization_has_its_default_similarity_and_others_are_refused() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    for (q, similarity) in [
        (Quantization::Float, "dotProduct"),
        (Quantization::Scalar, "dotProduct"),
        (Quantization::Binary, "euclidean"),
        (Quantization::BinaryNoRescore, "euclidean"),
    ] {
        let field = auto_field(MODEL_ENCODER_EN_1).with("quantization", q.name());
        let got = first_field(&vector_with(field, &ctx).expect("valid"));
        assert_eq!(got.get("similarity"), Some(&Value::from(similarity)), "{q:?}");
        assert_eq!(got.get("quantization"), Some(&Value::from(q.name())), "{q:?}");
    }
    let given =
        auto_field(MODEL_ENCODER_EN_1).with("quantization", "binary").with("similarity", "cosine");
    let got = first_field(&vector_with(given, &ctx).expect("valid"));
    assert_eq!(got.get("similarity"), Some(&Value::from("cosine")));
    let p = "\"fields[0].";
    let bad = auto_field(MODEL_ENCODER_EN_1).with("quantization", "none");
    assert_eq!(
        vector_with(bad, &ctx).expect_err("refused").message(""),
        format!("{p}quantization\" must be one of [binary, binaryNoRescore, float, scalar]")
    );
    let bad = auto_field(MODEL_ENCODER_EN_1).with("similarity", "nope");
    assert_eq!(
        vector_with(bad, &ctx).expect_err("refused").message(""),
        format!("{p}similarity\" must be one of [cosine, dotProduct, euclidean]")
    );
    let bad = auto_field(MODEL_ENCODER_EN_1).with("foo", 1);
    assert_eq!(
        vector_with(bad, &ctx).expect_err("refused").message(""),
        "\"fields[0]\" unrecognized field \"foo\". Expected fields are: hnswOptions, indexingMethod, modality, model, \
         numDimensions, path, quantization, similarity, type"
    );
}

#[test]
fn the_model_must_be_in_the_catalog_ready_and_an_embedding_model() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let missing = "teseladb/nope";
    assert_eq!(
        vector_with(auto_field(missing), &ctx),
        Err(invalid(&format!("embedding model not found: {missing}")))
    );
    assert_eq!(
        vector_with(auto_field("acme/own-model"), &ctx),
        Err(invalid("embedding model not found: acme/own-model"))
    );
    assert_eq!(
        vector_with(auto_field(MODEL_ENCODER_EN_2), &ctx),
        Err(invalid(&format!(
            "embedding model not ready: {MODEL_ENCODER_EN_2} is {}",
            ModelState::Registering.name()
        )))
    );
    assert_eq!(
        vector_with(auto_field(MODEL_CROSS_ENCODER_EN_1), &ctx),
        Err(invalid(&format!(
            "embedding model kind mismatch: {MODEL_CROSS_ENCODER_EN_1} is {}",
            ModelKind::CrossEncoder.name()
        )))
    );
    // A model of tier 2 needs the cluster's inference threads; one of tier 1 does not.
    let no_threads = EmbedContext { inference_threads: false, ..context(&models, &[]) };
    assert_eq!(
        vector_with(auto_field(MODEL_ENCODER_EN_1), &no_threads),
        Err(invalid("no inference threads configured"))
    );
    assert!(vector_with(auto_field(MODEL_STATIC_MULTILINGUAL_1), &no_threads).is_ok());
}

#[test]
fn a_provider_model_without_its_provider_is_refused_as_today_and_with_it_takes_its_dimensions() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    // Without the provider: the reference search server's refusal, which `createSearchIndexes` answers with
    // `BadValue` and `updateSearchIndex` takes, the index staying in `BUILDING` (011 T052).
    assert_eq!(
        vector_with(auto_field(PROVIDER_MODEL_GEN4), &ctx),
        Err(DefinitionError::Unsupported(format!(
            "CanonicalModel: {PROVIDER_MODEL_GEN4} not registered yet, supported models are: []"
        )))
    );
    let text = Document::new()
        .with("type", TYPE_TEXT)
        .with("path", "body")
        .with("model", PROVIDER_MODEL_GEN4);
    assert!(matches!(vector_with(text, &ctx), Err(DefinitionError::Unsupported(_))));
    let search = one(
        "body",
        ty(TYPE_AUTO_EMBED).with("model", PROVIDER_MODEL_GEN4).with("modality", MODALITY_TEXT),
    );
    assert!(matches!(Definition::parse_with(&search, &ctx), Err(DefinitionError::Unsupported(_))));
    // With the provider: 1024 dimensions when none are given, one of those the documentation lists otherwise.
    let models = catalog(true);
    let ctx = context(&models, &[]);
    let got = first_field(&vector_with(auto_field(PROVIDER_MODEL_GEN4), &ctx).expect("valid"));
    assert_eq!(got.get("numDimensions"), Some(&Value::Int32(1024)));
    let half = auto_field(PROVIDER_MODEL_GEN4).with("numDimensions", 512);
    assert!(vector_with(half, &ctx).is_ok());
    let odd = auto_field(PROVIDER_MODEL_GEN4).with("numDimensions", 300);
    assert_eq!(
        vector_with(odd, &ctx),
        Err(invalid(&format!(
            "numDimensions 300 for autoEmbed path \"body\" is not supported by model {PROVIDER_MODEL_GEN4}. Supported values: [256, 512, 1024, 2048]."
        )))
    );
    // A name the configured provider does not have is not in the catalog.
    assert_eq!(
        vector_with(auto_field("provider-model-0"), &ctx),
        Err(invalid("embedding model not found: provider-model-0"))
    );
}

#[test]
fn the_earlier_text_form_takes_a_catalog_model_or_the_default_one() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let text = Document::new()
        .with("type", TYPE_TEXT)
        .with("path", "body")
        .with("model", MODEL_ENCODER_EN_1);
    let got = first_field(&vector_with(text, &ctx).expect("valid"));
    assert_eq!(got.get("type"), Some(&Value::from(TYPE_TEXT)));
    assert_eq!(got.get("numDimensions"), Some(&Value::Int32(ENCODER_DIMENSIONS)));
    assert_eq!(got.get("quantization"), Some(&Value::from(Quantization::Float.name())));
    // Without `model`, the reference search server's default model, a provider's.
    let bare = Document::new().with("type", TYPE_TEXT).with("path", "body");
    assert_eq!(
        vector_with(bare, &ctx),
        Err(no_embedding_service(&[teseladb_names::SEARCH_DEFAULT_EMBEDDING_MODEL.to_owned()]))
    );
}

#[test]
fn an_encrypted_field_and_a_modality_other_than_text_are_refused() {
    let models = catalog(false);
    let encrypted = vec!["body".to_owned(), "secret".to_owned()];
    let ctx = context(&models, &encrypted);
    assert_eq!(
        vector_with(auto_field(MODEL_STATIC_MULTILINGUAL_1), &ctx),
        Err(invalid("cannot embed an encrypted field: body"))
    );
    let under = auto_field(MODEL_STATIC_MULTILINGUAL_1).with("path", "secret.text");
    assert_eq!(
        vector_with(under, &ctx),
        Err(invalid("cannot embed an encrypted field: secret.text"))
    );
    let beside = auto_field(MODEL_STATIC_MULTILINGUAL_1).with("path", "bodyText");
    assert!(vector_with(beside, &ctx).is_ok());
    let search = one(
        "body",
        ty(TYPE_AUTO_EMBED)
            .with("model", MODEL_STATIC_MULTILINGUAL_1)
            .with("modality", MODALITY_TEXT),
    );
    assert_eq!(
        Definition::parse_with(&search, &ctx),
        Err(invalid("cannot embed an encrypted field: body"))
    );
    let ctx = context(&models, &[]);
    let image = auto_field(MODEL_STATIC_MULTILINGUAL_1).with("modality", "image");
    assert_eq!(
        vector_with(image, &ctx).expect_err("refused").message(""),
        "\"fields[0].modality\" must be 'text'"
    );
}

/// 026 FR-072 (T202): the errors of an `autoEmbed` field of a `vectorSearch` index that the reference search server
/// 1.79.1 gives in its own words: an unknown field lists the fields it expects, and a vector or automatic embedding
/// field shares its path with no other field.
#[test]
fn auto_embed_definition_errors_are_the_reference_s() {
    let models = catalog(true);
    let ctx = context(&models, &[]);
    let colored = auto_field(PROVIDER_MODEL_GEN4).with("color", "red");
    assert_eq!(
        vector_with(colored, &ctx).expect_err("refused").message(""),
        "\"fields[0]\" unrecognized field \"color\". Expected fields are: hnswOptions, indexingMethod, modality, \
         model, numDimensions, path, quantization, similarity, type"
    );
    let distinct = "\"fields\" Vector and filter fields should have distinct paths";
    let same_vector =
        vector_def(vec![auto_field(PROVIDER_MODEL_GEN4), vector("body", 4, "cosine")]);
    let same_filter = vector_def(vec![
        auto_field(PROVIDER_MODEL_GEN4),
        Document::new().with("type", "filter").with("path", "body"),
    ]);
    for def in [same_vector, same_filter] {
        assert_eq!(
            VectorDefinition::parse_with(&def, &ctx).expect_err("refused").message(""),
            distinct,
            "{def:?}"
        );
    }
    let apart = vector_def(vec![
        auto_field(PROVIDER_MODEL_GEN4),
        Document::new().with("type", "filter").with("path", "genre"),
    ]);
    assert!(VectorDefinition::parse_with(&apart, &ctx).is_ok());
}

fn search_auto(model: &str) -> Document {
    ty(TYPE_AUTO_EMBED).with("model", model).with("modality", MODALITY_TEXT)
}

fn search_error(def: &Document, ctx: &EmbedContext<'_>) -> String {
    Definition::parse_with(def, ctx).expect_err("refused").message("")
}

#[test]
fn an_auto_embed_field_of_a_search_index_embeds_the_field_it_is_mapped_to() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let def = one("body", search_auto(MODEL_STATIC_MULTILINGUAL_1));
    let want = search_auto(MODEL_STATIC_MULTILINGUAL_1)
        .with("numDimensions", STATIC_DIMENSIONS)
        .with("similarity", "cosine")
        .with("quantization", Quantization::Float.name());
    let got = Definition::parse_with(&def, &ctx).expect("valid").normalized();
    assert_eq!(got, normalized_fields(Document::new().with("body", want)));
    // Beside a scalar type of the same path, and inside a `document` field with its dotted path.
    let both = mappings(Document::new().with(
        "body",
        Value::Array(vec![search_auto(MODEL_STATIC_MULTILINGUAL_1).into(), ty("string").into()]),
    ));
    assert!(Definition::parse_with(&both, &ctx).is_ok());
    let nested = one(
        "a",
        ty("document").with("fields", Document::new().with("b", search_auto(MODEL_ENCODER_EN_1))),
    );
    assert!(Definition::parse_with(&nested, &ctx).is_ok());
    let encrypted = vec!["a.b".to_owned()];
    assert_eq!(
        Definition::parse_with(&nested, &context(&models, &encrypted)),
        Err(invalid("cannot embed an encrypted field: a.b"))
    );
    // The earlier form names its source field.
    let earlier = one(
        "v",
        ty(TYPE_AUTO_EMBED_VECTOR)
            .with("model", MODEL_ENCODER_EN_1)
            .with("modality", MODALITY_TEXT)
            .with("sourceField", "body"),
    );
    assert!(Definition::parse_with(&earlier, &ctx).is_ok());
    // The field types the mappings take now name `autoEmbed` first.
    assert_eq!(fields::FIELD_TYPES[0], TYPE_AUTO_EMBED);
}

#[test]
fn a_search_index_with_auto_embed_keeps_the_limits_of_the_type() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let auto = || search_auto(MODEL_STATIC_MULTILINGUAL_1);
    // No `path`: the field's name is its source.
    assert_eq!(
        search_error(&one("body", auto().with("path", "x")), &ctx),
        "\"mappings.fields.body\" unrecognized field \"path\""
    );
    // No dynamic mapping at any level.
    let dynamic = Document::new().with(
        "mappings",
        Document::new().with("dynamic", true).with("fields", Document::new().with("body", auto())),
    );
    assert_eq!(
        search_error(&dynamic, &ctx),
        "\"mappings.dynamic\" must be false in an index with autoEmbed fields"
    );
    let inner = mappings(
        Document::new().with("body", auto()).with("meta", ty("document").with("dynamic", true)),
    );
    assert_eq!(
        search_error(&inner, &ctx),
        "\"mappings.fields.meta.dynamic\" must be false in an index with autoEmbed fields"
    );
    // No `storedSource`.
    let stored = one("body", auto()).with("storedSource", true);
    assert_eq!(
        search_error(&stored, &ctx),
        "\"storedSource\" must not be set in an index with autoEmbed fields"
    );
    // Not inside `embeddedDocuments`.
    let embedded =
        one("items", ty("embeddedDocuments").with("fields", Document::new().with("text", auto())));
    assert_eq!(
        search_error(&embedded, &ctx),
        "\"mappings.fields.items.fields.text\" autoEmbed must not be inside embeddedDocuments"
    );
    // Not in a type set.
    let set = Document::new().with("name", "ts").with("types", Value::Array(vec![auto().into()]));
    let in_set = one("t", ty("string")).with("typeSets", Value::Array(vec![set.into()]));
    assert_eq!(
        search_error(&in_set, &ctx),
        "\"typeSets[0].types[0]\" autoEmbed must not be in a typeSet"
    );
    // One source path in one field only.
    let twice = mappings(
        Document::new().with("body", auto()).with(
            "v",
            ty(TYPE_AUTO_EMBED_VECTOR)
                .with("model", MODEL_STATIC_MULTILINGUAL_1)
                .with("modality", MODALITY_TEXT)
                .with("sourceField", "body"),
        ),
    );
    assert_eq!(
        search_error(&twice, &ctx),
        "\"mappings.fields.v\" source field body is embedded by another autoEmbed field"
    );
    // Not beside `document`, `embeddedDocuments` or `geo` on the same path.
    for other in ["document", "embeddedDocuments", "geo"] {
        let mixed = mappings(
            Document::new().with("body", Value::Array(vec![auto().into(), ty(other).into()])),
        );
        assert_eq!(
            search_error(&mixed, &ctx),
            format!("\"mappings.fields.body\" autoEmbed must not be combined with {other}"),
            "{other}"
        );
    }
}

#[test]
fn without_the_catalog_an_auto_embed_field_of_a_search_index_needs_the_service() {
    let def = one("body", search_auto(PROVIDER_MODEL_GEN4));
    assert_eq!(
        Definition::parse(&def),
        Err(no_embedding_service(&[PROVIDER_MODEL_GEN4.to_owned()]))
    );
    let p = "\"userCommand.indexes[0].";
    assert_eq!(
        error(&one("body", ty(TYPE_AUTO_EMBED))),
        format!("{p}mappings.fields.body.model\" is required")
    );
    assert_eq!(
        error(&one("body", ty(TYPE_AUTO_EMBED).with("model", PROVIDER_MODEL_GEN4))),
        format!("{p}mappings.fields.body.modality\" is required")
    );
}
