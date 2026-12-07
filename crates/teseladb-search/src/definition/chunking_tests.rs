//! 026 T129 (FR-017, FR-022, FR-030, `contracts/chunking.md`): `chunking` in an `autoEmbed` field, with its
//! strategy, its parameters and their defaults, its limits, its errors and the chunker version the stored definition
//! pins.

use teseladb_bson::{Document, Value};
use teseladb_embed::chunk::{
    CHUNKER_VERSION, DEFAULT_MAX_TOKENS, DEFAULT_OVERLAP_TOKENS, FORMAT_HTML, FORMAT_MARKDOWN,
    MIN_MAX_TOKENS, STRATEGY_ARRAY, STRATEGY_FIXED, STRATEGY_SENTENCE, STRATEGY_STRUCTURE,
    UNCAPPED_MODEL_TOKENS,
};
use teseladb_names::{MODEL_ENCODER_EN_1, MODEL_STATIC_MULTILINGUAL_1, PROVIDER_MODEL_GEN4};

use super::{
    MODEL_MAX_TOKENS, auto_field, catalog, context, first_field, invalid, mappings, search_auto,
    vector_def, vector_with,
};
use crate::definition::{
    CatalogModel, Definition, DefinitionError, TYPE_TEXT, VectorDefinition, pin_chunker_version,
};

const STATIC: &str = MODEL_STATIC_MULTILINGUAL_1;

fn int(n: usize) -> Value {
    Value::Int32(i32::try_from(n).expect("a small count"))
}

fn chunking(strategy: &str) -> Document {
    Document::new().with("strategy", strategy)
}

/// The `chunking` the definition shows for `field`, checked against `models`.
fn shown(field: Document, models: &[CatalogModel]) -> Result<Document, DefinitionError> {
    let ctx = context(models, &[]);
    vector_with(field, &ctx).map(|d| match first_field(&d).get("chunking") {
        Some(Value::Document(c)) => c.clone(),
        other => panic!("no chunking shown: {other:?}"),
    })
}

fn with_chunking(model: &str, c: Document) -> Document {
    auto_field(model).with("chunking", c)
}

fn resolved(strategy: &str, max: usize, overlap: usize) -> Document {
    chunking(strategy).with("maxTokens", int(max)).with("overlapTokens", int(overlap))
}

fn version() -> Value {
    Value::Int32(i32::try_from(CHUNKER_VERSION).expect("a small version"))
}

#[test]
fn each_strategy_takes_its_defaults_and_the_chunker_version() {
    let models = catalog(false);
    let fixed = with_chunking(STATIC, chunking(STRATEGY_FIXED));
    let want = resolved(STRATEGY_FIXED, DEFAULT_MAX_TOKENS, DEFAULT_OVERLAP_TOKENS)
        .with("version", version());
    assert_eq!(shown(fixed, &models).expect("valid"), want);
    let sentence = with_chunking(STATIC, chunking(STRATEGY_SENTENCE));
    let want = resolved(STRATEGY_SENTENCE, DEFAULT_MAX_TOKENS, DEFAULT_OVERLAP_TOKENS)
        .with("version", version());
    assert_eq!(shown(sentence, &models).expect("valid"), want);
    // `array` takes no overlap.
    let array = with_chunking(STATIC, chunking(STRATEGY_ARRAY));
    let want = resolved(STRATEGY_ARRAY, DEFAULT_MAX_TOKENS, 0).with("version", version());
    assert_eq!(shown(array, &models).expect("valid"), want);
    // `structure` reads Markdown unless it says HTML.
    let structure = with_chunking(STATIC, chunking(STRATEGY_STRUCTURE));
    let want = resolved(STRATEGY_STRUCTURE, DEFAULT_MAX_TOKENS, DEFAULT_OVERLAP_TOKENS)
        .with("format", FORMAT_MARKDOWN)
        .with("version", version());
    assert_eq!(shown(structure, &models).expect("valid"), want);
    let html = with_chunking(STATIC, chunking(STRATEGY_STRUCTURE).with("format", FORMAT_HTML));
    let got = shown(html, &models).expect("valid");
    assert_eq!(got.get("format"), Some(&Value::String(FORMAT_HTML.to_owned())));
}

#[test]
fn the_defaults_follow_a_model_shorter_than_them() {
    let short = 40;
    let mut models = catalog(false);
    models[0].max_tokens = Some(short);
    let got = shown(with_chunking(STATIC, chunking(STRATEGY_FIXED)), &models).expect("valid");
    // 256 is cut to the model's 40, and the overlap of 32 to half of that.
    let want = resolved(STRATEGY_FIXED, short, short / 2).with("version", version());
    assert_eq!(got, want);
}

#[test]
fn given_parameters_are_kept() {
    let models = catalog(false);
    let c = chunking(STRATEGY_FIXED).with("maxTokens", 100).with("overlapTokens", 0);
    let got = shown(with_chunking(STATIC, c), &models).expect("valid");
    assert_eq!(got, resolved(STRATEGY_FIXED, 100, 0).with("version", version()));
    let c = chunking(STRATEGY_SENTENCE)
        .with("maxTokens", i64::try_from(MODEL_MAX_TOKENS).expect("small"))
        .with("overlapTokens", i64::try_from(MODEL_MAX_TOKENS / 2).expect("small"));
    let got = shown(with_chunking(STATIC, c), &models).expect("the model's length and half");
    assert_eq!(got.get("maxTokens"), Some(&int(MODEL_MAX_TOKENS)));
}

#[test]
fn the_limits_are_refused_with_the_parameter_and_the_limit() {
    let models = catalog(false);
    let refused = |c: Document| shown(with_chunking(STATIC, c), &models).expect_err("refused");
    let too_few = chunking(STRATEGY_FIXED).with("maxTokens", 8);
    assert_eq!(
        refused(too_few),
        invalid(&format!(
            "chunking of body: maxTokens must be between {MIN_MAX_TOKENS} and {MODEL_MAX_TOKENS}, not 8"
        ))
    );
    let past_model = chunking(STRATEGY_FIXED).with("maxTokens", 513);
    assert_eq!(
        refused(past_model),
        invalid(&format!(
            "chunking of body: maxTokens must be between {MIN_MAX_TOKENS} and {MODEL_MAX_TOKENS}, not 513"
        ))
    );
    let overlap = chunking(STRATEGY_SENTENCE).with("maxTokens", 100).with("overlapTokens", 51);
    assert_eq!(
        refused(overlap),
        invalid(
            "chunking of body: overlapTokens must be between 0 and 50, half of maxTokens, not 51"
        )
    );
    let negative = chunking(STRATEGY_FIXED).with("overlapTokens", -1);
    assert!(matches!(refused(negative), DefinitionError::Invalid(_)));
    let array = chunking(STRATEGY_ARRAY).with("overlapTokens", 4);
    assert_eq!(
        refused(array),
        invalid("chunking of body: overlapTokens must be 0 with the array strategy")
    );
    let format = chunking(STRATEGY_FIXED).with("format", FORMAT_HTML);
    assert_eq!(
        refused(format),
        invalid("chunking of body: format is only allowed with the structure strategy")
    );
}

#[test]
fn a_provider_model_has_no_maximum_length_of_its_own() {
    let models = catalog(true);
    let max = i64::try_from(UNCAPPED_MODEL_TOKENS).expect("small");
    let c = chunking(STRATEGY_FIXED).with("maxTokens", max);
    let got = shown(with_chunking(PROVIDER_MODEL_GEN4, c), &models).expect("valid");
    assert_eq!(got.get("maxTokens"), Some(&int(UNCAPPED_MODEL_TOKENS)));
    let c = chunking(STRATEGY_FIXED).with("maxTokens", max + 1);
    assert!(shown(with_chunking(PROVIDER_MODEL_GEN4, c), &models).is_err());
}

#[test]
fn the_shape_of_chunking_is_checked_as_the_other_options() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let error = |c: Value| {
        let def = vector_def(vec![auto_field(STATIC).with("chunking", c)]);
        VectorDefinition::parse_with(&def, &ctx).expect_err("refused").message("")
    };
    assert_eq!(error(Value::String("fixed".into())), "\"fields[0].chunking\" must be a document");
    assert_eq!(
        error(Value::Document(Document::new())),
        "\"fields[0].chunking.strategy\" is required"
    );
    assert_eq!(
        error(Value::Document(chunking("words"))),
        "\"fields[0].chunking.strategy\" must be one of [fixed, sentence, structure, array]"
    );
    assert_eq!(
        error(Value::Document(chunking(STRATEGY_FIXED).with("format", "pdf"))),
        "\"fields[0].chunking.format\" must be one of [markdown, html]"
    );
    assert_eq!(
        error(Value::Document(chunking(STRATEGY_FIXED).with("maxTokens", "many"))),
        "\"fields[0].chunking.maxTokens\" must be an integer"
    );
    assert_eq!(
        error(Value::Document(chunking(STRATEGY_FIXED).with("size", 3))),
        "\"fields[0].chunking\" unrecognized field \"size\""
    );
    // `chunking` is an extension: a wrong shape of it is `BadValue` (`contracts/embed-index.md`), as its limits.
    let kind = |c: Document| {
        let def = vector_def(vec![auto_field(STATIC).with("chunking", c)]);
        VectorDefinition::parse_with(&def, &ctx).expect_err("refused")
    };
    assert!(matches!(kind(Document::new()), DefinitionError::Extension { .. }));
    assert!(matches!(kind(chunking("words")), DefinitionError::Extension { .. }));
    let nested = vector_def(vec![auto_field(STATIC).with("chunking", chunking(STRATEGY_FIXED))])
        .with("nestedRoot", "parts");
    let refused = VectorDefinition::parse_with(&nested, &ctx).expect_err("refused");
    assert!(matches!(refused, DefinitionError::Extension { .. }), "{refused:?}");
    // The earlier form `text` keeps the reference search server's options.
    let text = Document::new().with("type", TYPE_TEXT).with("path", "body");
    let def = vector_def(vec![text.with("chunking", chunking(STRATEGY_FIXED))]);
    assert_eq!(
        VectorDefinition::parse_with(&def, &ctx).expect_err("refused").message(""),
        "\"fields[0]\" unrecognized field \"chunking\""
    );
}

#[test]
fn the_stored_definition_pins_the_chunker_version() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let field = with_chunking(MODEL_ENCODER_EN_1, chunking(STRATEGY_FIXED));
    let raw = vector_def(vec![field.clone(), auto_field(STATIC)]);
    let pinned = pin_chunker_version(&raw);
    let first = first_field(&pinned);
    let want = chunking(STRATEGY_FIXED).with("version", version());
    assert_eq!(first.get("chunking"), Some(&Value::Document(want)));
    assert_eq!(pin_chunker_version(&pinned), pinned, "a pinned version stays");
    // As stored, the definition reads back with its version, with no catalog at hand.
    let read = VectorDefinition::read(&pinned).expect("as stored");
    let c = match &read.fields[0] {
        crate::definition::VectorField::AutoEmbed(a) => a.chunking.expect("its chunking"),
        other => panic!("{other:?}"),
    };
    assert_eq!(c.version, Some(CHUNKER_VERSION));
    // A version this node does not run is refused when the definition is checked.
    let later = chunking(STRATEGY_FIXED).with("version", i64::from(CHUNKER_VERSION) + 1);
    let def = vector_def(vec![with_chunking(STATIC, later)]);
    let msg = VectorDefinition::parse_with(&def, &ctx).expect_err("refused").message("");
    assert_eq!(
        msg,
        format!(
            "chunking of body: chunker version {} is not one this node runs; it runs [{CHUNKER_VERSION}]",
            CHUNKER_VERSION + 1
        )
    );
    // Only the `chunking` of an automatic embedding field is pinned, not a field of that name.
    let plain = mappings(Document::new().with("chunking", Document::new().with("type", "string")));
    assert_eq!(pin_chunker_version(&plain), plain);
}

#[test]
fn an_auto_embed_field_of_a_search_index_takes_chunking_too() {
    let models = catalog(false);
    let ctx = context(&models, &[]);
    let def = mappings(
        Document::new()
            .with("body", search_auto(STATIC).with("chunking", chunking(STRATEGY_SENTENCE))),
    );
    let pinned = pin_chunker_version(&def);
    let Some(Value::Document(m)) = pinned.get("mappings") else { panic!("mappings") };
    let Some(Value::Document(f)) = m.get("fields") else { panic!("fields") };
    let Some(Value::Document(body)) = f.get("body") else { panic!("body") };
    assert_eq!(
        body.get("chunking"),
        Some(&Value::Document(chunking(STRATEGY_SENTENCE).with("version", version())))
    );
    let shown = Definition::parse_with(&def, &ctx).expect("valid").normalized();
    let Some(Value::Document(m)) = shown.get("mappings") else { panic!("mappings") };
    let Some(Value::Document(f)) = m.get("fields") else { panic!("fields") };
    let Some(Value::Document(body)) = f.get("body") else { panic!("body") };
    let want = resolved(STRATEGY_SENTENCE, DEFAULT_MAX_TOKENS, DEFAULT_OVERLAP_TOKENS)
        .with("version", version());
    assert_eq!(body.get("chunking"), Some(&Value::Document(want)));
}
