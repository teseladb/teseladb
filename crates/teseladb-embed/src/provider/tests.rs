//! The provider client as a state machine (026 T184, FR-064, `contracts/provider.md`): batches by texts and by tokens,
//! the limits the provider announces, the growing wait of a 429 and of a 5xx, the cut of a late answer, the answers
//! refused whole, the vectors placed by their index, the errors of the whole index, the split of a batch until the
//! rejected text is alone, a redirection that is not followed and the estimate of tokens. No network: the tests play
//! the server's part with the clock as data.

use super::batch::{BYTES_PER_TOKEN, next_batch};
use super::retry::{FIRST_WAIT_MS, MAX_WAIT_MS, retry_after_ms};
use super::shapes::{
    BodySpec, ENCODING_BASE64, FIELD_DIMENSIONS, FIELD_ENCODING_FORMAT, FIELD_INPUT,
    FIELD_INPUT_TYPE, FIELD_MODEL, FIELD_OUTPUT_DIMENSION, FIELD_OUTPUT_DTYPE, FIELD_TRUNCATION,
    INPUT_TYPE_DOCUMENT, INPUT_TYPE_QUERY, OUTPUT_DTYPE_FLOAT, embeddings_path, request_body,
};
use super::*;
use teseladb_json::Value;

const MODEL: &str = "model-a";
const DIMS: u32 = 4;
const BASE_PATH: &str = "/api/";
const TIMEOUT_MS: u64 = 30_000;

fn config(shape: ApiShape) -> ClientConfig {
    ClientConfig {
        shape,
        base_path: BASE_PATH.to_owned(),
        model: MODEL.to_owned(),
        dimensions: DIMS,
        model_dimensions: DIMS,
        limits: BatchLimits { max_texts: 128, max_tokens: 100_000 },
        announced: None,
        timeout_ms: TIMEOUT_MS,
    }
}

fn texts(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("text {i}")).collect()
}

/// The vector the fake provider gives the text `t`: its first bytes, so a vector says which text it is.
fn vector_of(t: &str) -> Vec<f32> {
    let b = t.as_bytes();
    (0..DIMS as usize).map(|i| f32::from(*b.get(i + 5).unwrap_or(&0))).collect()
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8]) -> String {
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(char::from(B64[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn b64_vector(v: &[f32]) -> String {
    base64(&v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>())
}

/// An answer with `vectors` at their indexes, in base64, and `tokens`.
fn answer(vectors: &[(usize, Vec<f32>)], tokens: u64) -> Vec<u8> {
    let data: Vec<String> = vectors
        .iter()
        .map(|(i, v)| {
            format!(r#"{{"object":"embedding","embedding":"{}","index":{i}}}"#, b64_vector(v))
        })
        .collect();
    format!(
        r#"{{"object":"list","data":[{}],"model":"{MODEL}","usage":{{"total_tokens":{tokens}}}}}"#,
        data.join(",")
    )
    .into_bytes()
}

/// The answer the fake provider gives to `req`: a vector per text, in order.
fn answer_to(req: &Request) -> Vec<u8> {
    let body = teseladb_json::parse(req.body.as_bytes()).unwrap();
    let input = body.get(FIELD_INPUT).unwrap().as_array().unwrap();
    let vectors: Vec<(usize, Vec<f32>)> =
        input.iter().enumerate().map(|(i, t)| (i, vector_of(t.as_str().unwrap()))).collect();
    answer(&vectors, input.len() as u64)
}

fn inputs(req: &Request) -> Vec<String> {
    let body = teseladb_json::parse(req.body.as_bytes()).unwrap();
    let input = body.get(FIELD_INPUT).unwrap().as_array().unwrap();
    input.iter().map(|t| t.as_str().unwrap().to_owned()).collect()
}

fn ok(body: &[u8]) -> Reply<'_> {
    Reply { status: 200, retry_after_ms: None, body }
}

fn status(status: u16, body: &[u8]) -> Reply<'_> {
    Reply { status, retry_after_ms: None, body }
}

#[track_caller]
fn send(job: &mut Job, now: u64) -> Request {
    match job.step(now) {
        Step::Send(r) => r,
        other => panic!("expected a request at {now}, got {other:?}"),
    }
}

#[track_caller]
fn embedded(job: Job) -> (Vec<TextResult>, u64) {
    match job.finish() {
        Some(Outcome::Embedded { results, tokens }) => (results, tokens),
        other => panic!("expected the vectors, got {other:?}"),
    }
}

#[track_caller]
fn failed(job: Job) -> IndexError {
    match job.finish() {
        Some(Outcome::Failed(e)) => e,
        other => panic!("expected an error of the index, got {other:?}"),
    }
}

/// Answers every request at once, in order, until the job is done; the sizes of the batches sent.
fn run(job: &mut Job) -> Vec<usize> {
    let mut sizes = Vec::new();
    while let Step::Send(req) = job.step(0) {
        sizes.push(req.texts);
        job.on_reply(0, &ok(&answer_to(&req)));
    }
    assert_eq!(job.step(0), Step::Done);
    sizes
}

#[test]
fn batches_hold_at_most_the_texts_of_the_limit() {
    let mut cfg = config(ApiShape::WithMode);
    cfg.limits.max_texts = 2;
    let all = texts(5);
    let mut job = Job::new(cfg, Mode::Document, all.clone(), None);
    assert_eq!(run(&mut job), vec![2, 2, 1]);
    let (results, tokens) = embedded(job);
    let want: Vec<TextResult> = all.iter().map(|t| TextResult::Vector(vector_of(t))).collect();
    assert_eq!(results, want);
    assert_eq!(tokens, 5, "the tokens each answer declares add up");
}

#[test]
fn batches_hold_at_most_the_estimated_tokens_and_a_long_text_goes_alone() {
    let mut cfg = config(ApiShape::WithMode);
    // 30 bytes are 10 tokens: two texts fit in 25, a third does not.
    cfg.limits.max_tokens = 25;
    let short = "a".repeat(30);
    let long = "b".repeat(300);
    let all = vec![short.clone(), short.clone(), short.clone(), long, short];
    let mut job = Job::new(cfg, Mode::Document, all, None);
    assert_eq!(run(&mut job), vec![2, 1, 1, 1]);
    assert!(matches!(job.finish(), Some(Outcome::Embedded { .. })));
}

#[test]
fn tokens_are_the_utf8_bytes_divided_by_three_rounded_up() {
    assert_eq!(BYTES_PER_TOKEN, 3);
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("abc"), 1);
    assert_eq!(estimate_tokens("abcd"), 2);
    assert_eq!(estimate_tokens("ñ"), 1, "two bytes");
    assert_eq!(estimate_tokens("ñññ"), 2, "six bytes");
    let limits = BatchLimits { max_texts: 10, max_tokens: 3 };
    let t = ["abc", "abcdef", "a", "abcdefghij"];
    assert_eq!(next_batch(&t, 0, limits), 0..2, "1 + 2 tokens fill 3");
    assert_eq!(next_batch(&t, 2, limits), 2..3, "1 + 4 tokens do not fit");
    assert_eq!(next_batch(&t, 3, limits), 3..4, "4 tokens alone");
    assert_eq!(next_batch(&t, 4, limits), 4..4);
}

#[test]
fn the_lesser_of_the_configured_and_the_announced_limits_holds() {
    let configured = BatchLimits { max_texts: 128, max_tokens: 100_000 };
    let announced = BatchLimits { max_texts: 3, max_tokens: 320_000 };
    let used = configured.with_announced(Some(announced));
    assert_eq!(used, BatchLimits { max_texts: 3, max_tokens: 100_000 });
    assert_eq!(configured.with_announced(None), configured);
    let mut cfg = config(ApiShape::Plain);
    cfg.announced = Some(announced);
    let mut job = Job::new(cfg, Mode::Document, texts(7), None);
    assert_eq!(run(&mut job), vec![3, 3, 1]);
}

#[test]
fn a_429_and_a_5xx_are_retried_after_a_growing_wait() {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, texts(3), None);
    let first = send(&mut job, 1_000);
    assert_eq!(job.step(1_000), Step::AwaitReply { deadline_ms: 1_000 + TIMEOUT_MS });
    assert_eq!(job.last_failure(), "");
    job.on_reply(1_010, &status(429, b"slow down"));
    assert_eq!(job.step(1_010), Step::Wait { until_ms: 1_010 + FIRST_WAIT_MS });
    assert!(!job.last_failure().is_empty(), "the retried failure is kept");
    assert_eq!(job.step(1_100), Step::Wait { until_ms: 1_010 + FIRST_WAIT_MS });
    let again = send(&mut job, 1_210);
    assert_eq!(again, first, "the same batch again");
    job.on_reply(1_220, &status(503, b"busy"));
    assert_eq!(job.step(1_220), Step::Wait { until_ms: 1_220 + 2 * FIRST_WAIT_MS });
    let _ = send(&mut job, 1_620);
    job.on_reply(1_630, &status(500, b""));
    assert_eq!(job.step(1_630), Step::Wait { until_ms: 1_630 + 4 * FIRST_WAIT_MS });
    let req = send(&mut job, 2_430);
    job.on_reply(2_440, &ok(&answer_to(&req)));
    assert_eq!(job.step(2_440), Step::Done);
    assert_eq!(job.retries(), 3);
    assert_eq!(job.errors(), 3);
    assert_eq!(embedded(job).0.len(), 3);
}

#[test]
fn the_wait_doubles_up_to_thirty_seconds_and_starts_again_after_an_answer() {
    let mut b = Backoff::new();
    let waits: Vec<u64> = (0..10).map(|_| b.next_wait(None)).collect();
    assert_eq!(waits, [200, 400, 800, 1_600, 3_200, 6_400, 12_800, 25_600, 30_000, 30_000]);
    assert_eq!(b.failures(), 10);
    b.reset();
    assert_eq!(b.next_wait(None), FIRST_WAIT_MS);
    assert_eq!(b.next_wait(Some(5_000)), 5_000, "the provider's wait");
    assert_eq!(b.next_wait(Some(3_600_000)), MAX_WAIT_MS, "up to the longest wait");
    assert_eq!(retry_after_ms("5"), Some(5_000));
    assert_eq!(retry_after_ms(" 0 "), Some(0));
    assert_eq!(retry_after_ms("Wed, 21 Oct 2026 07:28:00 GMT"), None);
    assert_eq!(retry_after_ms("-1"), None);
    assert_eq!(retry_after_ms("  "), None);
}

#[test]
fn the_wait_a_provider_asks_for_is_kept() {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, texts(1), None);
    let _ = send(&mut job, 0);
    job.on_reply(10, &Reply { status: 429, retry_after_ms: Some(7_000), body: b"" });
    assert_eq!(job.step(10), Step::Wait { until_ms: 7_010 });
}

#[test]
fn a_late_answer_is_cut_and_retried() {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, texts(2), None);
    let first = send(&mut job, 100);
    assert_eq!(job.step(100 + TIMEOUT_MS - 1), Step::AwaitReply { deadline_ms: 100 + TIMEOUT_MS });
    job.on_timeout(100 + TIMEOUT_MS);
    let at = 100 + TIMEOUT_MS;
    assert_eq!(job.step(at), Step::Wait { until_ms: at + FIRST_WAIT_MS });
    // An answer to the request that was cut, when none is in flight any more, changes nothing.
    job.on_reply(at + 1, &ok(&answer_to(&first)));
    assert_eq!(job.step(at + 1), Step::Wait { until_ms: at + FIRST_WAIT_MS });
    assert_eq!(send(&mut job, at + FIRST_WAIT_MS), first);
    job.on_reply(at + FIRST_WAIT_MS, &ok(&answer_to(&first)));
    assert_eq!(job.step(at + FIRST_WAIT_MS), Step::Done);
    assert_eq!(job.retries(), 1);
    let mut cut = Job::new(config(ApiShape::WithMode), Mode::Document, texts(2), None);
    let _ = send(&mut cut, 0);
    cut.on_transport_error(5, "connection refused");
    assert_eq!(cut.step(5), Step::Wait { until_ms: 5 + FIRST_WAIT_MS });
    assert_eq!(cut.retries(), 1);
}

#[test]
fn a_query_with_a_deadline_fails_as_unavailable_when_no_answer_can_come() {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Query, texts(1), Some(1_000));
    let _ = send(&mut job, 0);
    assert_eq!(job.step(0), Step::AwaitReply { deadline_ms: 1_000 }, "the job's deadline first");
    job.on_reply(900, &status(503, b"busy"));
    assert_eq!(job.step(900), Step::Done, "the next attempt would start at 1100");
    match failed(job) {
        IndexError::Unavailable(d) => assert!(d.contains("503"), "{d}"),
        other => panic!("{other:?}"),
    }
}

#[track_caller]
fn refused_whole(body: &[u8], texts_in_batch: usize) -> ResponseError {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, texts(texts_in_batch), None);
    let _ = send(&mut job, 0);
    job.on_reply(1, &ok(body));
    assert_eq!(job.step(1), Step::Done);
    assert_eq!(job.errors(), 1, "the refused answer counts");
    match failed(job) {
        IndexError::BadResponse(e) => e,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_answer_with_other_dimensions_is_refused_whole() {
    let body = answer(&[(0, vec![1.0, 2.0, 3.0, 4.0]), (1, vec![1.0, 2.0, 3.0])], 2);
    assert_eq!(refused_whole(&body, 2), ResponseError::Dimensions { index: 1, got: 3 });
}

#[test]
fn an_answer_with_values_that_are_not_numbers_is_refused_whole() {
    let body = br#"{"data":[{"embedding":[1.0,"2",3.0,4.0],"index":0}]}"#;
    assert_eq!(refused_whole(body, 1), ResponseError::NotANumber { index: 0 });
    let body = br#"{"data":[{"embedding":[1.0,null,3.0,4.0],"index":0}]}"#;
    assert_eq!(refused_whole(body, 1), ResponseError::NotANumber { index: 0 });
    let body = answer(&[(0, vec![1.0, f32::NAN, 3.0, 4.0])], 1);
    assert_eq!(refused_whole(&body, 1), ResponseError::NotFinite { index: 0 });
    let body = answer(&[(0, vec![1.0, f32::INFINITY, 3.0, 4.0])], 1);
    assert_eq!(refused_whole(&body, 1), ResponseError::NotFinite { index: 0 });
    let body = br#"{"data":[{"embedding":"AAAA!!","index":0}]}"#;
    assert_eq!(refused_whole(body, 1), ResponseError::NotANumber { index: 0 });
    assert_eq!(refused_whole(b"not json", 1), ResponseError::Malformed);
    assert_eq!(refused_whole(br#"{"data":{}}"#, 1), ResponseError::Malformed);
}

#[test]
fn an_answer_with_fewer_vectors_than_texts_is_refused_whole() {
    let body = answer(&[(0, vector_of("text 0")), (1, vector_of("text 1"))], 3);
    assert_eq!(refused_whole(&body, 3), ResponseError::Count { got: 2, want: 3 });
}

#[test]
fn an_answer_with_a_repeated_or_missing_index_is_refused_whole() {
    let body = answer(&[(0, vector_of("text 0")), (0, vector_of("text 1"))], 2);
    assert_eq!(refused_whole(&body, 2), ResponseError::RepeatedIndex(0));
    let body = answer(&[(0, vector_of("text 0")), (5, vector_of("text 1"))], 2);
    assert_eq!(refused_whole(&body, 2), ResponseError::BadIndex);
    let body = br#"{"data":[{"embedding":[1,2,3,4]}]}"#;
    assert_eq!(refused_whole(body, 1), ResponseError::BadIndex);
}

#[test]
fn vectors_in_another_order_go_to_the_place_of_their_index() {
    let mut job = Job::new(config(ApiShape::Plain), Mode::Document, texts(3), None);
    let _ = send(&mut job, 0);
    let body =
        answer(&[(2, vector_of("text 2")), (0, vector_of("text 0")), (1, vector_of("text 1"))], 9);
    job.on_reply(1, &ok(&body));
    let (results, tokens) = embedded(job);
    let want: Vec<TextResult> = texts(3).iter().map(|t| TextResult::Vector(vector_of(t))).collect();
    assert_eq!(results, want);
    assert_eq!(tokens, 9);
}

#[test]
fn a_list_of_numbers_is_read_as_well_as_base64() {
    let mut job = Job::new(config(ApiShape::Plain), Mode::Document, texts(1), None);
    let _ = send(&mut job, 0);
    let body = br#"{"data":[{"embedding":[0.5,-1,2e0,3],"index":0}],"usage":{"total_tokens":2}}"#;
    job.on_reply(1, &ok(body));
    let (results, tokens) = embedded(job);
    assert_eq!(results, vec![TextResult::Vector(vec![0.5, -1.0, 2.0, 3.0])]);
    assert_eq!(tokens, 2);
}

/// A timeout or a failed connection with nothing in flight changes nothing, and a job with texts left has no outcome.
#[test]
fn a_timeout_without_a_request_in_flight_changes_nothing() {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, texts(3), None);
    job.on_timeout(5);
    job.on_transport_error(5, "reset");
    assert_eq!((job.retries(), job.errors(), job.last_failure()), (0, 0, ""));
    assert!(matches!(job.step(5), Step::Send(_)));
    assert!(job.finish().is_none(), "the texts are not sent yet");
}

/// Base64 that is not whole 32-bit numbers, or whose padding is not at its end or is longer than two, is no vector.
#[test]
fn base64_that_is_not_whole_numbers_is_refused_with_its_index() {
    use super::response::{ResponseError, parse_embeddings};
    let body = |embedding: &str| {
        format!(
            r#"{{"data":[{{"embedding":"{embedding}","index":0}}],"usage":{{"total_tokens":1}}}}"#
        )
    };
    let three_bytes = base64(&[1, 2, 3]);
    for bad in [three_bytes.as_str(), "AAA=AAAA", "A===", "AA*A"] {
        let error = parse_embeddings(body(bad).as_bytes(), 1, 1).unwrap_err();
        assert_eq!(error, ResponseError::NotANumber { index: 0 }, "{bad}");
        assert_eq!(error.to_string(), "NotANumber { index: 0 }");
    }
    let one = base64(&1.5f32.to_le_bytes());
    assert_eq!(parse_embeddings(body(&one).as_bytes(), 1, 1).unwrap().vectors, [vec![1.5f32]]);
}

#[test]
fn a_401_a_403_and_a_404_are_errors_of_the_index_and_not_retried() {
    for code in [401, 403, 404] {
        let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, texts(4), None);
        let _ = send(&mut job, 0);
        job.on_reply(1, &status(code, br#"{"detail":"no access"}"#));
        assert_eq!(job.step(1), Step::Done, "{code}");
        assert_eq!(job.retries(), 0);
        assert_eq!(job.errors(), 1);
        match failed(job) {
            IndexError::Refused { status, detail } => {
                assert_eq!(status, code);
                assert!(detail.contains(&code.to_string()) && detail.contains("no access"));
            }
            other => panic!("{code}: {other:?}"),
        }
    }
}

#[test]
fn another_4xx_splits_the_batch_until_the_rejected_text_is_alone() {
    let all = texts(4);
    let bad = all[2].clone();
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, all.clone(), None);
    let mut sent = Vec::new();
    while let Step::Send(req) = job.step(0) {
        let got = inputs(&req);
        sent.push(got.len());
        if got.contains(&bad) {
            job.on_reply(0, &status(400, b"input too long"));
        } else {
            job.on_reply(0, &ok(&answer_to(&req)));
        }
    }
    assert_eq!(sent, vec![4, 2, 2, 1, 1], "4, its halves, then the half with the text split");
    assert_eq!(job.retries(), 0, "a split is not a retry");
    let (results, _) = embedded(job);
    assert_eq!(results[0], TextResult::Vector(vector_of(&all[0])));
    assert_eq!(results[1], TextResult::Vector(vector_of(&all[1])));
    assert_eq!(results[3], TextResult::Vector(vector_of(&all[3])));
    match &results[2] {
        TextResult::Rejected(why) => assert!(why.contains("400") && why.contains("input too long")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_batch_past_the_providers_limit_is_split_in_half() {
    let mut job = Job::new(config(ApiShape::Plain), Mode::Document, texts(8), None);
    let mut sent = Vec::new();
    while let Step::Send(req) = job.step(0) {
        sent.push(req.texts);
        if req.texts > 2 {
            job.on_reply(0, &status(413, b"batch too large"));
        } else {
            job.on_reply(0, &ok(&answer_to(&req)));
        }
    }
    assert_eq!(sent, vec![8, 4, 2, 2, 4, 2, 2]);
    let (results, _) = embedded(job);
    assert!(results.iter().all(|r| matches!(r, TextResult::Vector(_))));
}

#[test]
fn a_redirection_is_not_followed_and_fails_the_index() {
    for code in [301, 302, 307, 308] {
        let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, texts(2), None);
        let _ = send(&mut job, 0);
        job.on_reply(1, &status(code, b""));
        assert_eq!(job.step(1), Step::Done);
        assert_eq!(failed(job), IndexError::Redirect { status: code });
    }
}

#[test]
fn an_address_the_node_refuses_fails_the_job() {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Query, texts(1), None);
    let _ = send(&mut job, 0);
    job.fail(IndexError::NotSent("10.0.0.1 is private".into()));
    assert_eq!(job.step(0), Step::Done);
    assert_eq!(failed(job), IndexError::NotSent("10.0.0.1 is private".into()));
}

#[test]
fn an_empty_job_is_done_at_once() {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, Vec::new(), None);
    assert_eq!(job.step(0), Step::Done);
    assert_eq!(embedded(job), (Vec::new(), 0));
}

#[test]
fn the_form_with_a_mode_sends_the_mode_the_truncation_and_the_dimensions() {
    let mut job = Job::new(config(ApiShape::WithMode), Mode::Document, texts(2), None);
    let req = send(&mut job, 0);
    assert_eq!(req.path, "/api/v1/embeddings");
    assert_eq!(req.key, KeyChoice::Indexing);
    assert_eq!(req.texts, 2);
    let body = teseladb_json::parse(req.body.as_bytes()).unwrap();
    assert_eq!(body.get(FIELD_MODEL).and_then(Value::as_str), Some(MODEL));
    assert_eq!(body.get(FIELD_INPUT_TYPE).and_then(Value::as_str), Some(INPUT_TYPE_DOCUMENT));
    assert_eq!(body.get(FIELD_TRUNCATION).and_then(Value::as_bool), Some(true));
    assert_eq!(body.get(FIELD_OUTPUT_DIMENSION).and_then(Value::as_u64), Some(u64::from(DIMS)));
    assert_eq!(body.get(FIELD_OUTPUT_DTYPE).and_then(Value::as_str), Some(OUTPUT_DTYPE_FLOAT));
    assert_eq!(body.get(FIELD_ENCODING_FORMAT).and_then(Value::as_str), Some(ENCODING_BASE64));
    assert_eq!(inputs(&req), texts(2));
    let mut query = Job::new(config(ApiShape::WithMode), Mode::Query, texts(1), None);
    let req = send(&mut query, 0);
    assert_eq!(req.key, KeyChoice::Query);
    let body = teseladb_json::parse(req.body.as_bytes()).unwrap();
    assert_eq!(body.get(FIELD_INPUT_TYPE).and_then(Value::as_str), Some(INPUT_TYPE_QUERY));
    assert_eq!(body.get(FIELD_TRUNCATION).and_then(Value::as_bool), Some(false));
}

#[test]
fn the_plain_form_sends_the_dimensions_only_when_they_are_not_the_models() {
    let spec = |dimensions| BodySpec {
        shape: ApiShape::Plain,
        model: MODEL,
        dimensions,
        model_dimensions: 1_024,
        mode: Mode::Query,
    };
    let body = teseladb_json::parse(request_body(&spec(1_024), &["a"]).as_bytes()).unwrap();
    assert!(body.get(FIELD_DIMENSIONS).is_none());
    assert!(body.get(FIELD_INPUT_TYPE).is_none(), "the plain form has no mode");
    assert!(body.get(FIELD_TRUNCATION).is_none());
    assert_eq!(body.get(FIELD_ENCODING_FORMAT).and_then(Value::as_str), Some(ENCODING_BASE64));
    let body = teseladb_json::parse(request_body(&spec(256), &["a", "b"]).as_bytes()).unwrap();
    assert_eq!(body.get(FIELD_DIMENSIONS).and_then(Value::as_u64), Some(256));
    assert_eq!(embeddings_path(""), "/v1/embeddings");
    assert_eq!(embeddings_path("/x/"), "/x/v1/embeddings");
}

#[test]
fn an_errors_detail_keeps_the_status_and_at_most_256_bytes_of_the_message() {
    let long = "é".repeat(400);
    let d = response::detail(400, long.as_bytes());
    assert!(d.starts_with("400"), "{d}");
    let message = d.trim_start_matches("400").trim_start_matches(": ");
    assert!(message.len() <= MAX_DETAIL_BYTES, "{}", message.len());
    assert!(message.len() >= MAX_DETAIL_BYTES - 1, "cut at a character, not before");
    assert!(message.chars().all(|c| c == 'é'));
    let d = response::detail(500, b"line\r\nnext\0");
    assert!(!d.contains('\n') && !d.contains('\0'), "{d:?}");
    assert_eq!(response::detail(503, b""), "503");
    assert_eq!(MAX_RESPONSE_BYTES, 64 << 20);
}
