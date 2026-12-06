//! The catalog of embedding models the search index commands of a tenant check their definitions against (026
//! FR-017, FR-030), built on core 0 from this node's copy of Group 0's catalog: each model of the cluster under its
//! name, the models of the tenant's providers, whether this node runs inference threads, and what an index of each
//! model of the cluster pins with this node's chunker version.

use std::collections::BTreeMap;

use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelState,
};
use teseladb_meta::embedding_providers::ProviderConfig;
use teseladb_meta::indexes::SearchModelPin;
use teseladb_wire::commands::search_indexes::{CatalogModel, EmbedCatalog};

/// Whether the cluster runs models of level 2: some node announces inference threads (`--inference-threads`, whose
/// default is 0, FR-082). With none on every node an index of level 2 is refused.
#[must_use]
pub fn inference_threads(models: &EmbeddingModels) -> bool {
    models.nodes.values().any(|n| n.inference_threads > 0)
}

/// The chunker version an index created on this node pins (FR-017): the newest one this binary runs. `None` while
/// the binary runs none ([`crate::node_versions::CHUNKERS`]), and then the catalog carries no pin.
#[must_use]
pub fn chunker_version() -> Option<u32> {
    crate::node_versions::CHUNKERS.iter().copied().max()
}

/// The catalog tenant `tenant` sees in `models`: the models of the cluster, one entry per name, and those of its
/// providers `providers`, with the dimensions each configuration gives its model; with `chunker`, the pin of each
/// `READY` model of the cluster and of each model of its providers at that chunker version (FR-017).
#[must_use]
pub fn of(
    models: &EmbeddingModels,
    providers: &[&ProviderConfig],
    tenant: u32,
    chunker: Option<u32>,
    inference_threads: bool,
) -> EmbedCatalog {
    let shown = by_name(models);
    let provided = models.provider_models.get(&tenant);
    let configured =
        |name: &str| providers.iter().flat_map(|p| p.models.iter()).find(|m| m.name == name);
    // A rerank model of a provider is its cross encoder, which `$rerank` and `rerank()` take (026 FR-086).
    let reranks = |name: &str| providers.iter().any(|p| p.rerank_models.iter().any(|m| m == name));
    let provider_models = provided.into_iter().flatten().map(|name| {
        let model = configured(name);
        CatalogModel {
            name: name.clone(),
            level: ModelLevel::Provider,
            kind: if reranks(name) { ModelKind::CrossEncoder } else { ModelKind::Embedding },
            state: ModelState::Ready,
            // The dimensions the provider's configuration gives the model.
            dimensions: model.map_or(0, |m| i64::from(m.dimensions)),
            matryoshka_dimensions: model
                .map(|m| m.matryoshka_dimensions.iter().map(|&d| i64::from(d)).collect())
                .unwrap_or_default(),
            // The catalog does not know its maximum length: `chunking` takes the chunker's largest.
            max_tokens: None,
            // The documentation's default `dotProduct` takes a provider's vectors as normalized.
            normalized: true,
        }
    });
    let pins = match chunker {
        Some(c) => shown
            .iter()
            .filter(|e| e.state == ModelState::Ready)
            .map(|e| SearchModelPin::of(e, c))
            .chain(provided.into_iter().flatten().map(|name| SearchModelPin::provider(name, c)))
            .collect(),
        None => Vec::new(),
    };
    let providers = provided;
    EmbedCatalog {
        models: shown.iter().map(|e| catalog_model(e)).chain(provider_models).collect(),
        provider_configured: providers.is_some(),
        inference_threads,
        pins,
    }
}

/// The entry a field that names a model of the cluster resolves to, one per name: the newest `READY` version, or the
/// newest version when none is `READY` (so a definition hears the state of the model it names).
fn by_name(models: &EmbeddingModels) -> Vec<&ModelEntry> {
    let mut shown: BTreeMap<&str, &ModelEntry> = BTreeMap::new();
    let rank = |e: &ModelEntry| (e.state == ModelState::Ready, e.version);
    for e in models.models.values() {
        let better = shown.get(e.name.as_str()).is_none_or(|cur| rank(e) > rank(cur));
        if better {
            shown.insert(e.name.as_str(), e);
        }
    }
    shown.into_values().collect()
}

/// `e` as the check of a definition reads it.
fn catalog_model(e: &ModelEntry) -> CatalogModel {
    CatalogModel {
        name: e.name.clone(),
        level: e.level,
        kind: e.kind,
        state: e.state,
        dimensions: i64::from(e.dimensions),
        matryoshka_dimensions: e.matryoshka_dimensions.iter().map(|&d| i64::from(d)).collect(),
        max_tokens: usize::try_from(e.max_tokens).ok(),
        normalized: e.normalize,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use teseladb_meta::embedding_models::{
        EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
    };
    use teseladb_meta::indexes::SearchModelPin;

    use super::{chunker_version, of};

    const STATIC: &str = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
    const ENCODER: &str = "acme/encoder";

    fn entry(name: &str, version: u32, level: ModelLevel, state: ModelState) -> ModelEntry {
        ModelEntry {
            name: name.to_owned(),
            version,
            level,
            kind: ModelKind::Embedding,
            executor: "static".to_owned(),
            architecture: Vec::new(),
            sha256: [u8::try_from(version).unwrap_or(0); 32],
            dimensions: 256,
            matryoshka_dimensions: vec![64, 128],
            tokenizer: 0,
            tokenizer_version: 7,
            max_tokens: 512,
            pooling: 1,
            normalize: true,
            query_prefix: String::new(),
            document_prefix: String::new(),
            license: "MIT".to_owned(),
            origin: "origin@1".to_owned(),
            source: ModelSource::Custom,
            state,
            pinned_by: BTreeMap::new(),
            memory_bytes: 0,
            operator_set: 0,
        }
    }

    fn catalog(entries: &[ModelEntry]) -> EmbeddingModels {
        let mut models = EmbeddingModels::default();
        for e in entries {
            models.models.insert(e.key(), e.clone());
        }
        models
    }

    /// The models of the cluster reach the check with their level, kind, state and dimensions, and each `READY` one
    /// with the pin `SearchModelPin::of` gives at the node's chunker version.
    #[test]
    fn the_models_of_the_cluster_come_with_their_pins() {
        let models = catalog(&[
            entry(STATIC, 1, ModelLevel::Static, ModelState::Ready),
            entry(ENCODER, 1, ModelLevel::Encoder, ModelState::Registering),
        ]);
        let c = of(&models, &[], 0, Some(3), true);
        let names: Vec<&str> = c.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, [ENCODER, STATIC]);
        let s = c.models.iter().find(|m| m.name == STATIC).expect("static");
        assert_eq!(
            (s.level, s.kind, s.state),
            (ModelLevel::Static, ModelKind::Embedding, ModelState::Ready)
        );
        assert_eq!((s.dimensions, s.matryoshka_dimensions.clone()), (256, vec![64, 128]));
        assert_eq!(s.max_tokens, Some(512), "the model's maximum length bounds its chunking");
        let e = c.models.iter().find(|m| m.name == ENCODER).expect("encoder");
        assert_eq!(e.state, ModelState::Registering, "the check names the state");
        let pinned = models.models.values().find(|m| m.name == STATIC).expect("static");
        assert_eq!(c.pins, vec![SearchModelPin::of(pinned, 3)], "only a READY model is pinned");
        assert!(c.inference_threads);
        assert!(!c.provider_configured);
    }

    /// A name with several versions shows the newest `READY` one, and the newest when none is `READY`.
    #[test]
    fn a_name_shows_its_newest_ready_version() {
        let models = catalog(&[
            entry(STATIC, 1, ModelLevel::Static, ModelState::Ready),
            entry(STATIC, 2, ModelLevel::Static, ModelState::Registering),
            entry(ENCODER, 1, ModelLevel::Encoder, ModelState::Retiring),
            entry(ENCODER, 2, ModelLevel::Encoder, ModelState::Registering),
        ]);
        let c = of(&models, &[], 0, Some(1), false);
        assert_eq!(c.models.len(), 2, "one entry per name");
        assert_eq!(c.pins.len(), 1);
        assert_eq!((c.pins[0].name.as_str(), c.pins[0].version), (STATIC, 1));
        let e = c.models.iter().find(|m| m.name == ENCODER).expect("encoder");
        assert_eq!(e.state, ModelState::Registering, "the newest without a READY one");
    }

    /// Only the tenant's providers' models are listed, as models of level 3 with the dimensions their configuration
    /// gives, and only that tenant has a provider; each pins the model's name at the chunker version (026 T188).
    #[test]
    fn a_tenant_sees_its_own_providers_models() {
        use teseladb_meta::embedding_providers::{ProviderApi, ProviderConfig, ProviderModel};
        let mut models = catalog(&[entry(STATIC, 1, ModelLevel::Static, ModelState::Ready)]);
        models.provider_models.insert(7, BTreeSet::from(["gen-4".to_owned()]));
        models.provider_models.insert(8, BTreeSet::from(["other".to_owned()]));
        let config = ProviderConfig {
            models: vec![ProviderModel {
                name: "gen-4".to_owned(),
                dimensions: 1024,
                matryoshka_dimensions: vec![256, 512],
            }],
            ..ProviderConfig::new("remote", ProviderApi::WithRerank, "https://e.example.net")
        };
        let c = of(&models, &[&config], 7, Some(1), false);
        assert!(c.provider_configured);
        let p = c.models.iter().find(|m| m.name == "gen-4").expect("its provider's model");
        assert_eq!((p.level, p.state), (ModelLevel::Provider, ModelState::Ready));
        assert_eq!((p.dimensions, p.matryoshka_dimensions.clone()), (1024, vec![256, 512]));
        assert_eq!(p.max_tokens, None, "a provider's model has no length the catalog knows");
        assert!(c.models.iter().all(|m| m.name != "other"), "another tenant's");
        assert_eq!(c.pins.len(), 2);
        assert_eq!(c.pins[1], SearchModelPin::provider("gen-4", 1));
        assert!(!of(&models, &[], 9, Some(1), false).provider_configured);
    }

    /// 026 T326: a rerank model of the tenant's provider is listed as a cross encoder, so `$rerank` takes it and an
    /// index does not.
    #[test]
    fn a_providers_rerank_model_is_a_cross_encoder() {
        use teseladb_meta::embedding_providers::{ProviderApi, ProviderConfig};
        let mut models = catalog(&[]);
        models.provider_models.insert(7, BTreeSet::from(["gen-4".to_owned(), "rr-2".to_owned()]));
        let config = ProviderConfig {
            rerank_models: vec!["rr-2".to_owned()],
            ..ProviderConfig::new("remote", ProviderApi::WithRerank, "https://e.example.net")
        };
        let c = of(&models, &[&config], 7, None, false);
        let kind = |name: &str| c.models.iter().find(|m| m.name == name).map(|m| m.kind);
        assert_eq!(kind("rr-2"), Some(ModelKind::CrossEncoder));
        assert_eq!(kind("gen-4"), Some(ModelKind::Embedding));
    }

    /// Without a chunker version the catalog carries no pin: the indexes are checked, and created without pinning.
    #[test]
    fn without_a_chunker_nothing_is_pinned() {
        let models = catalog(&[entry(STATIC, 1, ModelLevel::Static, ModelState::Ready)]);
        let c = of(&models, &[], 0, None, false);
        assert_eq!(c.models.len(), 1);
        assert!(c.pins.is_empty());
        assert_eq!(chunker_version(), crate::node_versions::CHUNKERS.iter().copied().max());
    }
}
