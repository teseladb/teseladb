// Origin: a2e8da6ffd00cdf58e906ebf85dfb469982474e11a161e033e8f4ea7d22b644a
// Origin: 0d2d498683b40f11c0c232056419c0c294ff8117a13915a3ac31236cede4c52a
//! The gate functions of GRU and LSTM on a row of `f32` (026 T256, FR-117), from the original's namespace `deepcpu`
//! of `rnn_helpers.cc`: the clip with or without the bias, the activation in place, the LSTM's output `h(C) (.) o`,
//! the GRU's reset gate `f(r) (.) x` and its output `(1 - z) (.) g(h) + z (.) H`.
//!
//! Sigmoid and tanh in place run on the logistic and tanh of `teseladb-infer-math` where the original calls
//! `MlasComputeLogistic` and `MlasComputeTanh`; the GRU's reset and output gates keep the original's rational
//! approximation; any other activation is the functor of [`super::activation`].

use teseladb_infer::exec::KernelError;
use teseladb_infer_math::func;
use teseladb_infer_math::platform::FloatKernel;

use super::activation::{Functor, by_lower_name};
use super::helpers::ActivationEntry;
use crate::nn::conv::conv_attributes::invalid;

// The original's constants (4.89352455891786e-03f and the rest), written as the shortest decimal of the same f32.
const ALPHA_1: f32 = 4.893_524_6e-3;
const ALPHA_3: f32 = 6.372_619_5e-4;
const ALPHA_5: f32 = 1.485_722_35e-5;
const ALPHA_7: f32 = 5.122_297_3e-8;
const ALPHA_9: f32 = -8.604_672e-11;
const ALPHA_11: f32 = 2.000_188e-13;
const ALPHA_13: f32 = -2.760_768_4e-16;

const BETA_0: f32 = 4.893_525e-3;
const BETA_2: f32 = 2.268_434_7e-3;
const BETA_4: f32 = 1.185_347_1e-4;
const BETA_6: f32 = 1.198_258_4e-6;

const SIGMOID_BOUND: f32 = 20.0;
const TANH_BOUND: f32 = 10.0;

/// The original's `std::min(b, std::max(-b, x))` written as its comparisons: `clip_for_*_in_place`.
fn bound(x: f32, b: f32) -> f32 {
    if x < -b {
        -b
    } else if x > b {
        b
    } else {
        x
    }
}

/// The rational approximation of the original's `gru_*_tanh`, for `x` already bounded.
fn tanh_approx(x: f32) -> f32 {
    let x2 = x * x;
    let mut p = x2 * ALPHA_13 + ALPHA_11;
    p = x2 * p + ALPHA_9;
    p = x2 * p + ALPHA_7;
    p = x2 * p + ALPHA_5;
    p = x2 * p + ALPHA_3;
    p = x2 * p + ALPHA_1;
    p *= x;
    let mut q = x2 * BETA_6 + BETA_4;
    q = x2 * q + BETA_2;
    q = x2 * q + BETA_0;
    p / q
}

/// The original's `clip_add_bias` (with `bias`) or `clip_ignore_bias` (without).
pub(crate) fn clip_with_bias(clip: f32, bias: Option<&[f32]>, pd: &mut [f32]) {
    match bias {
        Some(pb) => {
            for (d, &b) in pd.iter_mut().zip(pb) {
                let x = *d + b;
                // std::min(clip, x), then std::max(-clip, x)
                let x = if x < clip { x } else { clip };
                *d = if -clip < x { x } else { -clip };
            }
        }
        None => {
            for d in pd.iter_mut() {
                let x = *d;
                *d = if x > clip {
                    clip
                } else if x < -clip {
                    -clip
                } else {
                    x
                };
            }
        }
    }
}

/// The activation kinds the original's `*FuncByName` tell apart.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Sigmoid,
    Tanh,
    Relu,
    Composed(Functor),
}

/// One activation of a gate with its alpha and beta.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GateActivation {
    kind: Kind,
    alpha: f32,
    beta: f32,
}

impl GateActivation {
    /// The original's `ActivationFuncByName` (and its siblings) for `entry`.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] for a name the original does not know.
    pub(crate) fn new(entry: &ActivationEntry) -> Result<GateActivation, KernelError> {
        let kind = match entry.name.as_str() {
            "sigmoid" => Kind::Sigmoid,
            "tanh" => Kind::Tanh,
            "relu" => Kind::Relu,
            name => Kind::Composed(
                by_lower_name(name)
                    .ok_or_else(|| invalid(format!("Invalid activation function of {name}")))?,
            ),
        };
        Ok(GateActivation { kind, alpha: entry.alpha, beta: entry.beta })
    }

    /// The original's `sigmoid`, `tanh`, `relu` or composed activation, in place.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] if the vectorized function refuses the row.
    pub(crate) fn apply(
        &self,
        kernel: FloatKernel,
        pd: &mut [f32],
        scratch: &mut Vec<f32>,
    ) -> Result<(), KernelError> {
        match self.kind {
            Kind::Sigmoid | Kind::Tanh => {
                scratch.clear();
                scratch.extend_from_slice(pd);
                let run =
                    if matches!(self.kind, Kind::Sigmoid) { func::logistic } else { func::tanh };
                run(kernel, scratch, pd).map_err(|e| invalid(e.to_string()))
            }
            Kind::Relu => {
                for d in pd.iter_mut() {
                    *d = d.max(0.0);
                }
                Ok(())
            }
            Kind::Composed(f) => {
                for d in pd.iter_mut() {
                    *d = f(*d, self.alpha, self.beta);
                }
                Ok(())
            }
        }
    }

    /// The original's LSTM merge function (`sigmoid_m`, `tanh_m`, `relu_m`, `composed_m`): `pd = h(ps1) (.) ps2`.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] if the vectorized function refuses the row.
    pub(crate) fn merge(
        &self,
        kernel: FloatKernel,
        (ps1, ps2): (&[f32], &[f32]),
        pd: &mut [f32],
    ) -> Result<(), KernelError> {
        match self.kind {
            Kind::Sigmoid | Kind::Tanh => {
                let run =
                    if matches!(self.kind, Kind::Sigmoid) { func::logistic } else { func::tanh };
                run(kernel, ps1, pd).map_err(|e| invalid(e.to_string()))?;
                for (d, &s) in pd.iter_mut().zip(ps2) {
                    *d *= s;
                }
            }
            Kind::Relu => {
                for ((d, &x), &s) in pd.iter_mut().zip(ps1).zip(ps2) {
                    *d = s * if x > 0.0 { x } else { 0.0 };
                }
            }
            Kind::Composed(f) => {
                for ((d, &x), &s) in pd.iter_mut().zip(ps1).zip(ps2) {
                    *d = s * f(x, self.alpha, self.beta);
                }
            }
        }
        Ok(())
    }

    /// The original's GRU reset gate (`gru_reset_gate_*`): `ps2 = f(ps2)` in place and `pd = ps1 (.) ps2`.
    pub(crate) fn reset_gate(&self, ps1: &[f32], ps2: &mut [f32], pd: &mut [f32]) {
        for ((d, r), &x) in pd.iter_mut().zip(ps2.iter_mut()).zip(ps1) {
            match self.kind {
                Kind::Tanh => {
                    *r = tanh_approx(bound(*r, TANH_BOUND));
                    *d = x * *r;
                }
                Kind::Sigmoid => {
                    *r = 0.5 * (1.0 + tanh_approx(0.5 * bound(*r, SIGMOID_BOUND)));
                    *d = x * *r;
                }
                Kind::Relu => *d = x * if *r > 0.0 { *r } else { 0.0 },
                Kind::Composed(f) => *d = x * f(*r, self.alpha, self.beta),
            }
        }
    }

    /// The original's GRU output gate (`gru_output_gate_*`): `po = (1 - pz) (.) g(ph) + pz (.) ps`.
    pub(crate) fn output_gate(&self, ph: &mut [f32], pz: &[f32], ps: &[f32], po: &mut [f32]) {
        for (((h, &z), &s), o) in ph.iter_mut().zip(pz).zip(ps).zip(po.iter_mut()) {
            *o = match self.kind {
                Kind::Tanh => {
                    *h = tanh_approx(bound(*h, TANH_BOUND));
                    (1.0 - z) * *h + z * s
                }
                Kind::Sigmoid => {
                    *h = bound(*h, SIGMOID_BOUND);
                    (1.0 - z) * 0.5 * (1.0 + tanh_approx(0.5 * *h)) + z * s
                }
                Kind::Relu => (1.0 - z) * if *h > 0.0 { *h } else { 0.0 } + z * s,
                Kind::Composed(f) => (1.0 - z) * f(*h, self.alpha, self.beta) + z * s,
            };
        }
    }
}
