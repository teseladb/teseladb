// Origin: 07b735c50579ef3b8715036f775cbc2c7a220265acb447443595babb4c0b72bd
//! DynamicSlice of the old experimental set (026 T264, FR-117), which the original registers in the standard domain
//! from version 1 with its `Slice10`: the kernel of Slice from opset 10 (`tensor::layout::slice`), its starts, ends and
//! axes in inputs of 32 or 64-bit integers, on every element type.

pub(super) use crate::tensor::layout::slice::create_slice10 as create_dynamic_slice;
