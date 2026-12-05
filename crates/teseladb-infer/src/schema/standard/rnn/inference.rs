// Origin: 073fd296dd53d69f462bad7a2564c5909473ee23baced79a4862ae860002baa3
// Origin: 8127a0abd4f9f909dde2a74bafefe6752380a98a4ec7573e1a8ceab12d544d6e
//! The inference functions of the family `rnn`, from its schemas of the format: `RNN`, `GRU` and `LSTM` share one,
//! and the versions before 14 have no `layout`, which reads as its default.

use crate::shape::symbolic::{self, fail};
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::Dim;

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, _since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match name {
        "RNN" | "GRU" | "LSTM" => rnn,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

/// The format's `RNNShapeInference`, which the original's `DynamicQuantizeLSTM` also uses.
pub(crate) fn rnn(ctx: Ctx<'_, '_, '_>) -> Res {
    let directions = match ctx.attr_string("direction").as_deref().unwrap_or("forward") {
        "forward" | "reverse" => Dim::Value(1),
        "bidirectional" => Dim::Value(2),
        _ => Dim::Unknown,
    };
    let hidden = ctx.attr_int("hidden_size", -1);
    let hidden = if hidden > 0 { symbolic::dim(hidden) } else { Dim::Unknown };
    let layout = ctx.attr_int("layout", 0);
    let (mut seq, mut batch) = (Dim::Unknown, Dim::Unknown);
    if let Some(shape) = ctx.optional_input_shape(0) {
        if shape.len() != 3 {
            return Err(fail("First input tensor must have rank 3"));
        }
        let (s, b) = if layout == 0 { (0, 1) } else { (1, 0) };
        seq = shape[s].clone();
        batch = shape[b].clone();
    }
    let n = ctx.num_outputs();
    if n > 0 {
        ctx.propagate_elem(0, 0)?;
        let dims = if layout == 0 {
            vec![seq, directions.clone(), batch.clone(), hidden.clone()]
        } else {
            vec![batch.clone(), seq, directions.clone(), hidden.clone()]
        };
        ctx.set_shape(0, dims);
    }
    let state =
        if layout == 0 { vec![directions, batch, hidden] } else { vec![batch, directions, hidden] };
    for o in 1..n.min(3) {
        ctx.propagate_elem(0, o)?;
        ctx.set_shape(o, state.clone());
    }
    Ok(())
}
