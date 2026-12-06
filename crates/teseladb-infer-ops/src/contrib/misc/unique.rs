// Origin: c0a8eafd6c609064c0340dfb2501296375dd99e7e63eb66b1f9f9d6a4311971e
// Origin: fe1e833ab91a7b9d8c5338c5066d22c0ebf1a02037aa25ba71aaaeca3ab6564a
//! Unique of the original's own domain (026 T268, FR-117), from its kernel on the CPU (`unique.cc`, `unique.h` of
//! `contrib_ops/cpu`), for float: a vector's distinct values in the order they first appear, the place of each input
//! element among them and how many times each one appears. As the original's map of floats, two values are the same
//! when they compare equal: 0 and -0 are one value (the first seen is kept) and each NaN is a value of its own.

use std::collections::HashMap;

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};

use crate::nn::conv::conv_attributes::invalid;
use crate::nn::conv::convolution::shape_of;

/// The kernel of Unique.
struct Unique;

pub(super) fn create(_info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Unique))
}

/// The key of a float in the map: its bits, with -0 as 0; a NaN has none, as it equals no value.
fn key(value: f32) -> Option<u32> {
    if value.is_nan() {
        None
    } else if value == 0.0 {
        Some(0)
    } else {
        Some(value.to_bits())
    }
}

impl OpKernel for Unique {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        if input.shape().rank() != 1 {
            return Err(invalid("Input tensor to Unique op should be 1D"));
        }
        let data = input.as_slice::<f32>()?;
        let mut positions: HashMap<u32, usize> = HashMap::with_capacity(data.len());
        let mut uniques: Vec<f32> = Vec::new();
        let mut counts: Vec<i64> = Vec::new();
        let mut idx: Vec<i64> = Vec::with_capacity(data.len());
        for &value in data {
            let seen = key(value).and_then(|k| positions.get(&k).copied());
            let at = match seen {
                Some(at) => {
                    counts[at] += 1;
                    at
                }
                None => {
                    if let Some(k) = key(value) {
                        positions.insert(k, uniques.len());
                    }
                    uniques.push(value);
                    counts.push(1);
                    uniques.len() - 1
                }
            };
            idx.push(at as i64);
        }
        ctx.required_output(1, *input.shape())?.as_mut_slice::<i64>()?.copy_from_slice(&idx);
        let shape = shape_of(&[uniques.len() as i64])?;
        ctx.required_output(0, shape)?.as_mut_slice::<f32>()?.copy_from_slice(&uniques);
        ctx.required_output(2, shape)?.as_mut_slice::<i64>()?.copy_from_slice(&counts);
        Ok(())
    }
}
