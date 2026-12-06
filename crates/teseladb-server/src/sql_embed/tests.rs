//! 026 FR-056, FR-071: the models `embed()` embeds with on a node, and the tenant's account of its tokens.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_auth::actions::ActionType;
use teseladb_auth::privileges::{Privilege, Resource};
use teseladb_embed::cache::EmbedMode;
use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_sql::embed::SqlEmbedder;
use teseladb_wire::error::{
    BAD_VALUE, CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_KIND_MISMATCH,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, EMBEDDING_PROVIDER_UNAVAILABLE,
    EMBEDDING_QUOTA_EXCEEDED, UNAUTHORIZED,
};

use super::{Caller, NodeEmbedder, ProviderTexts, TokenAccount};
use crate::embed_models::LoadedStatic;
use crate::search_builder::tests::{NAME, static_file};

const TENANT: u32 = 7;
const DB: &str = "shop";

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
        max_tokens: crate::search_builder::tests::MAX_TOKENS,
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

/// What the account of the tests saw: the tokens spent, and whether it refuses.
#[derive(Default)]
struct Ledger {
    spent: RefCell<Vec<u64>>,
    refuse: Cell<bool>,
    limited: Cell<bool>,
}

struct Account(Rc<Ledger>);

impl TokenAccount for Account {
    fn admit(&mut self) -> Result<(), CommandError> {
        match self.0.refuse.get() {
            true => Err(crate::tenant_limits::embed_refusal("t", 1)),
            false => Ok(()),
        }
    }

    fn spend(&mut self, tokens: u64) {
        self.0.spent.borrow_mut().push(tokens);
    }

    fn limited(&self) -> bool {
        self.0.limited.get()
    }
}

/// What the tenant's providers of the tests were asked: the model, the mode and the texts.
type Sent = Rc<RefCell<Vec<(String, EmbedMode, Vec<String>)>>>;

/// The tenant's providers of the tests: the models in `dimensions` with their dimensions, each text's vector its
/// length in the first component.
struct Remote {
    dimensions: BTreeMap<String, usize>,
    sent: Sent,
}

impl ProviderTexts for Remote {
    fn dimensions(&mut self, name: &str) -> Result<Option<usize>, CommandError> {
        Ok(self.dimensions.get(name).copied())
    }

    fn provider_name(&mut self, name: &str) -> Result<Option<String>, CommandError> {
        Ok(self.dimensions.contains_key(name).then(|| "remote".to_owned()))
    }

    fn embed(
        &mut self,
        name: &str,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> Result<(), CommandError> {
        let dims = self.dimensions[name];
        self.sent.borrow_mut().push((
            name.to_owned(),
            mode,
            texts.iter().map(|t| (*t).to_owned()).collect(),
        ));
        for t in texts {
            out.push(t.len() as f32);
            out.resize(out.len() + dims - 1, 0.0);
        }
        Ok(())
    }
}

/// The models of a statement of `caller` over a catalog of `entries` (and the tenant's provider model `acme/listed`),
/// with the number of times the catalog was read and the account's ledger.
fn embedder(
    entries: Vec<ModelEntry>,
    privileges: Option<Vec<Privilege>>,
) -> (NodeEmbedder, Rc<Cell<u32>>, Rc<Ledger>) {
    let (e, reads, ledger, _) = embedder_with(entries, privileges, BTreeMap::new());
    (e, reads, ledger)
}

/// [`embedder`] with the tenant's providers having the models of `dimensions`, and what they were sent.
fn embedder_with(
    entries: Vec<ModelEntry>,
    privileges: Option<Vec<Privilege>>,
    dimensions: BTreeMap<String, usize>,
) -> (NodeEmbedder, Rc<Cell<u32>>, Rc<Ledger>, Sent) {
    let mut models = EmbeddingModels::default();
    for e in entries {
        models.models.insert(e.key(), e);
    }
    models.provider_models.insert(TENANT, BTreeSet::from(["acme/listed".to_owned()]));
    let reads = Rc::new(Cell::new(0));
    let counted = Rc::clone(&reads);
    let ledger = Rc::new(Ledger::default());
    let caller = Caller { tenant: TENANT, database: DB.to_owned(), privileges };
    let sent = Sent::default();
    let e = NodeEmbedder::new(
        Box::new(move || {
            counted.set(counted.get() + 1);
            Ok(models.clone())
        }),
        Box::new(Account(Rc::clone(&ledger))),
        caller,
        Box::new(Remote { dimensions, sent: Rc::clone(&sent) }),
    );
    (e, reads, ledger, sent)
}

/// A model of the tenant's provider is planned with the provider's dimensions, runs when the statement does, at most
/// 1,000 rows a statement, and sends its texts to the provider in the statement's mode; its tokens, as the provider's
/// client estimates them, count against the tenant's limit, which refuses a batch past it.
#[test]
fn a_providers_model_embeds_with_its_provider_within_the_tenants_limit() {
    let on_db = Privilege {
        resource: Resource::Ns { db: DB.to_owned(), collection: String::new() },
        actions: vec![ActionType::Embed],
    };
    let dims = BTreeMap::from([("acme/listed".to_owned(), 3)]);
    let (mut e, _, ledger, sent) = embedder_with(Vec::new(), Some(vec![on_db]), dims);
    let m = e.model("acme/listed").expect("a provider's model");
    assert_eq!((m.dimensions, m.at_planning, m.rows_per_statement), (3, false, Some(1_000)));
    assert_eq!(e.provider_of("acme/listed").as_deref(), Some("remote"), "for the audit");
    ledger.limited.set(true);
    let mut out = Vec::new();
    e.embed("acme/listed", EmbedMode::Query, &["cat", "dog dog"], &mut out).unwrap();
    assert_eq!(out, [3.0, 0.0, 0.0, 7.0, 0.0, 0.0]);
    e.embed("acme/listed", EmbedMode::Document, &["car"], &mut out).unwrap();
    let modes: Vec<EmbedMode> = sent.borrow().iter().map(|s| s.1).collect();
    assert_eq!(modes, [EmbedMode::Query, EmbedMode::Document]);
    assert_eq!(sent.borrow()[0].2, ["cat", "dog dog"]);
    // Three bytes a token, rounded up.
    assert_eq!(*ledger.spent.borrow(), [4, 1]);
    ledger.refuse.set(true);
    let error = e.embed("acme/listed", EmbedMode::Query, &["cat"], &mut out).unwrap_err();
    assert_eq!(coded(error).0, EMBEDDING_QUOTA_EXCEEDED.code);
    assert_eq!(sent.borrow().len(), 2, "a refused batch goes to no provider");
}

/// The code and message of an error of the function.
fn coded(e: teseladb_sqlplan::common::SqlError) -> (i32, String) {
    let teseladb_sqlplan::common::SqlError::External(e) = e else { panic!("{e}") };
    let coded = e.downcast_ref::<teseladb_sqlexec::error::CodedError>().expect("coded");
    (coded.code, coded.message.clone())
}

fn refused(e: &mut NodeEmbedder, name: &str) -> (i32, String) {
    let Err(error) = e.model(name) else { panic!("{name} embeds") };
    coded(error)
}

/// The test model held by this process, as a `READY` static model of the catalog named [`NAME`]. Each test names its
/// own `origin`, so that its file, and the copy the process holds, are its own.
fn held(origin: &str, prefix: &str) -> (std::sync::Arc<LoadedStatic>, ModelEntry) {
    let file = static_file(origin, prefix);
    let sha: [u8; 32] = file[file.len() - 32..].try_into().unwrap();
    let loaded = LoadedStatic::from_file(file).unwrap();
    (loaded, entry(NAME, ModelLevel::Static, ModelState::Ready, sha))
}

fn close(got: &[f32], want: &[f32]) -> bool {
    got.len() == want.len() && got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-5)
}

/// A static model this node holds embeds in its dimensions: a query as `$vectorSearch` does, a document with the
/// model's document prefix, as the indexer does.
#[test]
fn a_static_model_embeds_queries_and_documents() {
    let (_held, model) = held("sql-embed-modes", "perro ");
    let (mut e, reads, _) = embedder(vec![model], None);
    let m = e.model(NAME).expect("a model");
    assert_eq!((m.dimensions, m.at_planning, m.rows_per_statement), (4, true, None));
    let mut out = Vec::new();
    e.embed(NAME, EmbedMode::Query, &["gato", "perro"], &mut out).unwrap();
    assert!(close(&out, &[0.6, 0.8, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]), "{out:?}");
    out.clear();
    // «perro gato»: (3, 4, 6, 0) normalized.
    e.embed(NAME, EmbedMode::Document, &["gato"], &mut out).unwrap();
    let n = 61f32.sqrt();
    assert!(close(&out, &[3.0 / n, 4.0 / n, 6.0 / n, 0.0]), "{out:?}");
    assert_eq!(reads.get(), 1, "the catalog is read once a statement");
}

/// A query longer than the model, or without a token the model knows, is refused with `BadValue`; a document is cut
/// at the model's longest input.
#[test]
fn a_text_the_model_does_not_embed_is_refused() {
    let (_held, model) = held("sql-embed-long", "");
    let (mut e, _, _) = embedder(vec![model], None);
    let long = "gato ".repeat(20);
    let mut out = Vec::new();
    let error = e.embed(NAME, EmbedMode::Query, &[&long], &mut out).unwrap_err();
    assert_eq!(coded(error).0, BAD_VALUE.code);
    let error = e.embed(NAME, EmbedMode::Query, &["xyz"], &mut out).unwrap_err();
    assert_eq!(coded(error).0, BAD_VALUE.code);
    let error = e.embed(NAME, EmbedMode::Document, &["xyz"], &mut out).unwrap_err();
    assert_eq!(coded(error).0, BAD_VALUE.code);
    out.clear();
    e.embed(NAME, EmbedMode::Document, &[&long], &mut out).unwrap();
    assert!(close(&out, &[0.6, 0.8, 0.0, 0.0]), "{out:?}");
}

/// Each batch is admitted by the tenant's account before it is embedded, and its tokens are spent after; a tenant
/// past its limit gets `EmbeddingQuotaExceeded`.
#[test]
fn the_tokens_count_against_the_tenants_limit() {
    let (_held, model) = held("sql-embed-quota", "");
    let (mut e, _, ledger) = embedder(vec![model], None);
    let mut out = Vec::new();
    e.embed(NAME, EmbedMode::Query, &["gato"], &mut out).unwrap();
    assert!(ledger.spent.borrow().is_empty(), "a tenant without a limit counts nothing");
    ledger.limited.set(true);
    e.embed(NAME, EmbedMode::Query, &["gato negro", "perro"], &mut out).unwrap();
    assert_eq!(*ledger.spent.borrow(), [3]);
    ledger.refuse.set(true);
    out.clear();
    let error = e.embed(NAME, EmbedMode::Query, &["gato"], &mut out).unwrap_err();
    assert_eq!(coded(error).0, EMBEDDING_QUOTA_EXCEEDED.code);
    assert!(out.is_empty());
    assert_eq!(ledger.spent.borrow().len(), 1);
}

/// The tokens of the last batch, which the usage of `POST /v1/embeddings` gives: counted with the static model's own
/// tokenizer, limited tenant or not, and as the client of the providers estimates them for a provider's model.
#[test]
fn the_tokens_of_a_batch_are_counted_with_the_models_tokenizer() {
    let (_held, model) = held("sql-embed-usage", "");
    let on_db = Privilege {
        resource: Resource::Ns { db: DB.to_owned(), collection: String::new() },
        actions: vec![ActionType::Embed],
    };
    let dims = BTreeMap::from([("acme/listed".to_owned(), 3)]);
    let (mut e, _, ledger, _) = embedder_with(vec![model], Some(vec![on_db]), dims);
    assert_eq!(e.embedded_tokens(), None, "nothing embedded yet");
    let mut out = Vec::new();
    e.embed(NAME, EmbedMode::Query, &["gato negro", "perro"], &mut out).unwrap();
    assert!(ledger.spent.borrow().is_empty(), "a tenant without a limit spends nothing");
    assert_eq!(e.embedded_tokens(), Some(3), "one token a word of the static model");
    e.embed(NAME, EmbedMode::Document, &["gato"], &mut out).unwrap();
    assert_eq!(e.embedded_tokens(), Some(1), "the last batch only");
    // Three bytes a token, rounded up.
    e.embed("acme/listed", EmbedMode::Query, &["cat", "dog dog"], &mut out).unwrap();
    assert_eq!(e.embedded_tokens(), Some(4));
}

/// The models the function cannot embed with on this node, each with its error.
#[test]
fn the_models_it_cannot_embed_with_answer_their_errors() {
    let mut reranker = entry("acme/reranker", ModelLevel::Static, ModelState::Ready, [5; 32]);
    reranker.kind = ModelKind::CrossEncoder;
    let mut builtin = entry("acme/builtin", ModelLevel::Static, ModelState::Ready, [6; 32]);
    builtin.source = ModelSource::Builtin;
    let entries = vec![
        entry("acme/pending", ModelLevel::Static, ModelState::Registering, [1; 32]),
        entry("acme/far", ModelLevel::Static, ModelState::Ready, [2; 32]),
        entry("acme/encoder", ModelLevel::Encoder, ModelState::Ready, [3; 32]),
        entry("acme/provided", ModelLevel::Provider, ModelState::Ready, [4; 32]),
        reranker,
        builtin,
    ];
    let (mut e, _, _) = embedder(entries, None);
    for (name, code, says) in [
        ("acme/gone", EMBEDDING_MODEL_NOT_FOUND.code, "not found"),
        ("acme/pending", EMBEDDING_MODEL_NOT_READY.code, "not ready"),
        ("acme/far", EMBEDDING_MODEL_NOT_READY.code, "does not hold its copy"),
        ("acme/builtin", EMBEDDING_MODEL_NOT_READY.code, "table"),
        (teseladb_names::MODEL_DEFAULT, EMBEDDING_MODEL_NOT_READY.code, "table"),
        ("acme/reranker", EMBEDDING_MODEL_KIND_MISMATCH.code, "embedding model"),
        ("acme/provided", EMBEDDING_PROVIDER_UNAVAILABLE.code, "no provider"),
        ("acme/listed", EMBEDDING_PROVIDER_UNAVAILABLE.code, "no provider"),
    ] {
        let (got, message) = refused(&mut e, name);
        assert_eq!(got, code, "{name}: {message}");
        assert!(message.contains(says), "{name}: {message}");
    }
    // 026 T318 (FR-056, FR-085): a model of level 2 is computed when the statement runs, at most 1,000 texts a
    // statement, on the inference threads; a process without them answers `EmbeddingInferenceUnavailable`.
    let planned = e.model("acme/encoder").expect("planned");
    assert_eq!(
        (planned.dimensions, planned.at_planning, planned.rows_per_statement),
        (4, false, Some(1_000))
    );
    crate::inference_pool::set_node_pool(None);
    let Err(error) = e.embed("acme/encoder", EmbedMode::Query, &["gato"], &mut Vec::new()) else {
        panic!("embedded without inference threads");
    };
    let (got, message) = coded(error);
    assert_eq!(got, EMBEDDING_INFERENCE_UNAVAILABLE.code, "{message}");
    assert!(message.contains("inference threads"), "{message}");
}

/// A provider's model needs the `embed` privilege on the statement's database.
#[test]
fn a_providers_model_needs_the_embed_privilege() {
    let provided =
        || vec![entry("acme/provided", ModelLevel::Provider, ModelState::Ready, [4; 32])];
    let on = |db: &str, action: ActionType| Privilege {
        resource: Resource::Ns { db: db.to_owned(), collection: String::new() },
        actions: vec![action],
    };
    let (mut without, _, _) = embedder(provided(), Some(vec![on(DB, ActionType::Find)]));
    for name in ["acme/provided", "acme/listed"] {
        let (code, message) = refused(&mut without, name);
        assert_eq!(code, UNAUTHORIZED.code, "{message}");
        assert!(message.contains(DB), "{message}");
    }
    let (mut elsewhere, _, _) = embedder(provided(), Some(vec![on("other", ActionType::Embed)]));
    assert_eq!(refused(&mut elsewhere, "acme/provided").0, UNAUTHORIZED.code);
    let (mut with, _, _) = embedder(provided(), Some(vec![on(DB, ActionType::Embed)]));
    assert_eq!(refused(&mut with, "acme/provided").0, EMBEDDING_PROVIDER_UNAVAILABLE.code);
}
