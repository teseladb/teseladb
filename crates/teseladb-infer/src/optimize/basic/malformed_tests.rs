//! Malformed copies of the graphs the basic fusions take (026 T374): each copy is refused unchanged, or fused into a
//! graph that passes its checks ([`crate::optimize::mutation_tests`]).

use super::elimination::UnsqueezeElimination;
use super::elimination_tests::load_graph;
use super::fusion::{
    ConvAddFusion, ConvBNFusion, ConvMulFusion, GemmSumFusion, GemmTransposeFusion, PadFusion,
    ReshapeFusion,
};
use crate::model::{Graph, Weight};
use crate::optimize::mutation_tests::{check_mutations, fewer_nodes};
use crate::optimize::rule::{
    GraphTransformer, RewriteRule, RuleBasedTransformer, apply_transformers,
};

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// Steps of the transformer manager.
const STEPS: usize = 5;

/// Checks the mutations of each graph file against a transformer.
fn check_files(files: &[&'static [u8]], transformer: &dyn Fn() -> Box<dyn GraphTransformer>) {
    let fuse = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        // A copy the transformer refuses as an invalid model with an error is refused as well.
        let _refused = apply_transformers(&[transformer().as_ref()], g, w, STEPS);
    };
    for &bytes in files {
        let outcome = check_mutations(&|| load_graph(bytes), &fuse, &fewer_nodes, true);
        assert!(outcome.fused + outcome.refused > 0, "{outcome:?}");
    }
}

/// A transformer of the given rules.
fn rules(make: fn() -> Vec<Box<dyn RewriteRule>>) -> impl Fn() -> Box<dyn GraphTransformer> {
    move || {
        let mut t = RuleBasedTransformer::new("RuleTransformer1");
        for rule in make() {
            t.register(rule);
        }
        Box::new(t)
    }
}

#[test]
fn reshape_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let files: [&'static [u8]; 8] = [
        graph_file!("reshape"),
        graph_file!("reshape_one_const"),
        graph_file!("reshape_fusion_multiple_values_in_initializer_tensor_2"),
        graph_file!("reshape_fusion_concat_subgraph"),
        graph_file!("reshape_fusion_with_slice1"),
        graph_file!("reshape_fusion_concat_subgraph_div"),
        graph_file!("reshape_fusion_concat_subgraph_mul"),
        graph_file!("reshape_fusion_distillbert"),
    ];
    check_files(&files, &|| Box::new(ReshapeFusion));
}

#[test]
fn pad_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let files: [&'static [u8]; 4] = [
        graph_file!("fuse-pad-conv"),
        graph_file!("fuse-pad-nopadsconv"),
        graph_file!("fuse-pad-avgpool"),
        graph_file!("fuse-pad-avgpool_with_pad"),
    ];
    check_files(&files, &rules(|| vec![Box::new(PadFusion)]));
}

#[test]
fn gemm_fusions_refuse_or_keep_valid_every_malformed_graph() {
    let sums: [&'static [u8]; 4] = [
        graph_file!("gemm_sum_basic"),
        graph_file!("gemm_sum_attributes"),
        graph_file!("gemm_sum_fusion_broadcast"),
        graph_file!("gemm_sum_internal_nodes"),
    ];
    check_files(&sums, &rules(|| vec![Box::new(GemmSumFusion)]));
    let transposes: [&'static [u8]; 4] = [
        graph_file!("gemm_transpose_2inputs_transposed"),
        graph_file!("gemm_transpose_output_transposed"),
        graph_file!("gemm_transpose_inputs_output_transposed"),
        graph_file!("gemm_transpose_inputs_output_transposed_2"),
    ];
    check_files(&transposes, &rules(|| vec![Box::new(GemmTransposeFusion)]));
}

#[test]
fn conv_fusions_refuse_or_keep_valid_every_malformed_graph() {
    check_files(
        &[graph_file!("fuse-conv-mul-no-bias")],
        &rules(|| vec![Box::new(UnsqueezeElimination), Box::new(ConvMulFusion)]),
    );
    check_files(
        &[graph_file!("fuse-conv-add-no-bias")],
        &rules(|| vec![Box::new(UnsqueezeElimination), Box::new(ConvAddFusion)]),
    );
    check_files(
        &[graph_file!("fuse-conv-bn-mul-add-unsqueeze")],
        &rules(|| {
            vec![
                Box::new(UnsqueezeElimination),
                Box::new(ConvAddFusion),
                Box::new(ConvBNFusion),
                Box::new(ConvMulFusion),
            ]
        }),
    );
}
