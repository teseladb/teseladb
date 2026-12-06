// Origin: ffd119566eb0b5b31215ce64d9269d8ecfe4d9316d2fa5d89f4d1d704c9126d7
//! The activations of the recurrent operators element by element (026 T256, FR-117), from the original's
//! `rnn_activation_functors.h` of `core/providers/cpu/rnn`: each takes the value, alpha and beta, on `f32` as the
//! kernels instantiate them.

/// An activation of one value with its alpha and beta.
pub(crate) type Functor = fn(f32, f32, f32) -> f32;

fn affine(x: f32, alpha: f32, beta: f32) -> f32 {
    alpha * x + beta
}

fn relu(x: f32, _alpha: f32, _beta: f32) -> f32 {
    // The original's std::max(0.0f, x): 0 for a NaN.
    if 0.0 < x { x } else { 0.0 }
}

fn leaky_relu(x: f32, alpha: f32, _beta: f32) -> f32 {
    if x >= 0.0 { x } else { alpha * x }
}

fn thresholded_relu(x: f32, alpha: f32, _beta: f32) -> f32 {
    if x > alpha { x } else { 0.0 }
}

pub(crate) fn sigmoid(x: f32, _alpha: f32, _beta: f32) -> f32 {
    if x >= 0.0 {
        return 1.0 / (1.0 + (-x).exp());
    }
    x.exp() / (1.0 + x.exp())
}

pub(crate) fn tanh(x: f32, alpha: f32, beta: f32) -> f32 {
    2.0 * sigmoid(2.0 * x, alpha, beta) - 1.0
}

fn scaled_tanh(x: f32, alpha: f32, beta: f32) -> f32 {
    alpha * tanh(beta * x, alpha, beta)
}

fn hard_sigmoid(x: f32, alpha: f32, beta: f32) -> f32 {
    // The original's std::min(1.0f, std::max(0.0f, alpha * x + beta)).
    let v = alpha * x + beta;
    let v = if 0.0 < v { v } else { 0.0 };
    if v < 1.0 { v } else { 1.0 }
}

fn elu(x: f32, alpha: f32, _beta: f32) -> f32 {
    if x >= 0.0 { x } else { alpha * (x.exp() - 1.0) }
}

fn softsign(x: f32, _alpha: f32, _beta: f32) -> f32 {
    x / (1.0 + x.abs())
}

fn softplus(x: f32, _alpha: f32, _beta: f32) -> f32 {
    (1.0 + x.exp()).ln()
}

/// The functor of `name` in lower case, as the composed functions of `rnn_helpers.cc` pick it.
pub(crate) fn by_lower_name(name: &str) -> Option<Functor> {
    Some(match name {
        "affine" => affine,
        "relu" => relu,
        "leakyrelu" => leaky_relu,
        "thresholdedrelu" => thresholded_relu,
        "tanh" => tanh,
        "scaledtanh" => scaled_tanh,
        "sigmoid" => sigmoid,
        "hardsigmoid" => hard_sigmoid,
        "elu" => elu,
        "softsign" => softsign,
        "softplus" => softplus,
        _ => return None,
    })
}

/// The original's `GetFuncByName`: the functor of `name` as the attribute spells it, else that of `default_name`.
pub(crate) fn by_name(name: &str, default_name: &str) -> Functor {
    let pick = |n: &str| -> Option<Functor> {
        Some(match n {
            "Affine" => affine,
            "Relu" => relu,
            "LeakyRelu" => leaky_relu,
            "ThresholdedRelu" => thresholded_relu,
            "Tanh" => tanh,
            "ScaledTanh" => scaled_tanh,
            "Sigmoid" => sigmoid,
            "HardSigmoid" => hard_sigmoid,
            "Elu" => elu,
            "Softsign" => softsign,
            "Softplus" => softplus,
            _ => return None,
        })
    };
    pick(name).or_else(|| pick(default_name)).unwrap_or(tanh)
}
