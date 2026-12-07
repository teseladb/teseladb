//! The import of a static model from safetensors with its `config.json` and its tokenizer (026 T301, FR-089): the
//! dimensions from the configuration and the table of its name, the tokenizer converted as the model file carries it,
//! and each rejection with what it names.

use super::tokenizer_config::Parts;
use crate::convert::static_table::{ConvertError, FloatTable, find_table, quantize};
use crate::convert::tokenizer::Cap;
use crate::executor::STATIC_NAME;
use crate::import::config::{StaticSources, import_static, read_config};
use crate::import::{ImportError, ImportOptions};
use crate::static_model::file::StaticModelFile;
use crate::tokenizer::stream::Scratch;
use crate::weights::descriptor::{Kind, Level, Pooling, TokenizerKind};
use crate::weights::model_file::ModelFile;
use crate::weights::safetensors::SafeTensors;

/// A safetensors file with one float32 table of `rows` × `columns` under `name`.
fn table_file(name: &str, rows: usize, columns: usize, value: impl Fn(usize) -> f32) -> Vec<u8> {
    let data: Vec<u8> = (0..rows * columns).flat_map(|i| value(i).to_le_bytes()).collect();
    let header = format!(
        r#"{{"{name}":{{"dtype":"F32","shape":[{rows},{columns}],"data_offsets":[0,{}]}}}}"#,
        data.len()
    );
    let mut out = (header.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&data);
    out
}

fn table(rows: usize, columns: usize) -> Vec<u8> {
    table_file("embeddings", rows, columns, |i| (i % 5) as f32 / 4.0 - 0.5)
}

const CONFIG: &str =
    r#"{"hidden_dim": 2, "normalize": true, "apply_pca": null, "seq_length": 1000000}"#;

fn options() -> ImportOptions {
    ImportOptions::new("acme/static-test", "MIT", Kind::Embedding)
}

fn tokenizer() -> String {
    Parts { post_processor: "null", truncation: "null", padding: "null", ..Parts::bert() }.json()
}

fn import(
    weights: &[u8],
    config: Option<&str>,
    options: &ImportOptions,
) -> Result<Vec<u8>, ImportError> {
    let tokenizer = tokenizer();
    let sources = StaticSources {
        weights,
        config: config.map(str::as_bytes),
        tokenizer: tokenizer.as_bytes(),
    };
    import_static(&sources, options).map(|imported| {
        assert_eq!(imported.memory_bytes, imported.file.len() as u64);
        imported.file
    })
}

fn refused_naming(result: Result<Vec<u8>, ImportError>, names: &[&str]) -> ImportError {
    let error = result.expect_err("the import is refused");
    let message = error.to_string();
    for name in names {
        assert!(message.contains(name), "{message:?} does not name {name:?}");
    }
    error
}

fn ids(file: &[u8], text: &str) -> Vec<u32> {
    let model = StaticModelFile::read(file).unwrap();
    let tokenizer = model.tokenizer(file).unwrap();
    let mut out = Vec::new();
    tokenizer.encode(text, &mut Scratch::new(), &mut out);
    out
}

#[test]
fn reads_the_dimensions_and_the_normalization_of_the_configuration() {
    let config = read_config(CONFIG.as_bytes()).unwrap();
    assert_eq!(config.dimensions, 2);
    assert_eq!(config.normalize, Some(true));
    assert_eq!(config.cap, Cap::Capped);
    let config = read_config(br#"{"hidden_dim": 8}"#).unwrap();
    assert_eq!((config.dimensions, config.normalize), (8, None));
}

#[test]
fn imports_a_static_model_with_its_configuration() {
    let file = import(&table(7, 2), Some(CONFIG), &options()).unwrap();
    let model = ModelFile::parse(&file).unwrap();
    let d = model.descriptor();
    assert_eq!((d.level, d.kind, d.executor), (Level::Static, Kind::Embedding, STATIC_NAME));
    assert_eq!(d.dimensions, 2);
    assert!(d.normalize);
    assert_eq!(d.tokenizer, TokenizerKind::WordPiece);
    assert_eq!(d.pooling, Pooling::Mean);
    assert_eq!(d.name, "acme/static-test");
    assert!(d.origin.starts_with("sha256:"));
    // The tokenizer of the file cuts as the static model's reference: no special tokens, the unknown token dropped.
    assert_eq!(ids(&file, "Hola mundos"), [4, 5, 6]);
    assert_eq!(ids(&file, "hola zzz"), [4]);
}

#[test]
fn without_a_configuration_the_table_gives_the_dimensions() {
    for name in ["embeddings", "embedding.weight"] {
        let weights = table_file(name, 7, 3, |i| i as f32 - 10.0);
        let file = import(&weights, None, &options()).unwrap();
        let d = ModelFile::parse(&file).unwrap().descriptor().clone();
        assert_eq!(d.dimensions, 3, "{name}");
        assert!(!d.normalize);
        // A plain tokenizer keeps the unknown token.
        assert_eq!(ids(&file, "hola zzz"), [4, 1]);
    }
    let normalized = ImportOptions { normalize: true, ..options() };
    let file = import(&table(7, 2), None, &normalized).unwrap();
    assert!(ModelFile::parse(&file).unwrap().descriptor().normalize);
}

/// 026 FR-005: a static model of the list keeps the first dimensions its row fixes (the default model keeps 256), with
/// the scale of the cut table; a cut wider than the table, or of none, is refused.
#[test]
fn keeps_the_first_dimensions_the_options_give() {
    let weights = table_file("embeddings", 7, 4, |i| (i % 4) as f32 - 1.0);
    let cut = ImportOptions { dimensions: Some(2), ..options() };
    let file = import(&weights, None, &cut).unwrap();
    let d = ModelFile::parse(&file).unwrap().descriptor().clone();
    assert_eq!(d.dimensions, 2);
    let model = StaticModelFile::read(&file).unwrap();
    let view = model.table(&file).unwrap();
    let parsed = SafeTensors::parse(&weights).unwrap();
    let whole = FloatTable::from_safetensor(find_table(&parsed, None).unwrap()).unwrap();
    let expected = quantize(&whole, 2, None).unwrap();
    assert_eq!(view.scale(), expected.scale());
    for token in 0..7u32 {
        let (row, _) = view.row(token).unwrap();
        assert_eq!(row, &expected.rows()[token as usize * 2..token as usize * 2 + 2]);
    }
    for wide in [Some(0), Some(5)] {
        let options = ImportOptions { dimensions: wide, ..options() };
        refused_naming(import(&weights, None, &options), &["dimensions"]);
    }
}

#[test]
fn the_same_files_give_the_same_bytes() {
    let first = import(&table(7, 2), Some(CONFIG), &options()).unwrap();
    let second = import(&table(7, 2), Some(CONFIG), &options()).unwrap();
    assert_eq!(first, second);
}

#[test]
fn refuses_a_configuration_that_does_not_match_the_table() {
    let wider = r#"{"hidden_dim": 3}"#;
    let error =
        refused_naming(import(&table(7, 2), Some(wider), &options()), &["hidden_dim", "3", "2"]);
    assert!(matches!(error, ImportError::NotStatic(_)));
    let error = refused_naming(
        import(&table(7, 2), Some(r#"{"normalize": true}"#), &options()),
        &["hidden_dim"],
    );
    assert!(matches!(error, ImportError::Config(_)));
    refused_naming(
        import(&table(7, 2), Some(r#"{"hidden_dim": 2, "normalize": 1}"#), &options()),
        &["normalize"],
    );
    assert!(matches!(
        import(&table(7, 2), Some("not json"), &options()),
        Err(ImportError::Config(_))
    ));
}

#[test]
fn refuses_a_table_that_is_not_the_tokenizers() {
    refused_naming(import(&table(6, 2), None, &options()), &["6", "7"]);
    let error = import(&table_file("other", 7, 2, |_| 1.0), None, &options()).unwrap_err();
    assert_eq!(error, ImportError::Table(ConvertError::TableNotFound));
    assert!(matches!(import(b"not safetensors", None, &options()), Err(ImportError::Weights(_))));
    let error = import(
        &table_file("embeddings", 7, 2, |i| if i == 5 { f32::NAN } else { 1.0 }),
        None,
        &options(),
    )
    .unwrap_err();
    assert_eq!(error, ImportError::Table(ConvertError::NotFinite { row: 2, column: 1 }));
}

#[test]
fn a_static_model_gives_embeddings_pooled_by_the_mean() {
    let cross = ImportOptions::new("acme/static-test", "MIT", Kind::CrossEncoder);
    let error = refused_naming(import(&table(7, 2), None, &cross), &["CrossEncoder"]);
    assert!(matches!(error, ImportError::NotStatic(_)));
    let first = ImportOptions { pooling: Pooling::First, ..options() };
    refused_naming(import(&table(7, 2), None, &first), &["First"]);
}

#[test]
fn sizes_over_the_limits_of_a_static_model_are_refused_with_the_limit() {
    let error = import(&table(7, 4097), None, &options()).unwrap_err();
    assert!(matches!(error, ImportError::Limit { value: 4097, limit: 4096, .. }), "{error}");
    let long = ImportOptions { max_tokens: 16_385, ..options() };
    let error = import(&table(7, 2), None, &long).unwrap_err();
    assert!(matches!(error, ImportError::Limit { value: 16_385, limit: 16_384, .. }), "{error}");
    let none = ImportOptions { max_tokens: 0, ..options() };
    let error = import(&table(7, 2), None, &none).unwrap_err();
    assert!(matches!(error, ImportError::Limit { value: 0, limit: 16_384, .. }), "{error}");
    let error =
        import(&table_file("embeddings", 1_000_001, 1, |_| 1.0), None, &options()).unwrap_err();
    assert!(
        matches!(error, ImportError::Limit { value: 1_000_001, limit: 1_000_000, .. }),
        "{error}"
    );
}

#[test]
fn asking_to_quantize_a_static_model_warns_and_writes_the_same_file() {
    let tokenizer = tokenizer();
    let weights = table(7, 2);
    let sources =
        StaticSources { weights: &weights, config: None, tokenizer: tokenizer.as_bytes() };
    let plain = import_static(&sources, &options()).unwrap();
    assert!(plain.warnings.is_empty());
    let asked = ImportOptions { quantize: crate::import::Quantize::Dynamic, ..options() };
    let quantized = import_static(&sources, &asked).unwrap();
    assert_eq!(quantized.file, plain.file);
    assert_eq!(quantized.warnings.len(), 1);
    assert!(quantized.warnings[0].contains("--quantize"), "{:?}", quantized.warnings);
}

#[test]
fn refuses_a_tokenizer_the_static_model_does_not_run() {
    let tokenizer =
        Parts { model: r#"{"type": "BPE", "vocab": {}, "merges": []}"#, ..Parts::bert() }.json();
    let weights = table(7, 2);
    let sources =
        StaticSources { weights: &weights, config: None, tokenizer: tokenizer.as_bytes() };
    let error = import_static(&sources, &options()).unwrap_err();
    assert!(matches!(error, ImportError::Tokenizer(_)));
    assert!(error.to_string().contains("BPE"), "{error}");
}
