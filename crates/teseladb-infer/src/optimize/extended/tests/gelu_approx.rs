//! The approximation of `BiasGelu` on built graphs (026 T374): an input of no shape takes the bias length from the
//! MatMul that writes it, and inputs of another element type are left alone.

use super::*;

/// `BiasGelu(x, bias)` of a bias of 4 elements, `x` of `x_type`, written by `parent` when given: a MatMul of a second
/// input of `b_dims`, or another operator. The number of `FastGelu` after the approximation.
fn fast_gelus(x_type: ValueType, parent: Option<(&str, &[usize])>) -> usize {
    let mut b = Builder::named("bias_gelu");
    let dtype = x_type.dtype;
    let x = if let Some((op, b_dims)) = parent {
        b.input("a", ty(dtype, &[2, 3]));
        b.input("w", ty(dtype, b_dims));
        b.typed("x", x_type);
        b.node_in("", 13, "parent", op, &["a", "w"], &["x"]);
        "x"
    } else {
        b.input("x", x_type);
        "x"
    };
    b.input("bias", ty(dtype, &[4]));
    b.node_in(
        teseladb_names::ONNX_DOMAIN_CONTRIB,
        1,
        "bias_gelu",
        "BiasGelu",
        &[x, "bias"],
        &["y"],
    );
    b.output("y");
    let mut graph = b.graph;
    let mut weights = b.weights;
    apply_transformers(&[&GeluApproximation], &mut graph, &mut weights, 1).expect("it applies");
    count(&graph, &contrib("FastGelu"))
}

fn no_shape(dtype: DataType) -> ValueType {
    ValueType { dtype, shape: None }
}

#[test]
fn bias_gelu_of_an_input_of_no_shape_takes_the_bias_length_from_its_matmul() {
    assert_eq!(fast_gelus(no_shape(DataType::F32), Some(("MatMul", &[3, 4]))), 1);
    assert_eq!(fast_gelus(no_shape(DataType::F32), Some(("MatMul", &[3, 5]))), 0, "another length");
    assert_eq!(fast_gelus(no_shape(DataType::F32), Some(("Add", &[2, 3]))), 0, "no MatMul");
    assert_eq!(fast_gelus(no_shape(DataType::F32), None), 0, "a graph input");
}

/// `x * alpha -> Sigmoid -> * x` with `alpha` a scalar of 32-bit integers (the types given by hand): no alpha the
/// QuickGelu takes, so nothing is fused.
#[test]
fn quick_gelu_of_an_integer_alpha_is_not_fused() {
    let mut b = Builder::named("quick_gelu");
    b.input("x", ty(DataType::F32, &[2]));
    b.weight("alpha", DataType::I32, &[], 2i32.to_le_bytes().to_vec());
    b.node("mul1", "Mul", &["x", "alpha"], &["m"]);
    b.node("sigmoid", "Sigmoid", &["m"], &["s"]);
    b.node("mul2", "Mul", &["x", "s"], &["y"]);
    b.output("y");
    let mut graph = b.graph;
    let mut weights = b.weights;
    apply_transformers(&[&QuickGeluFusion], &mut graph, &mut weights, 1).expect("it applies");
    assert_eq!(count(&graph, &contrib("QuickGelu")), 0);
    assert_eq!(count(&graph, "Mul"), 2);
}

/// A divisor within the tolerance of the square root of two but not of its approximation is taken as well.
#[test]
fn gelu_fusion_takes_a_divisor_close_to_the_square_root_of_two() {
    let (mut g, mut w) = erf_gelu_of(DataType::F32, 17);
    let divisor = g.value_id("sqrt_two").expect("the divisor");
    let tensor = g.initializers.iter().find(|i| i.value == divisor).expect("a weight").tensor;
    w[tensor as usize].data = 1.414_225_f32.to_le_bytes().to_vec().into();
    run_levels(&mut g, &mut w, &[&[&GeluFusion::new(Level::L2)]]);
    assert_eq!(gelu_counts(&g), (1, 0, 0));
}

#[test]
fn bias_gelu_of_double_precision_is_left_alone() {
    assert_eq!(fast_gelus(ty(DataType::F64, &[2, 4]), None), 0);
    assert_eq!(fast_gelus(ty(DataType::F32, &[2, 4]), None), 1);
}
