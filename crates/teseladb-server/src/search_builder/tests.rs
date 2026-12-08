//! 026 T093 (FR-028, FR-031, FR-047): the source of the jobs that embed the documents of an index with automatic
//! embedding fields, over a static model file written by the model file's writer.

use teseladb_embed::executor as ex;
use teseladb_embed::query::cut_dimensions;
use teseladb_embed::tokenizer::added::encode;
use teseladb_embed::tokenizer::normalize::BertNormalizer;
use teseladb_embed::tokenizer::settings::{Common, TokenizerSettings};
use teseladb_embed::tokenizer::vocab::build;
use teseladb_embed::weights::descriptor::{
    Descriptor, Kind, Level, ParamValue, Parameter, Pooling,
};
use teseladb_embed::weights::format::DType;
use teseladb_embed::weights::model_writer::{TensorData, write_model};
use teseladb_meta::indexes::SearchModelPin;
use teseladb_search::definition::{AutoEmbedField, AutoEmbedForm};
use teseladb_search::embed_source::{EmbedJob, Progress};
use teseladb_search::segment::manifest::ModelPin;
use teseladb_wire::commands::DocumentEmbedder;
use teseladb_wire::error::{CommandError, EMBEDDING_MODEL_NOT_READY};

use super::{
    DocumentJob, STOP_LOG_EVERY, StopLog, TenantBudget, embed_calls, manifest_pin, with_embedder,
};
use crate::embed_models::LoadedStatic;

pub(crate) const NAME: &str = "acme/static";
const DIMS: u32 = 4;
/// The rows of the test model: `[UNK]` (zeros), `gato`, `negro`, `perro`, `blanco`.
const ROWS: [[i8; 4]; 5] = [[0, 0, 0, 0], [3, 4, 0, 0], [0, 0, 0, 5], [0, 0, 6, 0], [1, 0, 0, 0]];
/// The longest input of the test model, in tokens.
pub(crate) const MAX_TOKENS: u32 = 8;

/// A static model file of the WordPiece pieces of [`ROWS`], four dimensions and a Matryoshka dimension of two, with
/// `prefix` before each document. `origin` makes its SHA-256 its own: the process holds each model once by it.
pub(crate) fn static_file(origin: &str, prefix: &str) -> Vec<u8> {
    let settings = TokenizerSettings::WordPiece {
        common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
        normalizer: BertNormalizer::BERT,
        continuation_prefix: "##",
        max_word_chars: 100,
    };
    let d = Descriptor {
        name: NAME,
        version: 1,
        level: Level::Static,
        kind: Kind::Embedding,
        executor: ex::STATIC_NAME,
        architecture: [Parameter { key: ex::PARAM_SCALE, value: ParamValue::Float(1.0) }]
            .into_iter()
            .chain(settings.parameters())
            .collect(),
        dimensions: DIMS,
        matryoshka_dimensions: vec![2],
        tokenizer: settings.kind(),
        tokenizer_version: 1,
        max_tokens: MAX_TOKENS,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: prefix,
        license: "MIT",
        origin,
    };
    let keys: [(&[u8], u32); 5] =
        [(b"[UNK]", 0), (b"gato", 1), (b"negro", 2), (b"perro", 3), (b"blanco", 4)];
    let vocab = build(&keys).unwrap();
    let rows: Vec<u8> = ROWS.iter().flatten().map(|&v| v as u8).collect();
    let added = encode(&[]);
    let tensors = [
        TensorData { name: ex::TENSOR_EMBEDDINGS, dtype: DType::I8, shape: &[5, 4], bytes: &rows },
        TensorData {
            name: ex::TENSOR_TOKEN_WEIGHTS,
            dtype: DType::U8,
            shape: &[5],
            bytes: &[1; 5],
        },
        TensorData {
            name: ex::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &[vocab.len() as u64],
            bytes: &vocab,
        },
        TensorData {
            name: ex::TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &[added.len() as u64],
            bytes: &added,
        },
    ];
    write_model(&d, &[], &tensors).unwrap()
}

/// The pin of the model of `file`.
fn pin(file: &[u8]) -> SearchModelPin {
    SearchModelPin {
        name: NAME.to_owned(),
        version: 1,
        sha256: file[file.len() - 32..].try_into().unwrap(),
        tokenizer_version: 1,
        chunker_version: teseladb_embed::chunk::CHUNKER_VERSION,
    }
}

fn field(dimensions: Option<i64>) -> AutoEmbedField {
    AutoEmbedField {
        form: AutoEmbedForm::VectorAutoEmbed,
        source: "t".to_owned(),
        model: NAME.to_owned(),
        modality: None,
        dimensions,
        similarity: None,
        quantization: None,
        chunking: None,
        graph: Default::default(),
    }
}

/// The normalized sum of `rows` in their first `dims` dimensions.
fn normalized(rows: &[[i8; 4]], dims: usize) -> Vec<f32> {
    let sum: Vec<f64> =
        (0..dims).map(|d| rows.iter().map(|r| f64::from(r[d])).sum::<f64>()).collect();
    let norm = sum.iter().map(|x| x * x).sum::<f64>().sqrt();
    sum.iter().map(|x| (x / norm) as f32).collect()
}

/// What `job` gives `text` read in steps of `budget` tokens.
fn embed(job: &mut dyn EmbedJob, text: &str, budget: u32) -> Option<Vec<f32>> {
    job.start();
    while job.step(text, budget) == Progress::More {}
    let mut out = Vec::new();
    job.finish(&mut out).then_some(out)
}

/// The vectors the source of `pins` gives `texts` for a field of `dims`, in steps of `budget`.
fn embed_all(
    pins: &[SearchModelPin],
    dims: Option<i64>,
    texts: &[&str],
    budget: u32,
) -> Result<Vec<Option<Vec<f32>>>, CommandError> {
    let mut out = Vec::new();
    with_embedder(None, pins, &mut |e: Option<&mut dyn DocumentEmbedder<'_>>| {
        let e = e.expect("the server embeds");
        let mut job = e.job(&field(dims));
        out = texts.iter().map(|t| embed(&mut *job, t, budget)).collect();
        Ok(())
    })?;
    Ok(out)
}

/// 026 FR-028, FR-031: a document's text is embedded with the table of the model the index pins, the same vector with
/// any step budget, and an index of a Matryoshka dimension takes the first ones normalized again.
#[test]
fn a_document_is_embedded_with_the_pinned_models_table() {
    let file = static_file("documents", "");
    let _held = LoadedStatic::from_file(file.clone()).unwrap();
    let pins = [pin(&file)];
    let whole = normalized(&[ROWS[1], ROWS[2]], 4);
    for budget in [1, 2, 1000] {
        let got =
            embed_all(&pins, Some(4), &["Gato negro", "xyz", "perro blanco"], budget).unwrap();
        let want = vec![Some(whole.clone()), None, Some(normalized(&[ROWS[3], ROWS[4]], 4))];
        assert_eq!(got, want, "budget {budget}");
    }
    assert_eq!(embed_all(&pins, None, &["gato negro"], 8).unwrap(), [Some(whole.clone())]);
    let cut = embed_all(&pins, Some(2), &["gato negro"], 8).unwrap();
    assert_eq!(cut, [cut_dimensions(whole, 2, true)]);
    // A text longer than the model is cut at its longest input, not refused.
    let long = format!("{} perro", "gato ".repeat(MAX_TOKENS as usize));
    assert_eq!(embed_all(&pins, Some(4), &[&long], 3).unwrap(), [Some(normalized(&[ROWS[1]], 4))]);
}

/// 026 FR-028: a model with a document prefix embeds the prefix with each document's text.
#[test]
fn the_document_prefix_goes_before_the_text() {
    let file = static_file("prefixed", "perro ");
    let _held = LoadedStatic::from_file(file.clone()).unwrap();
    let got = embed_all(&[pin(&file)], Some(4), &["gato", "gato"], 1).unwrap();
    let want = Some(normalized(&[ROWS[3], ROWS[1]], 4));
    assert_eq!(got, [want.clone(), want]);
}

/// 026 T138 (FR-028, FR-049): a document's job counts what it holds in `teseladb_embed_jobs_bytes` while it lives, as
/// much for a text four times as long (the prefix goes before the text in place, and the text is never copied), and
/// past `--embed-job-memory-bytes` gives the room back before its next text.
#[test]
fn a_documents_job_counts_its_memory_and_keeps_within_the_limit() {
    let file = static_file("job-memory", "perro ");
    let held = LoadedStatic::from_file(file).unwrap();
    let mut job = DocumentJob::of(&held, Some(4)).unwrap();
    let counted = |j: &DocumentJob<'_>| j.inner.as_ref().map_or(0, |i| i.counted);
    assert!(counted(&job) > 0);
    assert!(crate::embed_metrics::jobs_bytes() >= counted(&job));
    let text = "gato negro ".repeat(10_000);
    assert!(embed(&mut job, &text, 2).is_some());
    let long = counted(&job);
    assert!(embed(&mut job, &text.repeat(4), 2).is_some());
    assert_eq!(counted(&job), long, "the job's memory grew with the text");
    assert!(long < crate::cli::EmbedOpts::default().job_memory_bytes);
    // A limit below what it holds: the job gives the room back as the next text starts.
    super::set_job_memory(1);
    job.start();
    super::set_job_memory(0);
    assert!(counted(&job) < long, "{} bytes after the release", counted(&job));
    assert_eq!(embed(&mut job, "gato", 1), Some(normalized(&[ROWS[3], ROWS[1]], 4)));
}

/// 026 FR-031, FR-047: each batch binds the index to the copies of its models and hands one job per field; a model
/// whose copy this process does not hold leaves the batch unapplied with `EmbeddingModelNotReady`.
#[test]
fn a_model_this_process_does_not_hold_is_not_ready() {
    let file = static_file("missing", "");
    let (bindings, _) = embed_calls();
    let mut applied = false;
    let e = with_embedder(None, &[pin(&file)], &mut |_: Option<&mut dyn DocumentEmbedder<'_>>| {
        applied = true;
        Ok(())
    })
    .unwrap_err();
    assert_eq!(e.code.code, EMBEDDING_MODEL_NOT_READY.code, "{}", e.errmsg);
    assert!(e.errmsg.contains(NAME), "{}", e.errmsg);
    assert!(!applied);
    assert!(embed_calls().0 > bindings);
    // Held, the batch runs, and the jobs are counted.
    let _held = LoadedStatic::from_file(file.clone()).unwrap();
    let (_, jobs) = embed_calls();
    assert_eq!(embed_all(&[pin(&file)], Some(4), &["gato"], 4).unwrap().len(), 1);
    assert!(embed_calls().1 > jobs);
}

/// 026 FR-071: the source of a tenant with limits gives the indexer its `maxPassagesPerIndex` and counts the tokens a
/// batch embedded in its bucket; the next batch that embeds waits for what it owes when it takes its first job, and
/// the wait counts as held back. A batch that takes no job (no change, and documents that wait for room under the
/// cap) does not wait.
#[test]
fn a_batch_keeps_to_the_tenant_limits_of_the_embeddings() {
    let file = static_file("budget", "");
    let _held = LoadedStatic::from_file(file.clone()).unwrap();
    let limiter = crate::tenant_limits::TenantLimiter::default();
    let budget = |cap| TenantBudget { limiter: &limiter, tenant: 7, rate: 1_000, cap };
    let mut seen = None;
    with_embedder(Some(budget(Some(9))), &[pin(&file)], &mut |e: Option<
        &mut dyn DocumentEmbedder<'_>,
    >| {
        let e = e.expect("the server embeds");
        seen = Some(e.passage_cap());
        // A batch embeds about a second of the tenant's tokens; the documents after wait for the next one.
        assert_eq!(e.token_room(), Some(1_000));
        // 1 100 tokens at 1 000 a second: the bucket held one second, 100 ms of tokens are owed.
        e.spent(1_100);
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, Some(Some(9)));
    assert!(limiter.embed_wait(7, limiter.now()) > std::time::Duration::ZERO);
    with_embedder(Some(budget(Some(9))), &[pin(&file)], &mut |_| Ok(())).unwrap();
    assert_eq!(limiter.usage(7).throttled_seconds, 0.0, "a batch without a job does not wait");
    with_embedder(Some(budget(None)), &[pin(&file)], &mut |e: Option<
        &mut dyn DocumentEmbedder<'_>,
    >| {
        let e = e.expect("the server embeds");
        assert_eq!(e.passage_cap(), None);
        assert_eq!(e.token_room(), Some(1_000));
        e.job(&field(None));
        Ok(())
    })
    .unwrap();
    // The second batch waited for the tokens before it ran.
    assert_eq!(limiter.embed_wait(7, limiter.now()), std::time::Duration::ZERO);
    assert!(limiter.usage(7).throttled_seconds > 0.0);
    // Without `embedTokensPerSecond` a batch embeds what it has.
    let uncapped = TenantBudget { limiter: &limiter, tenant: 8, rate: 0, cap: Some(3) };
    with_embedder(Some(uncapped), &[pin(&file)], &mut |e: Option<
        &mut dyn DocumentEmbedder<'_>,
    >| {
        assert_eq!(e.expect("the server embeds").token_room(), None);
        Ok(())
    })
    .unwrap();
}

/// 026 FR-017: the manifest of a segment records the pin the catalog keeps.
#[test]
fn the_manifest_records_the_catalogs_pin() {
    let file = static_file("manifest", "");
    let p = pin(&file);
    assert_eq!(
        manifest_pin(&p),
        ModelPin { name: NAME.to_owned(), version: 1, sha256: Some(p.sha256) }
    );
}

/// F018: the builder logs why a pass stops, a new reason at once and the same one every 30 s while it lasts, and
/// again at once after a pass that ended.
#[test]
fn the_builder_logs_why_a_pass_stops_without_flooding_the_log() {
    let t0 = std::time::Instant::now();
    let mut stops = StopLog::default();
    assert!(stops.should_log("search index a of d.c: time out", t0));
    assert!(!stops.should_log("search index a of d.c: time out", t0 + STOP_LOG_EVERY / 2));
    assert!(stops.should_log("search index b of d.c: time out", t0 + STOP_LOG_EVERY / 2));
    assert!(stops.should_log("search index b of d.c: time out", t0 + STOP_LOG_EVERY * 2));
    stops.passed();
    assert!(stops.should_log("search index b of d.c: time out", t0 + STOP_LOG_EVERY * 2));
}
