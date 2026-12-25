//! 026 T189 (FR-039, FR-063, FR-072): a provider's configuration made into the client's job and sent to a local
//! provider over TLS with a test authority.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use teseladb_meta::embedding_providers::{ProviderApi, ProviderConfig, ProviderModel};

use super::*;
use crate::embed_outbound::tests::{fake, http, loopback, test_pki};

/// A key made in the test: never a real one.
const QUERY_KEY: &[u8] = b"query-key-of-the-test";

/// The tests that set the authorities of the cores' clients, one at a time.
static TRUST: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn config(port: u16) -> ProviderConfig {
    ProviderConfig {
        models: vec![ProviderModel {
            name: "gen-test".to_owned(),
            dimensions: 2,
            matryoshka_dimensions: Vec::new(),
        }],
        timeout_ms: 5_000,
        ..ProviderConfig::new(
            "remote",
            ProviderApi::WithRerank,
            &format!("https://localhost:{port}/api"),
        )
    }
}

fn ask(config: &ProviderConfig) -> ProviderAsk<'_> {
    ProviderAsk {
        tenant: 3,
        config,
        model: "gen-test",
        dimensions: 2,
        mode: Mode::Query,
        watch: None,
    }
}

#[test]
fn the_configuration_names_the_shape_the_path_and_the_limits() {
    let c = ProviderConfig { max_batch_texts: 7, max_connections: 2, ..config(8443) };
    let (client, target) = client_config(&ask(&c)).expect("an https endpoint");
    assert_eq!(client.shape, ApiShape::WithMode);
    assert_eq!((client.base_path.as_str(), client.model.as_str()), ("/api", "gen-test"));
    assert_eq!((client.dimensions, client.model_dimensions, client.limits.max_texts), (2, 2, 7));
    assert_eq!(
        (target.provider.as_str(), target.endpoint.port, target.max_connections),
        ("3/remote", 8443, 2)
    );
    let plain = ProviderConfig { api: ProviderApi::Plain, ..config(1) };
    assert_eq!(client_config(&ask(&plain)).expect("plain").0.shape, ApiShape::Plain);
    let bad = ProviderConfig { endpoint: "http://localhost:1".to_owned(), ..config(1) };
    assert!(client_config(&ask(&bad)).is_err());
}

#[test]
fn a_query_goes_to_the_provider_with_the_query_key_and_the_query_mode() {
    let _one = TRUST.lock().unwrap_or_else(PoisonError::into_inner);
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("provider-query");
    let ok = r#"{"data":[{"embedding":[0.6,0.8],"index":0}],"usage":{"total_tokens":3}}"#;
    let fake = fake(pki.config.clone(), vec![http("200 OK", "", ok)]);
    trust_for_tests(Trust::anchors(vec![pki.ca.clone()]), loopback());
    let c = config(fake.port);
    let opened = Arc::new(AtomicUsize::new(0));
    let count = opened.clone();
    let open = move |k: KeyChoice| {
        assert_eq!(k, KeyChoice::Query, "a query takes the query key");
        count.fetch_add(1, Ordering::SeqCst);
        Ok(QUERY_KEY.to_vec())
    };
    let got =
        embed_with(&ask(&c), vec!["gato negro".to_owned()], Some(Duration::from_secs(5)), open);
    assert_eq!(got, Ok(vec![TextResult::Vector(vec![0.6, 0.8])]));
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    let requests = fake.requests.lock().unwrap();
    let text = String::from_utf8_lossy(&requests[0]).into_owned();
    assert!(text.starts_with("POST /api/v1/embeddings HTTP/1.1\r\n"), "{text}");
    assert!(text.contains("Authorization: Bearer query-key-of-the-test\r\n"), "the query key");
    assert!(text.contains(r#""input_type":"query""#), "the query mode: {text}");
    assert!(text.contains(r#""truncation":false"#), "a query is not cut: {text}");
}

/// 026 T326: `$rerank` with a provider's rerank model posts the query and the texts to `/v1/rerank` with the query key
/// and reads a score per text by its index, with the tokens the answer declares.
#[test]
fn a_rerank_goes_to_the_provider_with_the_query_key_and_reads_the_scores() {
    let _one = TRUST.lock().unwrap_or_else(PoisonError::into_inner);
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("provider-rerank");
    let ok = r#"{"data":[{"relevance_score":0.25,"index":1},{"relevance_score":0.75,"index":0}],"usage":{"total_tokens":11}}"#;
    let fake = fake(pki.config.clone(), vec![http("200 OK", "", ok)]);
    trust_for_tests(Trust::anchors(vec![pki.ca.clone()]), loopback());
    let c = ProviderConfig { rerank_models: vec!["rr-test".to_owned()], ..config(fake.port) };
    let rr = ProviderAsk { model: "rr-test", dimensions: 1, ..ask(&c) };
    let open = move |k: KeyChoice| {
        assert_eq!(k, KeyChoice::Query, "a rerank takes the query key");
        Ok(QUERY_KEY.to_vec())
    };
    let texts = ["el búho caza ratones", "un gato negro"];
    let got = rerank_with(&rr, "qué come ratones", &texts, Duration::from_secs(5), open);
    assert_eq!(got, Ok(ProviderScores { scores: vec![0.75, 0.25], tokens: 11 }));
    let requests = fake.requests.lock().unwrap();
    let text = String::from_utf8_lossy(&requests[0]).into_owned();
    assert!(text.starts_with("POST /api/v1/rerank HTTP/1.1\r\n"), "{text}");
    assert!(text.contains("Authorization: Bearer query-key-of-the-test\r\n"), "the query key");
    assert!(text.contains(r#""model":"rr-test""#), "{text}");
    assert!(text.contains(r#""documents":["#), "{text}");
}

/// 026 T326: an answer with a score missing is refused whole, and a provider that refuses the key is unavailable with
/// its status and never the key.
#[test]
fn a_rerank_refused_by_the_provider_is_unavailable() {
    let _one = TRUST.lock().unwrap_or_else(PoisonError::into_inner);
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("provider-rerank-refused");
    let short = r#"{"data":[{"relevance_score":0.25,"index":0}]}"#;
    let fake = fake(
        pki.config.clone(),
        vec![http("200 OK", "", short), http("401 Unauthorized", "", "bad key")],
    );
    trust_for_tests(Trust::anchors(vec![pki.ca.clone()]), loopback());
    let c = ProviderConfig { rerank_models: vec!["rr-test".to_owned()], ..config(fake.port) };
    let rr = ProviderAsk { model: "rr-test", dimensions: 1, ..ask(&c) };
    let texts = ["a", "b"];
    for want in ["Count", "401"] {
        let open = |_| Ok(QUERY_KEY.to_vec());
        let e = rerank_with(&rr, "q", &texts, Duration::from_secs(5), open).expect_err("refused");
        assert_eq!(e.code.code, EMBEDDING_PROVIDER_UNAVAILABLE.code, "{e:?}");
        assert!(e.errmsg.contains(want) && e.errmsg.contains("rr-test"), "{}", e.errmsg);
        assert!(!e.errmsg.contains("query-key-of-the-test"), "{}", e.errmsg);
    }
}

#[test]
fn a_refused_query_names_the_status_and_never_the_key() {
    let _one = TRUST.lock().unwrap_or_else(PoisonError::into_inner);
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("provider-refused");
    let fake = fake(pki.config.clone(), vec![http("401 Unauthorized", "", "bad key")]);
    trust_for_tests(Trust::anchors(vec![pki.ca.clone()]), loopback());
    let c = config(fake.port);
    let open = |_| Ok(QUERY_KEY.to_vec());
    let got = embed_with(&ask(&c), vec!["q".to_owned()], Some(Duration::from_secs(5)), open);
    let e = got.expect_err("refused");
    let said = describe(&e);
    assert!(said.contains("401"), "{said}");
    assert!(!said.contains("query-key-of-the-test"), "{said}");
}
