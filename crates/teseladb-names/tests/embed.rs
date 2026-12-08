//! The names of the embedding models (026 FR-008, `contracts/model-catalog.md`): the closed list is called
//! `teseladb/<family>-<languages>-<n>` and `teseladb/default`, and the names of the providers and their models are
//! literals of this crate, reachable from test data through their marks.

use std::collections::BTreeSet;

use teseladb_names::{
    ALL, CATALOG_MODELS, MODEL_CROSS_ENCODER_EN_1, MODEL_CROSS_ENCODER_MULTILINGUAL_1,
    MODEL_DEFAULT, MODEL_ENCODER_EN_1, MODEL_ENCODER_EN_2, MODEL_ENCODER_MULTILINGUAL_1,
    MODEL_PREFIX, MODEL_SPARSE_EN_1, MODEL_SPARSE_MULTILINGUAL_1, MODEL_STATIC_EN_1,
    MODEL_STATIC_MULTILINGUAL_1, PROVIDER_API_PLAIN, PROVIDER_API_WITH_RERANK,
    PROVIDER_MODEL_CODE_GEN3, PROVIDER_MODEL_GEN4, PROVIDER_MODEL_GEN4_LARGE,
    PROVIDER_MODEL_GEN4_LITE, SEARCH_DEFAULT_EMBEDDING_MODEL, expand,
};

const FAMILIES: [&str; 4] = ["static", "encoder", "cross-encoder", "sparse"];
const LANGUAGES: [&str; 2] = ["en", "multilingual"];

/// `name` as `teseladb/<family>-<languages>-<n>`, or `None`.
fn parts(name: &str) -> Option<(&str, &str, u32)> {
    let rest = name.strip_prefix(MODEL_PREFIX)?;
    let (head, n) = rest.rsplit_once('-')?;
    let (family, languages) = head.rsplit_once('-')?;
    let n = n.parse().ok().filter(|n| *n > 0)?;
    (FAMILIES.contains(&family) && LANGUAGES.contains(&languages)).then_some((family, languages, n))
}

#[test]
fn the_closed_list_is_the_one_of_the_contract() {
    let want = [
        MODEL_STATIC_MULTILINGUAL_1,
        MODEL_STATIC_EN_1,
        MODEL_ENCODER_EN_1,
        MODEL_ENCODER_EN_2,
        MODEL_ENCODER_MULTILINGUAL_1,
        MODEL_CROSS_ENCODER_EN_1,
        MODEL_CROSS_ENCODER_MULTILINGUAL_1,
        MODEL_SPARSE_EN_1,
        MODEL_SPARSE_MULTILINGUAL_1,
    ];
    assert_eq!(CATALOG_MODELS, want);
    assert_eq!(MODEL_PREFIX, "teseladb/");
    assert_eq!(MODEL_STATIC_MULTILINGUAL_1, "teseladb/static-multilingual-1");
    assert_eq!(MODEL_CROSS_ENCODER_MULTILINGUAL_1, "teseladb/cross-encoder-multilingual-1");
}

#[test]
fn every_model_of_the_list_has_the_form_of_the_catalog_and_its_own_name() {
    let mut seen = BTreeSet::new();
    for name in CATALOG_MODELS {
        assert!(parts(name).is_some(), "{name} is not teseladb/<family>-<languages>-<n>");
        assert!(seen.insert(name), "{name} twice");
        assert_eq!(name.trim(), name);
        assert_eq!(name.to_ascii_lowercase(), name);
    }
    assert_eq!(parts("teseladb/static-en-0"), None);
    assert_eq!(parts("teseladb/static-fr-1"), None);
    assert_eq!(parts("other/static-en-1"), None);
    assert_eq!(parts(MODEL_ENCODER_EN_2), Some(("encoder", "en", 2)));
}

#[test]
fn the_default_is_an_alias_with_the_prefix_and_outside_the_list() {
    assert_eq!(MODEL_DEFAULT, format!("{MODEL_PREFIX}default"));
    assert!(!CATALOG_MODELS.contains(&MODEL_DEFAULT));
    assert_eq!(parts(MODEL_DEFAULT), None);
    assert_eq!(teseladb_names::catalog_model_name(MODEL_DEFAULT), MODEL_STATIC_MULTILINGUAL_1);
    for name in CATALOG_MODELS.iter().chain(&["acme/own-model"]) {
        assert_eq!(teseladb_names::catalog_model_name(name), *name);
    }
}

#[test]
fn the_names_of_the_providers_are_literals_test_data_can_mark() {
    assert_ne!(PROVIDER_API_WITH_RERANK, PROVIDER_API_PLAIN);
    let provider = [
        PROVIDER_API_WITH_RERANK,
        PROVIDER_API_PLAIN,
        SEARCH_DEFAULT_EMBEDDING_MODEL,
        PROVIDER_MODEL_GEN4,
        PROVIDER_MODEL_GEN4_LARGE,
        PROVIDER_MODEL_GEN4_LITE,
        PROVIDER_MODEL_CODE_GEN3,
    ];
    for value in provider {
        assert!(!value.starts_with(MODEL_PREFIX), "{value} takes the prefix of the closed list");
        let (name, _) = ALL
            .iter()
            .find(|(_, v)| *v == value)
            .unwrap_or_else(|| panic!("{value} is not in ALL"));
        assert_eq!(expand(&format!("${{name:{name}}}")).as_deref(), Ok(value));
    }
    for name in CATALOG_MODELS.iter().chain([&MODEL_DEFAULT]) {
        assert!(!provider.contains(name), "{name} is also a provider's");
    }
}
