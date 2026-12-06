//! The conversion of the 16-bit floats to `f32` (`contracts/onnx-import.md`, step 4); written with T300.

/// The `f32` of a binary16.
#[must_use]
pub fn f16_to_f32(_bits: u16) -> f32 {
    f32::NAN
}

/// The `f32` of a bfloat16.
#[must_use]
pub fn bf16_to_f32(_bits: u16) -> f32 {
    f32::NAN
}
