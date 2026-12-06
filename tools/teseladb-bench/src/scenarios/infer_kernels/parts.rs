//! The cases of `bench_cast.cpp`, `bench_rope.cpp` and the x86_64 benchmarks of single softmax kernels of
//! `bench_computesoftmax.cpp`.
//!
//! - `BM_ConvertF16ToF32` and `BM_ConvertF32ToF16`: the NEON casts of 2^18 values of `f16`, registered on aarch64 only
//!   as the original's. The original's unaligned output starts one byte past 16; a slice of `f32` or `f16` cannot, so
//!   here it starts one element past 16, which is not aligned to 16 bytes either.
//! - `RoPE<float>`: the rotary positions of one row. `RoPE<MLFloat16>` has no case: its kernel of 16-bit floats is out
//!   of the import (`import/runtime-files.tsv`), as the importer converts those tensors to `f32`.
//! - The single kernels of the softmax, each with its kernel forced by name: on the x86_64 machines that have it, as
//!   the original registers them on x86_64. The input starts at an address aligned to the case's bytes and not to
//!   twice as many, as the original's `restrict_aligned_alloc`. Where the original writes over its input, the output
//!   here is a buffer of its own with the same alignment, since the kernels take the two apart.

use std::hint::black_box;

use teseladb_infer_math::func;
use teseladb_infer_math::platform::FloatKernel;

use super::{Body, Case, Kernel, uniform};
use crate::client::debug;

/// The values of a cast (`1 << 18`).
const CAST_COUNT: usize = 1 << 18;
/// The alignment of the cast's aligned output, and the elements past its end for the offset.
const CAST_ALIGNMENT: usize = 16;
/// The largest value of the cast's `f16` input (`RandomVectorUniform<unsigned short>(count, 0, 60000)`).
const CAST_MAX_HALF: f32 = 60_000.0;
/// The bounds of the cast's `f32` input.
const CAST_MAX_FLOAT: f32 = 30_000.0;
/// `RoPEArgs`: the rotary dimensions, each not interleaved and interleaved.
const ROPE_DIMS: [usize; 4] = [128, 256, 512, 1024];
/// The base of the angles of `RunRoPEBenchmark`.
const ROPE_BASE: f32 = 10_000.0;
/// The alignments and row widths of the single softmax kernels.
const PART_ALIGNMENTS: [usize; 6] = [4, 8, 16, 32, 64, 128];
const PART_WIDTHS: [usize; 11] = [3, 4, 5, 7, 9, 11, 13, 15, 16, 500, 2000];
/// The widths of `COMPUTESUMEXPF32KERNELAVX512F`, without 16.
const SUM_EXP_WIDTHS: [usize; 10] = [3, 4, 5, 7, 9, 11, 13, 15, 500, 2000];
/// The kernels the single softmax benchmarks force, by name.
const AVX: &str = "avx";
const AVX512F: &str = "avx512f";

/// A single softmax kernel of the original's bench.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SoftmaxPart {
    /// `MlasReduceMaximumF32KernelAvx`.
    ReduceMaxAvx,
    /// `MlasReduceMaximumF32KernelAvx512F`.
    ReduceMaxAvx512F,
    /// `MlasComputeSumExpF32KernelAvx512F`.
    SumExpAvx512F,
    /// `MlasComputeSoftmaxOutputF32KernelAvx`.
    OutputAvx,
}

/// The single kernels in the original's order of registration: benchmark, kernel, the kernel's name and the widths.
const PARTS: [(&str, SoftmaxPart, &str, &[usize]); 4] = [
    ("REDUCEMAXIMUMF32KERNELAVX", SoftmaxPart::ReduceMaxAvx, AVX, &PART_WIDTHS),
    ("REDUCEMAXIMUMF32KERNELAVX512F", SoftmaxPart::ReduceMaxAvx512F, AVX512F, &PART_WIDTHS),
    ("COMPUTESUMEXPF32KERNELAVX512F", SoftmaxPart::SumExpAvx512F, AVX512F, &SUM_EXP_WIDTHS),
    ("COMPUTESOFTMAXOUTPUTF32KERNELAVX", SoftmaxPart::OutputAvx, AVX, &PART_WIDTHS),
];

fn case(name: String, kernel: Kernel, m: usize) -> Case {
    Case { name, kernel, m, n: 1, k: 1, batch: 1, threads: 1 }
}

/// The cases of `bench_cast.cpp` on aarch64; none elsewhere.
pub(super) fn cast_cases() -> Vec<Case> {
    if !cfg!(target_arch = "aarch64") {
        return Vec::new();
    }
    [("BM_ConvertF16ToF32", true), ("BM_ConvertF32ToF16", false)]
        .into_iter()
        .flat_map(|(bench, to_float)| {
            [false, true].into_iter().map(move |aligned| {
                let name = format!("{bench}/aligned:{}/real_time", u8::from(aligned));
                case(name, Kernel::Cast { to_float, aligned }, CAST_COUNT)
            })
        })
        .collect()
}

/// The cases of `RoPE<float>` of `bench_rope.cpp`.
pub(super) fn rope_cases() -> Vec<Case> {
    ROPE_DIMS
        .into_iter()
        .flat_map(|dim| {
            [false, true].into_iter().map(move |interleaved| {
                let name = format!(
                    "RoPE<float>/rotary_emb_dim:{dim}/interleaved:{}/real_time",
                    u8::from(interleaved)
                );
                case(name, Kernel::Rope { interleaved }, dim)
            })
        })
        .collect()
}

/// The single softmax kernels this machine has.
pub(super) fn softmax_part_cases() -> Vec<Case> {
    PARTS
        .into_iter()
        .filter(|(_, _, kernel, _)| FloatKernel::by_name(kernel).is_some())
        .flat_map(|(bench, part, _, widths)| {
            PART_ALIGNMENTS.into_iter().flat_map(move |byte_aligned| {
                widths.iter().map(move |&d| {
                    let name = format!("{bench}/ByteAligned:{byte_aligned}/D:{d}/real_time");
                    case(name, Kernel::SoftmaxPart { part, byte_aligned }, d)
                })
            })
        })
        .collect()
}

/// The index of the first element of `buffer` at an address that is a multiple of `bytes`.
fn aligned_start<T>(buffer: &[T], bytes: usize) -> usize {
    let address = buffer.as_ptr().addr();
    (address.next_multiple_of(bytes) - address) / size_of::<T>()
}

/// The elements of `size` bytes a buffer needs past its data for [`restricted_start`] (`byte_aligned · 2` bytes twice,
/// as `restrict_aligned_alloc`).
pub(super) fn spare(byte_aligned: usize, size: usize) -> usize {
    4 * byte_aligned / size
}

/// The index of the first element of `buffer` at an address aligned to `byte_aligned` bytes and not to twice as many
/// (`restrict_aligned_alloc`).
pub(super) fn restricted_start(buffer: &[f32], byte_aligned: usize) -> usize {
    aligned_start(buffer, 2 * byte_aligned) + byte_aligned / size_of::<f32>()
}

/// `BM_ConvertF16ToF32` (`to_float`) or `BM_ConvertF32ToF16` of `M` values.
pub(super) fn cast(case: &Case, to_float: bool, aligned: bool) -> Result<Body, String> {
    let count = case.m;
    let kernel = FloatKernel::detect();
    let start = |aligned_index: usize| aligned_index + usize::from(!aligned);
    if to_float {
        let input: Vec<u16> =
            uniform(count, 9, 0.0, CAST_MAX_HALF).into_iter().map(|v| v as u16).collect();
        let mut output = vec![0.0f32; count + CAST_ALIGNMENT];
        let at = start(aligned_start(&output, CAST_ALIGNMENT));
        return Ok(Box::new(move || {
            func::half_to_float(kernel, &input, &mut output[at..at + count]).map_err(debug)?;
            black_box(&output);
            Ok(())
        }));
    }
    let input = uniform(count, 9, -CAST_MAX_FLOAT, CAST_MAX_FLOAT);
    let mut output = vec![0u16; count + CAST_ALIGNMENT];
    let at = start(aligned_start(&output, CAST_ALIGNMENT));
    Ok(Box::new(move || {
        func::float_to_half(kernel, &input, &mut output[at..at + count]).map_err(debug)?;
        black_box(&output);
        Ok(())
    }))
}

/// `RoPE<float>`: one row of `M` values `1, 2, …` turned by the angles `10000^(-2i/M)` (`RunRoPEBenchmark`).
pub(super) fn rope(case: &Case, interleaved: bool) -> Result<Body, String> {
    let dim = case.m;
    let input: Vec<f32> = (0..dim).map(|i| i as f32 + 1.0).collect();
    let table = if interleaved { dim / 2 } else { dim };
    let theta = |i: usize| ROPE_BASE.powf(-2.0 * i as f32 / dim as f32);
    let sin: Vec<f32> = (0..table).map(|i| theta(i).sin()).collect();
    let cos: Vec<f32> = (0..table).map(|i| theta(i).cos()).collect();
    let mut output = vec![0.0f32; dim];
    let kernel = FloatKernel::detect();
    Ok(Box::new(move || {
        func::rotary_one_row(kernel, &input, &sin, &cos, interleaved, &mut output)
            .map_err(debug)?;
        black_box(&output);
        Ok(())
    }))
}

/// A buffer of `d` elements from `restricted_start` holding `values`, and that start.
fn restricted(d: usize, byte_aligned: usize, values: &[f32]) -> (Vec<f32>, usize) {
    let mut buffer = vec![0.0f32; d + spare(byte_aligned, size_of::<f32>())];
    let start = restricted_start(&buffer, byte_aligned);
    buffer[start..start + d].copy_from_slice(values);
    (buffer, start)
}

fn forced(name: &str) -> Result<FloatKernel, String> {
    FloatKernel::by_name(name).ok_or_else(|| format!("no kernel {name} on this machine"))
}

/// A single softmax kernel of `M` elements (`D`) of `bench_computesoftmax.cpp`, with the setup its benchmark runs
/// before the loop.
pub(super) fn softmax_part(
    case: &Case,
    part: SoftmaxPart,
    byte_aligned: usize,
) -> Result<Body, String> {
    let d = case.m;
    let data = uniform(d, 10, -1.0, 1.0);
    let (input, at) = restricted(d, byte_aligned, &data);
    let (mut output, out_at) = restricted(d, byte_aligned, &vec![0.0; d]);
    let (avx, avx512f) = (forced(AVX), forced(AVX512F));
    let negative_maximum =
        || -> Result<f32, String> { Ok(-func::reduce_max(avx.clone()?, &input[at..at + d])) };
    match part {
        SoftmaxPart::ReduceMaxAvx | SoftmaxPart::ReduceMaxAvx512F => {
            let kernel = if part == SoftmaxPart::ReduceMaxAvx { avx } else { avx512f }?;
            Ok(Box::new(move || {
                black_box(func::reduce_max(kernel, &input[at..at + d]));
                Ok(())
            }))
        }
        SoftmaxPart::SumExpAvx512F => {
            let (kernel, negative) = (avx512f?, negative_maximum()?);
            Ok(Box::new(move || {
                let x = &input[at..at + d];
                let sum =
                    func::softmax_sum_exp(kernel, x, &mut output[out_at..out_at + d], negative)
                        .map_err(debug)?;
                black_box(sum);
                Ok(())
            }))
        }
        SoftmaxPart::OutputAvx => {
            let negative = negative_maximum()?;
            let x = &input[at..at + d];
            // The original sums with its AVX-512F kernel; a machine with AVX alone sums with its fastest one.
            let setup = avx512f.unwrap_or_else(|_| FloatKernel::detect());
            let sum = func::softmax_sum_exp(setup, x, &mut output[out_at..out_at + d], negative)
                .map_err(debug)?;
            let (kernel, scale) = (avx?, 1.0 / sum);
            Ok(Box::new(move || {
                func::softmax_scale(kernel, &mut output[out_at..out_at + d], scale);
                black_box(&output);
                Ok(())
            }))
        }
    }
}
