//! The original's cases of the fusions that only pass with the whole pipeline (026 T295, FR-126): the graph through
//! the pipeline's levels as the original's session runs it, checked as the original checks it, with its outputs
//! compared with those of the graph as built or as loaded.

use teseladb_infer::model::{AttrValue, Graph};
use teseladb_infer::optimize::pipeline::TransformerLevel;
use teseladb_infer::tensor::DataType;

use super::builder::{CONTRIB, GraphBuilder, Tester, count};

const F32: DataType = DataType::F32;
const I64: DataType = DataType::I64;

// GraphTransformationTests.BiasGeluSwitchedInputOrder: the Add of the bias reads it first; the graph of every level
// gives the result of the graph as loaded within 1e-3.
#[test]
fn bias_gelu_switched_input_order() {
    Tester::new(0, TransformerLevel::Level3).tolerance(1e-3, 0.0).run_file(
        "extended/testdata/fusion/bias_gelu_fusion_format_2.onnx",
        &[("B_I", &[3072], 0.0, 1.0), ("A_I", &[3, 512, 3072], 0.0, 1.0)],
        |g| assert_eq!(count(g, CONTRIB, "BiasGelu"), 1, "{:?}", g.nodes),
    );
}

// GraphTransformationTests.FuseConvAddMul3D: the Add and the Mul after a Conv of three spatial dimensions go into its
// weight and bias at level 1.
#[test]
fn fuse_conv_add_mul_3d() {
    Tester::new(0, TransformerLevel::Level1).tolerance(1e-4, 1e-4).run_file(
        "basic/testdata/fuse-conv-add-mul-3d.onnx",
        &[("ReLU464_Output_0", &[1, 64, 12, 40, 40], 0.0, 1.0)],
        |g| assert_eq!((count(g, "", "Add"), count(g, "", "Mul")), (0, 0), "{:?}", g.nodes),
    );
}

// GraphTransformationTests.ReshapeFusionContiguousReshapesWithZeroDimExecution: two Reshapes in a row, the second
// with allowzero, over an input of no element; the fused graph keeps the shape (0, 0, 4).
#[test]
fn reshape_fusion_contiguous_reshapes_with_zero_dim_execution() {
    let build = |b: &mut GraphBuilder| {
        let x = b.input(F32, &[0, 8, 2], 0.0, 0.0);
        let shape1 = b.initializer(I64, &[3], &[4.0, 2.0, -1.0]);
        let shape2 = b.initializer(I64, &[3], &[0.0, 0.0, 4.0]);
        let (mid, y) = (b.intermediate(), b.output());
        b.node("Reshape", &[&x, &shape1], &[&mid]);
        let second = b.node("Reshape", &[&mid, &shape2], &[&y]);
        b.attribute(second, "allowzero", AttrValue::Int(1));
    };
    let check = |g: &Graph| {
        let y = g.outputs[0];
        let shape = g.value(y).and_then(|v| v.ty.as_ref()).and_then(|t| t.shape.as_ref());
        if let Some(fixed) = shape.and_then(|s| s.fixed()) {
            assert_eq!(fixed.dims(), [0, 0, 4]);
        }
    };
    Tester::new(18, TransformerLevel::Level3).run(build, check);
}

// GraphTransformationTests.GatherSliceToSplitFusion_AllSlice_GraphInput_gh_issue_24203: nameless Slices that cover
// two graph inputs whole each become a Split, and the two Splits have different names (the original's issue 24203
// gave them the same one, which stopped the session). The original's model is not in its pinned files; the graph is
// built with what the issue names.
#[test]
fn gather_slice_to_split_fusion_all_slice_graph_input_gh_issue_24203() {
    let build = |b: &mut GraphBuilder| {
        for _ in 0..2 {
            let x = b.input(F32, &[2, 6], -1.0, 1.0);
            let axes = b.initializer(I64, &[1], &[1.0]);
            for (start, end) in [(0.0, 3.0), (3.0, 6.0)] {
                let starts = b.initializer(I64, &[1], &[start]);
                let ends = b.initializer(I64, &[1], &[end]);
                let out = b.output();
                let slice = b.node("Slice", &[&x, &starts, &ends, &axes], &[&out]);
                b.name(slice, "");
            }
        }
    };
    let check = |g: &Graph| {
        let splits: Vec<&str> =
            g.nodes.iter().filter(|n| n.op_type == "Split").map(|n| n.name.as_str()).collect();
        assert_eq!(splits.len(), 2, "{:?}", g.nodes);
        assert_ne!(splits[0], splits[1]);
        assert_eq!(count(g, "", "Slice"), 0);
    };
    Tester::new(18, TransformerLevel::Level2).run(build, check);
}

// GraphTransformationTests.SimplifiedLayerNormFusionOptimizationLoopSharedPowExponent, in single precision (the
// importer turns half precision into it, so the original's half-precision fallback through inserted Casts has no
// counterpart): two Pow, ReduceMean, Add, Sqrt, Div and Mul chains that share the Pow's exponent both become a
// SimplifiedLayerNormalization, and a Conv beside them stays.
#[test]
fn simplified_layer_norm_fusion_shared_pow_exponent() {
    let build = |b: &mut GraphBuilder| {
        let exponent = b.initializer(F32, &[], &[2.0]);
        let inputs: [&[f64]; 2] = [
            &[0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0],
            &[1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 2.75],
        ];
        for data in inputs {
            let input = b.input_values(F32, &[2, 4], data);
            let epsilon = b.initializer(F32, &[], &[1e-4]);
            let scale = b.initializer(F32, &[4], &[1.0; 4]);
            let (pow, mean, add, sqrt, div) = (
                b.intermediate(),
                b.intermediate(),
                b.intermediate(),
                b.intermediate(),
                b.intermediate(),
            );
            let output = b.output();
            b.node("Pow", &[&input, &exponent], &[&pow]);
            let reduce = b.node("ReduceMean", &[&pow], &[&mean]);
            b.attribute(reduce, "axes", AttrValue::Ints(vec![-1]));
            b.node("Add", &[&mean, &epsilon], &[&add]);
            b.node("Sqrt", &[&add], &[&sqrt]);
            b.node("Div", &[&input, &sqrt], &[&div]);
            b.node("Mul", &[&div, &scale], &[&output]);
        }
        let conv_input = b.input_values(F32, &[1, 1, 5, 5], &[1.0; 25]);
        let weight = b.initializer(F32, &[1, 1, 3, 3], &[0.25; 9]);
        let bias = b.initializer(F32, &[1], &[0.0]);
        let conv_output = b.output();
        b.node("Conv", &[&conv_input, &weight, &bias], &[&conv_output]);
    };
    let check = |g: &Graph| {
        assert_eq!(count(g, "", "SimplifiedLayerNormalization"), 2, "{:?}", g.nodes);
        for op in ["Pow", "ReduceMean", "Add", "Sqrt", "Div", "Mul"] {
            assert_eq!(count(g, "", op), 0, "{op}");
        }
    };
    Tester::new(17, TransformerLevel::Level3)
        .baseline(TransformerLevel::Level1)
        .tolerance(1e-3, 1e-3)
        .run(build, check);
}
