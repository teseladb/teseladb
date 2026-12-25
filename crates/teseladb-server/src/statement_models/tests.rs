use teseladb_meta::command::{Group0Command, NodeAddrs};
use teseladb_meta::embedding_providers::{ProviderApi, ProviderChange, ProviderModel};
use teseladb_meta::group0::{Group0Result, Group0Sm};
use teseladb_names::PROVIDER_API_WITH_RERANK;

use super::*;
use crate::static_model_file::{MAX_TOKENS, NAME, static_file};

const PROVIDED: &str = "acme/provided";
const SCORES: &str = "acme/scores";

fn entry(name: &str, level: ModelLevel, state: ModelState, sha256: [u8; 32]) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level,
        kind: ModelKind::Embedding,
        executor: String::new(),
        architecture: Vec::new(),
        sha256,
        dimensions: 4,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: MAX_TOKENS,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: String::new(),
        origin: String::new(),
        source: ModelSource::Loaded,
        state,
        pinned_by: BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    }
}

/// A node whose provider gives vectors that say how long a text is and what it is for.
#[derive(Default)]
struct Site {
    view: EmbedModelsView,
    looked: usize,
    audited: Vec<Document>,
}

impl ModelSite for Site {
    fn view(&mut self) -> Result<EmbedModelsView, CommandError> {
        self.looked += 1;
        Ok(self.view.clone())
    }

    fn limits(&self) -> Limits {
        Limits { max_until: None, until: Instant::now() + Duration::from_secs(5), cancel: None }
    }

    fn embed(&mut self, ask: &ProviderAsk<'_>, text: &str) -> Result<Vec<f32>, CommandError> {
        assert_eq!((ask.model, ask.dimensions), (PROVIDED, 3));
        Ok(vec![text.len() as f32, f32::from(u8::from(ask.mode == Mode::Query)), 0.0])
    }

    fn rerank(
        &mut self,
        ask: &ProviderAsk<'_>,
        query: &str,
        text: &str,
    ) -> Result<(f64, u64), CommandError> {
        assert_eq!(ask.model, SCORES);
        Ok((if text.contains(query) { 1.0 } else { 0.0 }, 9))
    }

    fn audit(&mut self, event: AuditType, param: Document) {
        assert_eq!(event, AuditType::EmbeddingModelUse);
        self.audited.push(param);
    }
}

/// The models of a node with some of its own.
fn models(entries: Vec<ModelEntry>, superuser: bool) -> StatementModels<Site> {
    let mut site = Site::default();
    site.view.models.models = entries.into_iter().map(|e| (e.key(), e)).collect();
    StatementModels::new(site, superuser)
}

/// The same with a provider of [`PROVIDED`] and [`SCORES`].
fn with_provider(superuser: bool) -> StatementModels<Site> {
    let mut models = models(Vec::new(), superuser);
    let api = ProviderApi::parse(PROVIDER_API_WITH_RERANK).expect("a form of the providers");
    let model = ProviderModel {
        name: PROVIDED.to_owned(),
        dimensions: 3,
        matryoshka_dimensions: Vec::new(),
    };
    let config = ProviderConfig {
        models: vec![model],
        rerank_models: vec![SCORES.to_owned()],
        ..ProviderConfig::new("remote", api, "https://embeddings.example.net")
    };
    let mut group0 = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 1, ..NodeAddrs::default() },
        cert_fingerprint: [1; 32],
    };
    group0.apply_command(1, &boot);
    let change = ProviderChange::Set(Box::new(config));
    let set = Group0Command::SetEmbeddingProvider { tenant: DEFAULT_TENANT, change };
    let went = group0.apply_command(2, &set);
    assert!(!matches!(went, Group0Result::Err(_)), "{went:?}");
    let view = &mut models.site.view;
    view.providers = (*group0.embedding_providers).clone();
    view.models.provider_models = group0.embedding_models.provider_models.clone();
    models
}

/// The test model held by this process, as a `READY` static model of the catalog named [`NAME`]. Each test names its own
/// `origin`, so that its file, and the copy the process holds, are its own.
fn held(origin: &str, prefix: &str) -> (Arc<LoadedStatic>, ModelEntry) {
    let file = static_file(origin, prefix);
    let sha: [u8; 32] = file[file.len() - 32..].try_into().unwrap();
    let loaded = LoadedStatic::from_file(file).unwrap();
    (loaded, entry(NAME, ModelLevel::Static, ModelState::Ready, sha))
}

fn close(got: &[f32], want: &[f32]) -> bool {
    got.len() == want.len() && got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-5)
}

#[test]
fn a_static_model_embeds_queries_and_documents() {
    let (_held, model) = held("sql-embed-modes", "perro ");
    let mut m = models(vec![model], false);
    assert_eq!(m.dimensions(NAME), Ok(4));
    let query = m.embed(NAME, "gato", Use::Query).unwrap();
    assert!(close(&query, &[0.6, 0.8, 0.0, 0.0]), "{query:?}");
    // The prefix of the model goes before a document: (3, 4, 6, 0) normalized.
    let document = m.embed(NAME, "gato", Use::Document).unwrap();
    let n = 61f32.sqrt();
    assert!(close(&document, &[3.0 / n, 4.0 / n, 6.0 / n, 0.0]), "{document:?}");
    assert_eq!(m.site.looked, 1, "the catalog is read once");
    assert!(m.site.audited.is_empty(), "nothing went to a provider");
}

/// 026 FR-102: `teseladb_embed_text_seconds` has the texts that the statements embed, by the level of the model.
#[test]
fn the_texts_of_the_statements_are_in_the_metrics() {
    use crate::embed_metrics::texts_of;
    let (_held, model) = held("sql-embed-metrics", "");
    let of_static = texts_of(ModelLevel::Static).0;
    let mut m = models(vec![model], false);
    m.embed(NAME, "gato", Use::Query).unwrap();
    m.embed(NAME, "gato", Use::Document).unwrap();
    assert!(texts_of(ModelLevel::Static).0 >= of_static + 2);
    let of_provider = texts_of(ModelLevel::Provider).0;
    with_provider(true).embed(PROVIDED, "a dog", Use::Query).unwrap();
    assert!(texts_of(ModelLevel::Provider).0 > of_provider);
}

#[test]
fn a_text_the_model_does_not_embed_is_refused() {
    let (_held, model) = held("sql-embed-long", "");
    let mut m = models(vec![model], false);
    let long = "gato ".repeat(20);
    for (text, what_for) in
        [(long.as_str(), Use::Query), ("xyz", Use::Query), ("xyz", Use::Document)]
    {
        let e = m.embed(NAME, text, what_for).unwrap_err();
        assert_eq!(e.code, states::INVALID_PARAMETER_VALUE, "{}", e.message);
    }
    let cut = m.embed(NAME, &long, Use::Document).unwrap();
    assert!(close(&cut, &[0.6, 0.8, 0.0, 0.0]), "{cut:?}");
}

/// 026 FR-028: the shard looks at its other work after the tokens of `--embed-step-tokens`, 512 without it.
#[test]
fn a_document_gives_way_after_the_tokens_of_a_step() {
    assert_eq!(step_tokens(), 512);
    let (loaded, _) = held("sql-embed-steps", "");
    let (file, bytes) = (loaded.model(), loaded.bytes());
    let pauses = |tokens: u32| {
        let (tokenizer, table) = (file.tokenizer(bytes).unwrap(), file.table(bytes).unwrap());
        let mut job = StaticJob::new(tokenizer, table, crate::embed_query::kernel());
        in_steps(&mut job, "gato gato gato gato", tokens)
    };
    assert!(pauses(1) > pauses(2), "{} and {}", pauses(1), pauses(2));
    assert_eq!(pauses(512), 0);
    set_step_tokens(16);
    assert_eq!(step_tokens(), 16);
    set_step_tokens(512);
}

#[test]
fn the_tokens_of_a_text_are_counted_with_the_tokenizer_of_its_model() {
    let (_held, model) = held("sql-embed-tokens", "");
    let mut m = models(vec![model], false);
    m.embed(NAME, "gato negro", Use::Query).unwrap();
    assert_eq!(m.tokens(), 2);
    m.embed(NAME, "gato", Use::Document).unwrap();
    assert_eq!(m.tokens(), 1);
    let mut m = with_provider(true);
    // Three bytes a token, rounded up.
    m.embed(PROVIDED, "dog dog", Use::Query).unwrap();
    assert_eq!(m.tokens(), 3);
    m.rerank(SCORES, "cat", "a cat").unwrap();
    assert_eq!(m.tokens(), 9);
}

#[test]
fn the_models_it_cannot_embed_with_answer_their_errors() {
    let mut reranker = entry("acme/reranker", ModelLevel::Static, ModelState::Ready, [5; 32]);
    reranker.kind = ModelKind::CrossEncoder;
    let mut builtin = entry("acme/builtin", ModelLevel::Static, ModelState::Ready, [6; 32]);
    builtin.source = ModelSource::Builtin;
    let entries = vec![
        entry("acme/pending", ModelLevel::Static, ModelState::Registering, [1; 32]),
        entry("acme/far", ModelLevel::Static, ModelState::Ready, [2; 32]),
        entry("acme/gone-provider", ModelLevel::Provider, ModelState::Ready, [4; 32]),
        reranker,
        builtin,
    ];
    let mut m = models(entries, true);
    for (name, state, says) in [
        ("acme/gone", states::UNDEFINED_OBJECT, "not found"),
        ("acme/pending", states::OBJECT_NOT_IN_PREREQUISITE_STATE, "not ready"),
        ("acme/far", states::OBJECT_NOT_IN_PREREQUISITE_STATE, "does not hold its copy"),
        ("acme/builtin", states::OBJECT_NOT_IN_PREREQUISITE_STATE, "table"),
        (teseladb_names::MODEL_DEFAULT, states::OBJECT_NOT_IN_PREREQUISITE_STATE, "table"),
        ("acme/reranker", states::WRONG_OBJECT_TYPE, "embedding model"),
        ("acme/gone-provider", states::CONNECTION_FAILURE, "no provider"),
    ] {
        let e = m.dimensions(name).unwrap_err();
        assert_eq!(e.code, state, "{name}: {}", e.message);
        assert!(e.message.contains(says), "{name}: {}", e.message);
    }
    let e = m.rerank("acme/gone", "q", "t").unwrap_err();
    assert_eq!(e.code, states::UNDEFINED_OBJECT);
    let e = m.rerank("acme/far", "q", "t").unwrap_err();
    assert_eq!(e.code, states::WRONG_OBJECT_TYPE);
}

#[test]
fn an_encoder_needs_the_inference_threads() {
    let encoder = entry("acme/encoder", ModelLevel::Encoder, ModelState::Ready, [3; 32]);
    let mut m = models(vec![encoder], false);
    assert_eq!(m.dimensions("acme/encoder"), Ok(4));
    crate::inference_pool::set_node_pool(None);
    let e = m.embed("acme/encoder", "gato", Use::Query).unwrap_err();
    assert_eq!(e.code, states::CANNOT_CONNECT_NOW, "{}", e.message);
}

#[test]
fn a_superuser_sends_texts_to_a_provider_and_the_audit_says_so_without_them() {
    let mut m = with_provider(true);
    assert_eq!(m.dimensions(PROVIDED), Ok(3));
    assert_eq!(m.embed(PROVIDED, "secret", Use::Query), Ok(vec![6.0, 1.0, 0.0]));
    assert_eq!(m.embed(PROVIDED, "secret", Use::Document), Ok(vec![6.0, 0.0, 0.0]));
    assert_eq!(m.rerank(SCORES, "secret", "a secret"), Ok(1.0));
    let line = |source, model| embedding_model_use(source, model, Some("remote"), 1);
    let embedded = line(ModelUseSource::Embed, PROVIDED);
    let want = [embedded.clone(), embedded, line(ModelUseSource::Rerank, SCORES)];
    assert_eq!(m.site.audited, want);
    assert!(!format!("{:?}", m.site.audited).contains("secret"));
}

#[test]
fn no_other_role_sends_texts_to_a_provider() {
    let mut m = with_provider(false);
    let refused = [
        m.dimensions(PROVIDED).unwrap_err(),
        m.embed(PROVIDED, "x", Use::Query).unwrap_err(),
        m.rerank(SCORES, "x", "y").unwrap_err(),
    ];
    for e in refused {
        assert_eq!(e.code, states::INSUFFICIENT_PRIVILEGE, "{}", e.message);
    }
    assert!(m.site.audited.is_empty());
}

#[test]
fn a_provider_has_its_time_within_that_of_the_statement() {
    let api = ProviderApi::parse(PROVIDER_API_WITH_RERANK).expect("a form of the providers");
    let config = ProviderConfig::new("remote", api, "https://embeddings.example.net");
    let own = Duration::from_millis(u64::from(config.timeout_ms));
    let limits = Site::default().limits();
    assert_eq!(time_of(&config, &limits), own);
    let ends = Limits { max_until: Some(Instant::now() + own / 2), ..limits.clone() };
    assert!(time_of(&config, &ends) <= own / 2);
    let ended = Limits { max_until: Some(Instant::now()), ..limits };
    assert_eq!(time_of(&config, &ended), Duration::ZERO);
}

#[test]
fn an_error_without_a_class_is_internal() {
    assert_eq!(state_of(0), states::INTERNAL_ERROR);
    assert_eq!(state_of(MAX_TIME_MS_EXPIRED.code), states::QUERY_CANCELED);
}
