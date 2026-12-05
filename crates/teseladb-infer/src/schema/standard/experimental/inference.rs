// Origin: a691916bdfbafbafb4ef23cb338daf771538a99851c7fd8e464950ef02b3e4d2
// Origin: 6975c2efbe37dca417e55787f4b45afc7365493ebf2f1a31bb3c250adea5e3b3
//! The inference functions of the experimental operators the original registers in the standard domain: each takes
//! the type and shape of its first input. `DynamicSlice` has none.

use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, _since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match name {
        "Affine"
        | "MeanVarianceNormalization"
        | "ParametricSoftplus"
        | "Scale"
        | "ScaledTanh"
        | "ThresholdedRelu" => first_input,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

fn first_input(ctx: &mut InferenceContext<'_, '_>) -> Result<(), InferenceFailure> {
    ctx.propagate_shape_and_type_from_first_input()
}
