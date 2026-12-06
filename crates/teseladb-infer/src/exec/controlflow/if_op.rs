// Origin: bfc2355a7e8bcd6f7020d1cbf0ee097b7536e050e0b5eee2b4f7fada87e5b190
// Origin: 980d34808832efb3c9924e0047f31abae395b77938201e2e0ab7d14757274eee
//! `If` (026 FR-117), from the original's `If` (`if.cc`): the one element of its condition chooses `then_branch` or
//! `else_branch`, which runs with no inputs, reading what it needs from the graphs around it, and its outputs are the
//! node's. The two branches may give outputs of different shapes (opset 11 and later).

use super::{info_subgraph, set_outputs, single};
use crate::exec::kernel::{KernelContext, KernelError, KernelInfo, OpKernel};

const THEN_BRANCH: &str = "then_branch";
const ELSE_BRANCH: &str = "else_branch";

/// The kernel of `If`.
#[derive(Debug)]
pub struct If;

/// Builds the kernel of an `If` node, which must have both branches.
///
/// # Errors
///
/// [`KernelError::MissingAttribute`] for a branch that is not there.
pub fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    info_subgraph(info, THEN_BRANCH)?;
    info_subgraph(info, ELSE_BRANCH)?;
    Ok(Box::new(If))
}

impl OpKernel for If {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let condition = ctx.required_input(0)?;
        if condition.len() != 1 {
            return Err(KernelError::Invalid(
                "If nodes condition input must have exactly one element".into(),
            ));
        }
        let branch = if single::<bool>(condition)? { THEN_BRANCH } else { ELSE_BRANCH };
        let outputs = ctx.run_subgraph(branch, &[])?;
        set_outputs(ctx, 0, outputs)
    }
}
