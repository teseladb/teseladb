//! The activations of the recurrent operators (026 T256, T374) against their definitions in the original's
//! `rnn_activation_functors.h`, by the name the attributes spell and by the lower-case name of the composed functions,
//! on both sides of each threshold and on a NaN, and the fall back to the default name and then to Tanh.

use crate::rnn::activation::{Functor, by_lower_name, by_name};

/// The values each activation is checked on: both sides of zero, of one and of the thresholds of the cases.
const XS: [f32; 9] = [-3.0, -1.0, -0.25, 0.0, 0.25, 0.5, 1.0, 2.5, 6.0];
const ALPHA: f32 = 0.5;
const BETA: f32 = 0.75;

fn definition(name: &str) -> fn(f32) -> f32 {
    match name {
        "Affine" => |x| ALPHA * x + BETA,
        "Relu" => |x| x.max(0.0),
        "LeakyRelu" => |x| if x >= 0.0 { x } else { ALPHA * x },
        "ThresholdedRelu" => |x| if x > ALPHA { x } else { 0.0 },
        "Tanh" => |x| x.tanh(),
        "ScaledTanh" => |x| ALPHA * (BETA * x).tanh(),
        "Sigmoid" => |x| 1.0 / (1.0 + (-x).exp()),
        "HardSigmoid" => |x| (ALPHA * x + BETA).clamp(0.0, 1.0),
        "Elu" => |x| if x >= 0.0 { x } else { ALPHA * (x.exp() - 1.0) },
        "Softsign" => |x| x / (1.0 + x.abs()),
        "Softplus" => |x| (1.0 + x.exp()).ln(),
        _ => unreachable!("{name}"),
    }
}

const NAMES: [&str; 11] = [
    "Affine",
    "Relu",
    "LeakyRelu",
    "ThresholdedRelu",
    "Tanh",
    "ScaledTanh",
    "Sigmoid",
    "HardSigmoid",
    "Elu",
    "Softsign",
    "Softplus",
];

fn check(f: Functor, name: &str) {
    let want = definition(name);
    for x in XS {
        let (got, w) = (f(x, ALPHA, BETA), want(x));
        assert!((got - w).abs() <= 1e-6, "{name}({x}) = {got}, expected {w}");
    }
}

#[test]
fn every_activation_is_its_definition_by_either_name() {
    for name in NAMES {
        check(by_name(name, "Sigmoid"), name);
        let lower = by_lower_name(&name.to_ascii_lowercase()).expect("a known lower-case name");
        check(lower, name);
    }
    assert!(by_lower_name("gelu").is_none());
}

#[test]
fn an_unknown_name_takes_the_default_and_then_tanh() {
    check(by_name("Gelu", "Softsign"), "Softsign");
    check(by_name("Gelu", "Swish"), "Tanh");
}

#[test]
fn the_clamping_activations_give_zero_for_a_nan() {
    for name in ["Relu", "HardSigmoid", "ThresholdedRelu"] {
        assert_eq!(by_name(name, "Tanh")(f32::NAN, ALPHA, BETA), 0.0, "{name}");
    }
    // HardSigmoid saturates at one.
    assert_eq!(by_name("HardSigmoid", "Tanh")(10.0, ALPHA, BETA), 1.0);
}
