//! Malformed copies of the graphs the optimizers of quantization take (026 T374): each copy goes through the levels
//! into a graph that passes its checks ([`crate::optimize::mutation_tests`]).

use super::*;
use crate::optimize::mutation_tests::{check_mutations, fewer_nodes};

macro_rules! qdq_file {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/optimize/qdq/testdata/",
            $name,
            ".onnx"
        ))
    };
}

#[test]
fn quantization_levels_keep_valid_every_malformed_graph() {
    let files: [&'static [u8]; 8] = [
        qdq_file!("qdq_conv"),
        qdq_file!("dynamic_quantize_matmul"),
        qdq_file!("dynamic_quantize_matmul_bias"),
        qdq_file!("dynamic_quantize_matmul_bias_ND"),
        qdq_file!("dynamic_quantize_matmul_bias_b_no_zp"),
        qdq_file!("matmul_integer_to_float"),
        qdq_file!("matmul_integer_to_float_int8_bias_initializer_index1"),
        qdq_file!("matmul_integer_to_float_int8_bias_initializer_index0"),
    ];
    for options in [Options::default(), Options { int8_allowed: true, ..Options::default() }] {
        let fuse = |g: &mut Graph, w: &mut Vec<Weight<'static>>| level2(g, w, options);
        for bytes in files {
            let outcome = check_mutations(&|| load_graph(bytes), &fuse, &fewer_nodes, false);
            assert!(outcome.fused + outcome.refused > 0, "{outcome:?}");
        }
        let multi = qdq_file!("qdq_with_multi_consumer_dq_nodes");
        let outcome = check_mutations(
            &|| load_graph_without_unused_opsets(multi),
            &fuse,
            &fewer_nodes,
            false,
        );
        assert!(outcome.fused + outcome.refused > 0, "{outcome:?}");
    }
}
