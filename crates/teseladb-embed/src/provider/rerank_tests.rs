//! The rerank of a provider (026 T326, FR-086, `contracts/provider.md`, «Formas de la API»): the body and the path of
//! `POST <endpoint>/v1/rerank`, the query key, the scores placed by their index, the answers refused whole, and the
//! batches, retries and splits of the client of the embeddings. No network: the tests play the provider's part with
//! the clock as data.

use super::super::retry::FIRST_WAIT_MS;
use super::super::{
    ApiShape, BatchLimits, ClientConfig, IndexError, Job, KeyChoice, Outcome, Reply, ResponseError,
    Step, TextResult,
};
use super::*;

const MODEL: &str = "rerank-a";
const QUERY: &str = "what eats mice";

fn config(max_texts: usize) -> ClientConfig {
    ClientConfig {
        shape: ApiShape::WithMode,
        base_path: "/api/".to_owned(),
        model: MODEL.to_owned(),
        dimensions: 1,
        model_dimensions: 1,
        limits: BatchLimits { max_texts, max_tokens: 100_000 },
        announced: None,
        timeout_ms: 30_000,
    }
}

fn texts(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("text {i}")).collect()
}

/// The score the fake provider gives the text `t`: its number over eight.
fn score_for(t: &str) -> f64 {
    t.trim_start_matches("text ").parse::<f64>().unwrap() / 8.0
}

/// An answer with `scores` at their indexes, last first, and `tokens`.
fn answer(scores: &[(usize, f64)], tokens: u64) -> Vec<u8> {
    let data: Vec<String> = scores
        .iter()
        .rev()
        .map(|(i, s)| format!(r#"{{"relevance_score":{s},"index":{i}}}"#))
        .collect();
    format!(
        r#"{{"object":"list","data":[{}],"model":"{MODEL}","usage":{{"total_tokens":{tokens}}}}}"#,
        data.join(",")
    )
    .into_bytes()
}

fn documents(req: &Request) -> Vec<String> {
    let body = teseladb_json::parse(req.body.as_bytes()).unwrap();
    let docs = body.get(FIELD_DOCUMENTS).unwrap().as_array().unwrap();
    docs.iter().map(|t| t.as_str().unwrap().to_owned()).collect()
}

fn answer_to(req: &Request) -> Vec<u8> {
    let docs = documents(req);
    let scores: Vec<(usize, f64)> =
        docs.iter().enumerate().map(|(i, t)| (i, score_for(t))).collect();
    answer(&scores, docs.len() as u64 * 3)
}

use super::super::client::Request;

#[track_caller]
fn send(job: &mut Job, now: u64) -> Request {
    match job.step(now) {
        Step::Send(r) => r,
        other => panic!("expected a request at {now}, got {other:?}"),
    }
}

fn ok(body: &[u8]) -> Reply<'_> {
    Reply { status: 200, retry_after_ms: None, body }
}

#[track_caller]
fn scores(job: Job) -> (Vec<f64>, u64) {
    match job.finish() {
        Some(Outcome::Embedded { results, tokens }) => {
            (results.iter().map(|r| score_of(r).unwrap()).collect(), tokens)
        }
        other => panic!("expected the scores, got {other:?}"),
    }
}

#[test]
fn a_rerank_posts_the_query_the_texts_and_the_model_with_the_query_key() {
    let mut job = job(config(128), QUERY.to_owned(), texts(3), None);
    let req = send(&mut job, 0);
    assert_eq!(req.path, "/api/v1/rerank");
    assert_eq!(rerank_path(""), RERANK_PATH);
    assert_eq!(req.key, KeyChoice::Query);
    assert_eq!(req.texts, 3);
    let body = teseladb_json::parse(req.body.as_bytes()).unwrap();
    assert_eq!(body.get(FIELD_QUERY).and_then(|v| v.as_str()), Some(QUERY));
    assert_eq!(body.get(FIELD_MODEL).and_then(|v| v.as_str()), Some(MODEL));
    assert_eq!(body.get(FIELD_TRUNCATION), Some(&teseladb_json::Value::Bool(true)));
    assert_eq!(documents(&req), texts(3));
    job.on_reply(0, &ok(&answer_to(&req)));
    assert_eq!(job.step(0), Step::Done);
    let (got, tokens) = scores(job);
    assert_eq!(got, vec![0.0, 0.125, 0.25], "each score in the place its index names");
    assert_eq!(tokens, 9, "the tokens the answer declares");
}

#[test]
fn a_rerank_goes_in_the_batches_of_the_embeddings() {
    let mut job = job(config(2), QUERY.to_owned(), texts(5), None);
    let mut sizes = Vec::new();
    while let Step::Send(req) = job.step(0) {
        sizes.push(req.texts);
        job.on_reply(0, &ok(&answer_to(&req)));
    }
    assert_eq!(sizes, vec![2, 2, 1]);
    let (got, _) = scores(job);
    assert_eq!(got, (0..5).map(|i| f64::from(i) / 8.0).collect::<Vec<_>>());
}

#[test]
fn a_rerank_retries_a_429_and_splits_a_refused_batch() {
    let mut job = job(config(128), QUERY.to_owned(), texts(2), None);
    let req = send(&mut job, 0);
    job.on_reply(0, &Reply { status: 429, retry_after_ms: None, body: b"slow down" });
    assert_eq!(job.step(1), Step::Wait { until_ms: FIRST_WAIT_MS });
    let again = send(&mut job, FIRST_WAIT_MS);
    assert_eq!(again.body, req.body, "the same batch again");
    job.on_reply(FIRST_WAIT_MS, &Reply { status: 400, retry_after_ms: None, body: b"bad" });
    let first = send(&mut job, FIRST_WAIT_MS);
    assert_eq!(documents(&first), vec!["text 0".to_owned()]);
    job.on_reply(FIRST_WAIT_MS, &ok(&answer_to(&first)));
    let second = send(&mut job, FIRST_WAIT_MS);
    job.on_reply(FIRST_WAIT_MS, &Reply { status: 400, retry_after_ms: None, body: b"too long" });
    assert_eq!(documents(&second), vec!["text 1".to_owned()]);
    let Some(Outcome::Embedded { results, .. }) = job.finish() else { panic!("the results") };
    assert_eq!(score_of(&results[0]), Ok(0.0));
    let why = score_of(&results[1]).unwrap_err();
    assert!(why.contains("400") && why.contains("too long"), "{why}");
}

#[test]
fn a_rerank_answer_is_refused_whole_when_a_score_is_wrong() {
    let cases: [(&[u8], ResponseError); 5] = [
        (
            br#"{"data":[{"relevance_score":0.5,"index":0}]}"#,
            ResponseError::Count { got: 1, want: 2 },
        ),
        (
            br#"{"data":[{"relevance_score":0.5,"index":0},{"relevance_score":0.5,"index":0}]}"#,
            ResponseError::RepeatedIndex(0),
        ),
        (
            br#"{"data":[{"relevance_score":0.5,"index":0},{"relevance_score":0.5,"index":2}]}"#,
            ResponseError::BadIndex,
        ),
        (
            br#"{"data":[{"relevance_score":0.5,"index":0},{"relevance_score":"x","index":1}]}"#,
            ResponseError::NotANumber { index: 1 },
        ),
        (br#"{"items":[]}"#, ResponseError::Malformed),
    ];
    for (body, want) in cases {
        assert_eq!(parse_scores(body, 2), Err(want.clone()));
        let mut job = job(config(128), QUERY.to_owned(), texts(2), None);
        let _ = send(&mut job, 0);
        job.on_reply(0, &ok(body));
        assert_eq!(job.finish(), Some(Outcome::Failed(IndexError::BadResponse(want))));
    }
    let huge = br#"{"data":[{"relevance_score":1e999,"index":0}]}"#;
    // A number past the range of f64 is either refused by the reader or read as an infinity the check refuses.
    let refused = parse_scores(huge, 1);
    assert!(
        matches!(refused, Err(ResponseError::NotFinite { index: 0 } | ResponseError::Malformed)),
        "{refused:?}"
    );
    let fine = parse_scores(br#"{"data":[{"relevance_score":-2.5,"index":0}]}"#, 1).unwrap();
    assert_eq!(fine, Scores { scores: vec![-2.5], tokens: 0 });
}

#[test]
fn a_rerank_with_a_deadline_fails_as_unavailable() {
    let mut job = job(config(128), QUERY.to_owned(), texts(1), Some(100));
    let _ = send(&mut job, 0);
    job.on_reply(0, &Reply { status: 503, retry_after_ms: Some(5_000), body: b"busy" });
    match job.finish() {
        Some(Outcome::Failed(IndexError::Unavailable(why))) => {
            assert!(why.contains("503"), "{why}")
        }
        other => panic!("expected unavailable, got {other:?}"),
    }
}

#[test]
fn a_rerank_keeps_the_double_the_provider_wrote() {
    let mut job = job(config(128), QUERY.to_owned(), texts(1), None);
    let _ = send(&mut job, 0);
    let third = 1.0 / 3.0;
    job.on_reply(0, &ok(&answer(&[(0, third)], 1)));
    let (got, _) = scores(job);
    assert_eq!(got, vec![third], "no digit lost to a 32-bit number");
}

#[test]
fn the_score_of_a_result_is_its_score() {
    assert_eq!(score_of(&TextResult::Score(0.5)), Ok(0.5));
    assert!(score_of(&TextResult::Vector(vec![0.5])).is_err());
    assert_eq!(score_of(&TextResult::Rejected("400: no".into())), Err("400: no".to_owned()));
    let body = rerank_body(MODEL, "q \"quoted\"", &["a", "b"]);
    let parsed = teseladb_json::parse(body.as_bytes()).unwrap();
    assert_eq!(parsed.get(FIELD_QUERY).and_then(|v| v.as_str()), Some("q \"quoted\""));
}
