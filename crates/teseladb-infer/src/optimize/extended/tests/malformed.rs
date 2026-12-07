//! Malformed copies of the graphs the normalization and activation fusions take (026 T374): each copy is refused
//! unchanged, or fused into a graph that passes its checks ([`super::mutations`]).

use super::*;
use crate::optimize::extended::{BiasSoftmaxFusion, SkipLayerNormFusion};

type Built = (Graph, Vec<Weight<'static>>);

/// Checks the mutations of each graph file against a fusion that fuses it into operator key `op`; `strict` for a
/// single transformer (see [`super::mutations::check_mutations`]).
fn check_files(
    files: &[&'static [u8]],
    fuse: &dyn Fn(&mut Graph, &mut Vec<Weight<'static>>),
    op: &str,
    strict: bool,
) {
    for &bytes in files {
        let outcome = super::mutations::check_mutations(&|| load_graph(bytes), fuse, op, strict);
        assert!(outcome.refused > 0, "{outcome:?}");
    }
}

fn layer_norm(g: &mut Graph, w: &mut Vec<Weight<'static>>) {
    run_levels(g, w, &[&[&LayerNormFusion::new(Level::L1)], &[&LayerNormFusion::new(Level::L2)]]);
}

#[test]
fn layer_norm_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let files: [&'static [u8]; 5] = [
        graph_file!("fusion/layer_norm"),
        graph_file!("fusion/layer_norm_with_cast_2"),
        graph_file!("fusion/layer_norm_with_cast_3"),
        graph_file!("fusion/layer_norm_with_cast_4"),
        graph_file!("fusion/layer_norm_fusion_scale_bias"),
    ];
    check_files(&files, &layer_norm, "LayerNormalization", false);
    let built: Vec<Box<dyn Fn() -> Built>> = vec![
        Box::new(|| infer(build_layer_norm(18, &[-1], &[-1]), 18)),
        Box::new(|| infer(build_layer_norm(14, &[-1], &[-1]), 14)),
    ];
    for build in &built {
        let outcome = super::mutations::check_mutations(
            build.as_ref(),
            &layer_norm,
            "LayerNormalization",
            false,
        );
        assert!(outcome.refused > 0, "{outcome:?}");
    }
}

#[test]
fn simplified_layer_norm_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let fuse = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        run_levels(g, w, &[&[&SimplifiedLayerNormFusion]])
    };
    check_files(
        &[graph_file!("fusion/layer_norm_t5")],
        &fuse,
        "SimplifiedLayerNormalization",
        true,
    );
}

#[test]
fn gelu_fusions_refuse_or_keep_valid_every_malformed_graph() {
    let gelu = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        run_levels(g, w, &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2)]]);
    };
    let files: [&'static [u8]; 4] = [
        graph_file!("fusion/gelu"),
        graph_file!("fusion/gelu_format2_0"),
        graph_file!("fusion/gelu_format2_1"),
        graph_file!("fusion/gelu_format2_1_use_graph_input"),
    ];
    check_files(&files, &gelu, &contrib("Gelu"), false);
    check_files(&[graph_file!("fusion/gelu_opset20")], &gelu, "Gelu", false);
    let bias = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        run_levels(
            g,
            w,
            &[&[&GeluFusion::new(Level::L1)], &[&GeluFusion::new(Level::L2), &BiasGeluFusion]],
        );
    };
    check_files(&[graph_file!("fusion/bias_gelu_fusion")], &bias, &contrib("BiasGelu"), false);
    let onnx_bias = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        run_levels(g, w, &[&[&GeluFusion::new(Level::L2), &BiasGeluFusion]]);
    };
    check_files(
        &[graph_file!("fusion/bias_onnx_gelu_fusion")],
        &onnx_bias,
        &contrib("BiasGelu"),
        false,
    );
}

#[test]
fn fast_gelu_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let fuse =
        |g: &mut Graph, w: &mut Vec<Weight<'static>>| run_levels(g, w, &[&[&FastGeluFusion]]);
    let files: [&'static [u8]; 8] = [
        graph_file!("fusion/fast_gelu"),
        graph_file!("fusion/fast_gelu_use_graph_input"),
        graph_file!("fusion/fast_gelu_with_bias"),
        graph_file!("fusion/fast_gelu_with_bias_use_graph_input"),
        graph_file!("fusion/fast_gelu2"),
        graph_file!("fusion/fast_gelu2_use_graph_input"),
        graph_file!("fusion/fast_gelu2_with_bias"),
        graph_file!("fusion/fast_gelu2_with_bias_use_graph_input"),
    ];
    check_files(&files, &fuse, &contrib("FastGelu"), true);
}

#[test]
fn skip_layer_norm_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let fuse = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        run_levels(
            g,
            w,
            &[
                &[&LayerNormFusion::new(Level::L1)],
                &[&LayerNormFusion::new(Level::L2), &SkipLayerNormFusion],
            ],
        );
    };
    let files: [&'static [u8]; 8] = [
        graph_file!("fusion/skip_layer_norm_format1"),
        graph_file!("fusion/skip_layer_norm_format2"),
        graph_file!("fusion/skip_layer_norm_format3"),
        graph_file!("fusion/skip_layer_norm_format1_partial"),
        graph_file!("fusion/skip_layer_norm_format2_partial"),
        graph_file!("fusion/skip_layer_norm_format1_graph_output"),
        graph_file!("fusion/skip_layer_norm_format2_graph_output"),
        graph_file!("fusion/skip_layer_norm_input_output_check"),
    ];
    check_files(&files, &fuse, &contrib("SkipLayerNormalization"), false);
}

#[test]
fn bias_softmax_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let fuse = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        run_levels(g, w, &[&[&BiasSoftmaxFusion::for_gpu()]]);
    };
    check_files(
        &[graph_file!("fusion/bias_softmax_fusion_simple")],
        &fuse,
        &contrib("BiasSoftmax"),
        true,
    );
}
