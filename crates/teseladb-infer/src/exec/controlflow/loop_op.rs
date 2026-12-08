// Origin: 34fd17d0ff38accc5232b0780a9dbfb92e820eb8fd3daab2b005c333c4c102ff
// Origin: 42d0718499054514ecc0d890c0b9dd28544751c1625012bc766b305b558fef39
//! `Loop` (026 FR-117, FR-122), from the original's `Loop` (`loop.cc`).
//!
//! The body runs while the iteration number is under `M` (no `M`: no bound) and the condition holds (no `cond`:
//! true). It gets the iteration number and the condition, each of the rank its inputs declare, and the carried values;
//! it gives the next condition, the next carried values and one value per scan output. At the end the carried values
//! are the node's first outputs, and each scan output is its per-iteration values one after the other along a new
//! first axis. With no iteration the carried values are the inputs, and each scan output is empty with the rank the
//! body declares for it. Nothing bounds the iterations here: the budget of nodes of the job does, between two nodes of
//! the body (FR-122).

use super::{
    check_body_inputs, declared_dims, declared_rank, info_subgraph, place, release_all,
    set_outputs, shape, single, subgraph,
};
use crate::exec::frame::copy_tensor;
use crate::exec::kernel::{KernelContext, KernelError, KernelInfo, OpKernel};
use crate::model::Graph;
use crate::tensor::{JobMemory, Tensor};

const BODY: &str = "body";

/// The kernel of `Loop`.
#[derive(Debug)]
pub struct Loop {
    /// Carried values: the inputs after `M` and `cond`.
    carried: usize,
}

/// Builds the kernel of a `Loop` node, checking its body against its inputs and outputs as the original's `Info`.
///
/// # Errors
///
/// [`KernelError::MissingAttribute`] without a body, and [`KernelError::Invalid`] for a body with another number of
/// inputs or outputs.
pub fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let body = info_subgraph(info, BODY)?;
    let carried = info.input_count().saturating_sub(2);
    let inputs = 2 + carried;
    if body.inputs.len() != inputs {
        return Err(KernelError::Invalid(format!(
            "Graph in 'body' attribute of Loop should have {inputs} inputs. Found:{}",
            body.inputs.len()
        )));
    }
    let outputs = info.output_count();
    if body.outputs.len() != outputs + 1 {
        return Err(KernelError::Invalid(format!(
            "'Loop' node has {outputs} outputs so the subgraph requires {} but has {}",
            outputs + 1,
            body.outputs.len()
        )));
    }
    // The session's check after the kernel's own.
    check_body_inputs(info, body)?;
    Ok(Box::new(Loop { carried }))
}

/// What a running Loop holds, reserved from the memory of the job: the carried values of the last iteration and the
/// per-iteration values of each scan output.
struct Held {
    carried: Option<Vec<Tensor<'static>>>,
    scans: Vec<Vec<Tensor<'static>>>,
}

impl Held {
    fn release(self, memory: &mut JobMemory) {
        release_all(self.carried.into_iter().flatten(), memory);
        for list in self.scans {
            release_all(list, memory);
        }
    }
}

/// A scalar of `value`, of rank 0 or of shape `{1}` as the body declares input `input`.
fn scalar<T: crate::tensor::Element>(
    body: &Graph,
    input: usize,
    value: T,
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, KernelError> {
    let v = body.inputs[input];
    let rank = declared_rank(body, v).ok_or_else(|| {
        let name = body.value(v).map_or_else(String::new, |x| x.name.clone());
        KernelError::Invalid(format!("Loop subgraph input {input} has unknown shape: {name}"))
    })?;
    let dims: &[usize] = if rank == 0 { &[] } else { &[1] };
    Ok(Tensor::from_vec(shape(dims)?, vec![value], memory)?)
}

/// The scalar input `index` (`M` or `cond`), checked to hold one element.
fn scalar_input<T: crate::tensor::Element>(
    ctx: &KernelContext<'_>,
    index: usize,
    name: &str,
) -> Result<Option<T>, KernelError> {
    let Some(t) = ctx.input(index) else { return Ok(None) };
    if t.len() != 1 {
        return Err(KernelError::Invalid(format!(
            "'Loop' input '{name}' should be a scalar tensor. Got shape of {}",
            t.shape()
        )));
    }
    single::<T>(t).map(Some)
}

impl Loop {
    /// Runs the iterations; what they produce stays in `held`.
    fn iterate(
        &self,
        ctx: &mut KernelContext<'_>,
        body: &Graph,
        held: &mut Held,
    ) -> Result<(), KernelError> {
        let max_trip_count = scalar_input::<i64>(ctx, 0, "M")?.unwrap_or(i64::MAX);
        let mut condition = scalar_input::<bool>(ctx, 1, "cond")?.unwrap_or(true);
        let mut iteration: i64 = 0;
        while iteration < max_trip_count && condition {
            let inputs: Vec<&Tensor<'_>> = match &held.carried {
                Some(c) => c.iter().collect(),
                None => (0..self.carried)
                    .map(|i| ctx.required_input(i + 2))
                    .collect::<Result<_, _>>()?,
            };
            let iter_num = scalar(body, 0, iteration, ctx.memory())?;
            let cond = match scalar(body, 1, condition, ctx.memory()) {
                Ok(t) => t,
                Err(e) => {
                    iter_num.release(ctx.memory());
                    return Err(e);
                }
            };
            let ran = {
                let mut feeds: Vec<&Tensor<'_>> = vec![&iter_num, &cond];
                feeds.extend(inputs);
                ctx.run_subgraph(BODY, &feeds)
            };
            iter_num.release(ctx.memory());
            cond.release(ctx.memory());
            let mut outputs = ran?.into_iter();
            let next_condition = outputs.next().ok_or(KernelError::MissingOutput { index: 0 });
            let next_condition = next_condition.and_then(|t| {
                let value = t.as_slice::<bool>().map_err(KernelError::from).and_then(|s| {
                    s.first()
                        .copied()
                        .ok_or_else(|| KernelError::Invalid("an empty loop condition".into()))
                });
                t.release(ctx.memory());
                value
            });
            let carried: Vec<Tensor<'static>> = outputs.by_ref().take(self.carried).collect();
            if let Some(old) = held.carried.replace(carried) {
                release_all(old, ctx.memory());
            }
            for (list, t) in held.scans.iter_mut().zip(outputs) {
                list.push(t);
            }
            condition = next_condition?;
            iteration += 1;
        }
        Ok(())
    }

    /// Scan output `index` (among the scan outputs) from its per-iteration values, `first` and the rest of `values`
    /// (which starts with it), one after the other.
    fn concatenate(
        ctx: &mut KernelContext<'_>,
        output: usize,
        first: &Tensor<'static>,
        values: &[Tensor<'static>],
    ) -> Result<(), KernelError> {
        let per_iteration = *first.shape();
        let mut dims = vec![values.len()];
        dims.extend_from_slice(per_iteration.dims());
        let out = ctx.required_output(output, shape(&dims)?)?;
        let mut offset = 0;
        for v in values {
            if *v.shape() != per_iteration {
                return Err(KernelError::Invalid(format!(
                    "Inconsistent shape in loop output for output.  Expected:{per_iteration} Got:{}",
                    v.shape()
                )));
            }
            place(out, offset, v)?;
            offset += v.len();
        }
        Ok(())
    }

    /// The outputs once the iterations ended. Each iteration gave one value to every scan output, so a scan output
    /// without values is that of a Loop that ran no iteration.
    fn finish(
        &self,
        ctx: &mut KernelContext<'_>,
        body: &Graph,
        held: &mut Held,
    ) -> Result<(), KernelError> {
        let carried = match held.carried.take() {
            Some(c) => c,
            None => {
                let mut copies = Vec::with_capacity(self.carried);
                for i in 0..self.carried {
                    let input = ctx.required_input(i + 2)?;
                    match copy_tensor(input, ctx.memory()) {
                        Ok(t) => copies.push(t),
                        Err(e) => {
                            release_all(copies, ctx.memory());
                            return Err(e.into());
                        }
                    }
                }
                copies
            }
        };
        set_outputs(ctx, 0, carried)?;
        let scans = std::mem::take(&mut held.scans);
        let mut result = Ok(());
        for (j, values) in scans.into_iter().enumerate() {
            let output = self.carried + j;
            if result.is_ok() {
                result = match values.first() {
                    Some(first) => Loop::concatenate(ctx, output, first, &values),
                    None => {
                        let mut dims = vec![0];
                        dims.extend(
                            declared_dims(body, body.outputs[output + 1]).unwrap_or_default(),
                        );
                        shape(&dims).and_then(|s| ctx.required_output(output, s).map(|_| ()))
                    }
                };
            }
            release_all(values, ctx.memory());
        }
        result
    }
}

impl OpKernel for Loop {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let body = subgraph(ctx.node(), BODY)?;
        let scans = ctx.output_count().saturating_sub(self.carried);
        let mut held = Held { carried: None, scans: (0..scans).map(|_| Vec::new()).collect() };
        let result =
            self.iterate(ctx, body, &mut held).and_then(|()| self.finish(ctx, body, &mut held));
        held.release(ctx.memory());
        result
    }
}
