// Origin: 68b39a59dd8c1a2a9de4b41d15fa5b39c8be18752e98cfcddfe1e69bffc5cf41
// Origin: 5c8cbda87463d93f7bfe7ebcefa5dda2218587cf97a94a78368a21adf830326c
//! The activation of a fused convolution (026 T264, FR-117), the original's `GetFusedActivationAttr`: the node's
//! `activation` (the identity without one) as the activation of the math library, Relu, Tanh, Sigmoid with no
//! parameter and LeakyRelu, Clip and HardSigmoid with theirs in `activation_params`.

use teseladb_infer::exec::{KernelError, KernelInfo};
use teseladb_infer_math::func::Activation;

fn invalid(message: String) -> KernelError {
    KernelError::Invalid(message)
}

/// The original's `GetFusedActivationAttr`.
///
/// # Errors
///
/// [`KernelError::Invalid`] for an activation the original does not fuse, missing parameters or a wrong count of them.
pub(crate) fn fused_activation(info: &KernelInfo<'_>) -> Result<Activation, KernelError> {
    let Some(_) = info.attribute("activation") else {
        return Ok(Activation::Identity);
    };
    let kind = info.attr_string("activation")?;
    let params_count = match kind {
        b"Relu" => return Ok(Activation::Relu),
        b"Tanh" => return Ok(Activation::Tanh),
        b"Sigmoid" => return Ok(Activation::Logistic),
        b"LeakyRelu" => 1,
        b"Clip" | b"HardSigmoid" => 2,
        other => {
            return Err(invalid(format!(
                "unimplemented activation: {}",
                String::from_utf8_lossy(other)
            )));
        }
    };
    let params = info.attr_floats("activation_params")?;
    if params.len() != params_count {
        return Err(invalid("activation_params count mismatch".to_string()));
    }
    Ok(match kind {
        b"LeakyRelu" => Activation::LeakyRelu { alpha: params[0] },
        b"Clip" => Activation::Clip { minimum: params[0], maximum: params[1] },
        _ => Activation::HardSigmoid { alpha: params[0], beta: params[1] },
    })
}
