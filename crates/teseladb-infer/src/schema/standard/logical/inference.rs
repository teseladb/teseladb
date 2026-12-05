// Origin: 86383cc928eab59defbf9ab83418b8ce3aa404a984a661e7763c2794181b1a09
// Origin: 368b57cba3eb288812985186f6f074041cf2c3916c7baaec530bff96c84a171a
//! The inference functions of the family `logical`, from its schemas of the format, version by version.
//!
//! `LessOrEqual` and `GreaterOrEqual` 12 have no inference function: the original infers them through the body of
//! their function.

use crate::schema::standard::math::inference::{binary_broadcast, broadcast_shapes};
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn};
use crate::tensor::DataType;

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match (name, since) {
        ("LessOrEqual" | "GreaterOrEqual", 12) => return None,
        (
            "And" | "Or" | "Xor" | "Greater" | "Less" | "Equal" | "LessOrEqual" | "GreaterOrEqual",
            _,
        ) => binary_logical,
        ("Not", _) => unary_logical,
        ("BitShift" | "BitwiseAnd" | "BitwiseOr" | "BitwiseXor", _) => binary_broadcast,
        ("BitwiseNot", _) => bitwise_not,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

fn unary_logical(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::Bool)?;
    if ctx.has_input_shape(0) {
        ctx.propagate_shape(0, 0);
    }
    Ok(())
}

fn binary_logical(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.set_elem(0, DataType::Bool)?;
    broadcast_shapes(ctx, 0, &[0, 1])
}

fn bitwise_not(ctx: Ctx<'_, '_, '_>) -> Res {
    ctx.propagate_shape_and_type_from_first_input()
}
