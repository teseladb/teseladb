//! The operator domains a graph file carries (026 FR-129, `contracts/graph-runtime.md`): the strings the files hold,
//! as constants of this crate, with the empty domain as the standard one.

use teseladb_names::{
    ALL, ONNX_DOMAIN_CONTRIB, ONNX_DOMAIN_DEFAULT, ONNX_DOMAIN_ML, ONNX_DOMAIN_STANDARD,
    ONNX_DOMAINS, expand, onnx_domain_is_standard,
};

#[test]
fn the_domains_are_the_strings_of_the_files() {
    assert_eq!(ONNX_DOMAIN_DEFAULT, "");
    assert_eq!(ONNX_DOMAIN_STANDARD, "ai.onnx");
    assert_eq!(ONNX_DOMAIN_ML, "ai.onnx.ml");
    assert!(ONNX_DOMAIN_CONTRIB.starts_with("com."));
    assert_eq!(ONNX_DOMAINS, [ONNX_DOMAIN_STANDARD, ONNX_DOMAIN_ML, ONNX_DOMAIN_CONTRIB]);
}

#[test]
fn the_empty_domain_and_the_standard_one_are_the_same() {
    assert!(onnx_domain_is_standard(ONNX_DOMAIN_DEFAULT));
    assert!(onnx_domain_is_standard(ONNX_DOMAIN_STANDARD));
    assert!(!onnx_domain_is_standard(ONNX_DOMAIN_ML));
    assert!(!onnx_domain_is_standard(ONNX_DOMAIN_CONTRIB));
    assert!(!onnx_domain_is_standard("ai.onnx.preview.training"));
}

#[test]
fn test_data_can_mark_every_named_domain() {
    for value in ONNX_DOMAINS {
        let (name, _) = ALL
            .iter()
            .find(|(_, v)| *v == value)
            .unwrap_or_else(|| panic!("{value} is not in ALL"));
        assert_eq!(expand(&format!("${{name:{name}}}")).as_deref(), Ok(value));
    }
}
