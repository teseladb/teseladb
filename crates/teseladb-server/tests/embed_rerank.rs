//! 026 T325 (FR-086, FR-088, `contracts/rerank.md`): `$rerank` with a cross encoder of the catalog scores its pairs on
//! the inference threads of the node.
//!
//! - The pairs go to the queue of queries as one job, and the scores come back in the order of the texts, as the
//!   model's graph gives them for the pair written in its template, with the tokens of the pairs.
//! - A full queue of queries answers `EmbeddingInferenceUnavailable`, and so do threads that stopped.
//! - Past `maxTimeMS` the call answers `MaxTimeMSExpired`, and the job it left is cancelled between two nodes of its
//!   graph.
//! - The tenant's `embedTokensPerSecond` refuses a tenant that owes tokens before anything is scored
//!   (`EmbeddingQuotaExceeded`), and counts the tokens of the pairs scored.
#![cfg(target_os = "linux")]

#[path = "common/graph_model.rs"]
mod graph_model;
/// The writer of the graph format of the importer's tests.
#[path = "../../teseladb-embed/src/import/tests/onnx.rs"]
#[allow(dead_code)]
mod onnx;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use teseladb_embed::encoder::cross::{PairInput, PairTruncation, encode_pair};
use teseladb_embed::encoder::input::{Prefixes, TextTokenizer, WithSpecialTokens};
use teseladb_embed::tokenizer::stream::Scratch;
use teseladb_server::embed_prepare::{self, ModelBytes, PreparedGraph};
use teseladb_server::embed_rerank::{CrossEncoder, Limits, Quota, score, score_within_quota};
use teseladb_server::inference_pool::{InferencePool, JobFailure, PoolOpts, QueueKind, Submission};
use teseladb_server::tenant_limits::TenantLimiter;
use teseladb_wire::error::{
    EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_QUOTA_EXCEEDED, INTERRUPTED, MAX_TIME_MS_EXPIRED,
};

/// The cross encoder of the tests.
const MODEL: &str = "acme/cross";
/// The tenant of the calls.
const TENANT: u32 = 7;
/// How long a pool may take to settle.
const SETTLE: Duration = Duration::from_secs(60);
/// The start token of the test tokenizer.
const START: u32 = 1;
/// Its end token, also between the two texts of a pair.
const END: u32 = 2;

/// One token per byte, `4 + byte % 90`, as the importer's tokenizer of the test model.
struct Bytes;

impl TextTokenizer for Bytes {
    fn encode(&self, text: &str, max_tokens: usize, _: &mut Scratch, out: &mut Vec<u32>) -> bool {
        out.extend(text.bytes().take(max_tokens).map(|b| 4 + u32::from(b) % 90));
        text.len() > max_tokens
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&[], &[])
    }
}

fn tokenizer() -> WithSpecialTokens<Bytes> {
    WithSpecialTokens { tokenizer: Bytes, before: vec![START], after: vec![END] }
}

/// The prepared cross encoder, once for the binary.
fn prepared() -> Arc<PreparedGraph> {
    static PREPARED: OnceLock<Arc<PreparedGraph>> = OnceLock::new();
    Arc::clone(PREPARED.get_or_init(|| {
        let file = graph_model::cross_file(MODEL);
        let cpu = teseladb_infer_ops::cpu::detected_cpu();
        embed_prepare::prepare(ModelBytes::Heap(file), cpu).expect("prepared")
    }))
}

fn model() -> CrossEncoder {
    CrossEncoder { name: MODEL.to_owned(), prepared: prepared(), tokenizer: Arc::new(tokenizer()) }
}

fn pool(threads: usize, queue_jobs: usize) -> Arc<InferencePool> {
    let opts = PoolOpts { threads, queue_jobs, ..PoolOpts::default() };
    InferencePool::start(&opts, None).expect("threads")
}

fn limits(max_time: Option<Duration>) -> Limits {
    let now = Instant::now();
    let max_until = max_time.map(|t| now + t);
    Limits { max_until, until: max_until.unwrap_or(now + SETTLE), cancel: None }
}

/// Waits until the pool has nothing queued and no thread busy.
fn quiet(p: &InferencePool) {
    let end = Instant::now() + SETTLE;
    while p.busy_threads() > 0 || p.queue_depth(QueueKind::Query) > 0 {
        assert!(Instant::now() < end, "the pool settles");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A job that holds its thread until `release` sends, and says on `started` that it began.
fn holder(started: mpsc::Sender<()>, release: mpsc::Receiver<()>) -> Submission {
    Submission {
        queue: QueueKind::Query,
        tenant: TENANT,
        model: "holder".to_owned(),
        job: Box::new(move |_| {
            let _ = started.send(());
            let _ = release.recv_timeout(SETTLE);
            Ok(())
        }),
    }
}

/// The ids of the pair `query`, `text` as the model's template writes them.
fn pair_ids(query: &str, text: &str) -> Vec<u32> {
    let max_tokens = prepared().with_model(|m| m.max_tokens()) as usize;
    let t = tokenizer();
    let input = PairInput {
        tokenizer: &t,
        prefixes: Prefixes { query: "", document: "" },
        max_tokens,
        truncation: PairTruncation::LongestFirst,
    };
    let mut out = Vec::new();
    encode_pair(&input, query, text, &mut Scratch::new(), &mut out).expect("the pair");
    out
}

const QUERY: &str = "what eats mice";
const TEXTS: [&str; 4] =
    ["cats", "the owl hunts mice at night", "a snake", "foxes eat mice, voles and rabbits"];

#[test]
fn the_pairs_are_scored_on_an_inference_thread_in_the_order_of_the_texts() {
    let p = pool(2, 0);
    let got = score(&p, TENANT, &model(), QUERY, &TEXTS, &limits(None)).expect("scored");
    assert_eq!(got.scores.len(), TEXTS.len());
    let mut tokens = 0;
    for (text, s) in TEXTS.iter().zip(&got.scores) {
        let ids = pair_ids(QUERY, text);
        tokens += ids.len() as u64;
        let want = graph_model::cross_score(&ids);
        assert!((s - want).abs() <= 1e-4 * want.abs().max(1.0), "{text}: {s} against {want}");
    }
    assert_eq!(got.tokens, tokens, "the tokens of the pairs, the special ones included");
    quiet(&p);
    assert_eq!(p.jobs(MODEL, QueueKind::Query), 1, "one job of the queue of queries");
    assert_eq!(p.jobs(MODEL, QueueKind::Indexing), 0);
    let none = score(&p, TENANT, &model(), QUERY, &[], &limits(None)).expect("nothing");
    assert!(none.scores.is_empty() && none.tokens == 0);
    quiet(&p);
    assert_eq!(p.jobs(MODEL, QueueKind::Query), 1, "no texts, no job");
}

#[test]
fn a_full_queue_of_queries_answers_unavailable() {
    let p = pool(1, 1);
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    assert!(p.submit(holder(started_tx.clone(), release_rx)).is_ok());
    started.recv_timeout(SETTLE).expect("the thread holds");
    let (_, idle) = mpsc::channel();
    assert!(p.submit(holder(started_tx, idle)).is_ok(), "the queue's one place");
    let e = score(&p, TENANT, &model(), QUERY, &TEXTS, &limits(None)).expect_err("a full queue");
    assert_eq!(e.code.code, EMBEDDING_INFERENCE_UNAVAILABLE.code, "{e:?}");
    assert!(e.errmsg.contains("full"), "{}", e.errmsg);
    release.send(()).expect("released");
}

#[test]
fn past_max_time_ms_the_call_expires_and_its_job_is_cancelled() {
    let p = pool(1, 0);
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    assert!(p.submit(holder(started_tx, release_rx)).is_ok());
    started.recv_timeout(SETTLE).expect("the thread holds");
    let short = limits(Some(Duration::from_millis(50)));
    let e = score(&p, TENANT, &model(), QUERY, &TEXTS, &short).expect_err("past maxTimeMS");
    assert_eq!(e.code.code, MAX_TIME_MS_EXPIRED.code, "{e:?}");
    release.send(()).expect("released");
    quiet(&p);
    assert_eq!(p.failed(MODEL, JobFailure::Budget), 1, "the job left behind stops on its budget");
    // The operation's own cancellation stops the job too.
    let cancel = Arc::new(AtomicBool::new(true));
    let cancelled = Limits { cancel: Some(Arc::clone(&cancel)), ..limits(Some(SETTLE)) };
    let e = score(&p, TENANT, &model(), QUERY, &TEXTS, &cancelled).expect_err("cancelled");
    assert_eq!(e.code.code, INTERRUPTED.code, "{e:?}");
    cancel.store(false, Ordering::Release);
    quiet(&p);
    assert_eq!(p.failed(MODEL, JobFailure::Budget), 2);
}

#[test]
fn the_tenants_tokens_are_checked_before_and_counted_after() {
    let p = pool(1, 0);
    let limiter = TenantLimiter::default();
    let quota = Quota { limiter: &limiter, rate: 1, tenant_name: "t7" };
    let pairs = (QUERY, &TEXTS[..]);
    let got =
        score_within_quota(&p, TENANT, &model(), pairs, &limits(None), &quota).expect("first");
    assert!(got.tokens > 1);
    assert!(
        limiter.embed_wait(TENANT, limiter.now()) > Duration::from_secs(1),
        "the tokens counted"
    );
    // The job answers before its thread counts it: the count is read once the pool is at rest.
    quiet(&p);
    let jobs = p.jobs(MODEL, QueueKind::Query);
    let e = score_within_quota(&p, TENANT, &model(), pairs, &limits(None), &quota)
        .expect_err("a tenant that owes tokens");
    assert_eq!(e.code.code, EMBEDDING_QUOTA_EXCEEDED.code, "{e:?}");
    assert!(e.errmsg.contains("t7"), "{}", e.errmsg);
    quiet(&p);
    assert_eq!(p.jobs(MODEL, QueueKind::Query), jobs, "nothing scored for a refused tenant");
    // Another tenant, and a tenant without a limit, are not refused.
    let free = Quota { rate: 0, ..quota };
    assert!(score_within_quota(&p, TENANT, &model(), pairs, &limits(None), &free).is_ok());
    assert!(score_within_quota(&p, TENANT + 1, &model(), pairs, &limits(None), &quota).is_ok());
}
