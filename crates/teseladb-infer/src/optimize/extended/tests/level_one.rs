//! The options of the fusions of the first level and the names of transformers no pipeline test names (026 T374).

use super::*;
use crate::optimize::extended::GeluApproximation;
use crate::optimize::qdq::QdqS8ToU8Transformer;

/// The original's GeluFusion takes the contrib Gelu in the first level only when it is told to.
#[test]
fn gelu_fusion_in_the_first_level_writes_the_contrib_gelu_when_allowed() {
    let fused = |fusion: GeluFusion| {
        let (mut g, mut w) = load_graph(graph_file!("fusion/gelu"));
        apply_transformers(&[&fusion], &mut g, &mut w, STEPS).expect("the fusion applies");
        count(&g, &contrib("Gelu"))
    };
    assert_eq!(fused(GeluFusion::new(Level::L1)), 0);
    assert_eq!(fused(GeluFusion::with_contrib_op_in_level_1(Level::L1)), 1);
}

#[test]
fn transformers_have_their_names() {
    assert_eq!(GeluApproximation.name(), "GeluApproximation");
    let s8_to_u8 = QdqS8ToU8Transformer { weights_to_u8: false };
    assert!(!s8_to_u8.name().is_empty());
}
