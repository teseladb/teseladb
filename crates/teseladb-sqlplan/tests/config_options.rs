//! Every option of the session can be set by its key to the text it is shown with, and reads
//! back the same; a boolean option takes both values; an unknown key or namespace is a configuration error.

use teseladb_sqlplan::common::HashMap;

use teseladb_sqlplan::common::config::{ConfigEntry, ConfigField, ConfigOptions};

fn values(entries: &[ConfigEntry]) -> Vec<(String, Option<String>)> {
    entries.iter().map(|e| (e.key.clone(), e.value.clone())).collect()
}

#[test]
fn every_session_option_takes_back_the_text_it_is_shown_with() {
    let defaults = ConfigOptions::new();
    let mut options = ConfigOptions::new();
    let mut set = 0;
    for entry in defaults.entries() {
        assert!(!entry.description.is_empty(), "{} has no description", entry.key);
        if let Some(value) = &entry.value {
            options
                .set(&entry.key, value)
                .unwrap_or_else(|e| panic!("{} = {value:?}: {e}", entry.key));
            set += 1;
        }
    }
    // The node keeps only the options something reads (D-204): 20 of them have a default value, two of them the
    // search of vector indexes (026 FR-053).
    assert_eq!(set, 20, "options set");
    assert_eq!(values(&options.entries()), values(&defaults.entries()));
}

#[test]
fn every_boolean_session_option_takes_both_values() {
    let mut options = ConfigOptions::new();
    let booleans: Vec<(String, bool)> = options
        .entries()
        .into_iter()
        .filter_map(|e| Some((e.key, e.value?.parse::<bool>().ok()?)))
        .collect();
    assert!(!booleans.is_empty());
    for (key, value) in &booleans {
        options.set(key, &(!value).to_string()).unwrap_or_else(|e| panic!("{key}: {e}"));
    }
    let flipped: HashMap<String, Option<String>> = values(&options.entries()).into_iter().collect();
    for (key, value) in &booleans {
        assert_eq!(flipped[key], Some((!value).to_string()), "{key}");
    }
}

#[test]
fn a_session_option_is_read_from_a_map_of_texts() {
    let defaults = ConfigOptions::new();
    let map: HashMap<String, String> =
        defaults.entries().into_iter().filter_map(|e| Some((e.key, e.value?))).collect();
    let options = ConfigOptions::from_string_hash_map(&map).unwrap();
    assert_eq!(values(&options.entries()), values(&defaults.entries()));
}

#[test]
fn an_unknown_session_key_is_a_configuration_error() {
    let mut options = ConfigOptions::new();
    let prefix = options.entries()[0].key.split('.').next().unwrap().to_string();
    for key in [
        "nonamespace".to_string(),
        format!("{prefix}.no_such_group.x"),
        format!("{prefix}.execution.no_such"),
    ] {
        let error = options.set(&key, "1").unwrap_err().to_string();
        assert!(error.contains("onfig") || error.contains("key"), "{key}: {error}");
    }
    let some_number = options
        .entries()
        .into_iter()
        .find(|e| e.value.as_deref().is_some_and(|v| v.parse::<u64>().is_ok()));
    let key = some_number.expect("a numeric option").key;
    assert!(options.set(&key, "not a number").is_err(), "{key}");
    assert!(options.set("other.execution.batch_size", "1").is_err());
}

#[test]
fn a_reset_needs_the_namespace_a_section_and_a_field() {
    let mut options = ConfigOptions::new();
    for key in ["nonamespace", "other.execution.x", "teseladb.execution", "teseladb.nosection.x"] {
        assert!(options.reset(key).is_err(), "{key}");
    }
    // Each section puts its own options back to their defaults.
    let defaults = ConfigOptions::new().entries();
    for entry in &defaults {
        if options.reset(&entry.key).is_ok() {
            let now = options.entries().into_iter().find(|e| e.key == entry.key).expect("the key");
            assert_eq!(now.value, entry.value, "{}", entry.key);
        }
    }
}
