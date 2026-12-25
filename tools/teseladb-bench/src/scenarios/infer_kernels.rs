//! `infer-kernels` scenario (026 T233, FR-112, SC-020, `contracts/embed-measures.md`): the math kernels of
//! `teseladb-infer-math` with the cases of the original's kernel bench (`test/mlas/bench` of the runtime, the bench
//! of T049), each named as the original names it so that the dashboard pairs the two sides by case name.
//!
//! The cases are those of `bench_sgemm.cpp` (every capture: the normal products, the products by a vector, `B` packed
//! beforehand and the large ones), `bench_qgemm.cpp` (every capture of `QGEMM`), `bench_symm_qgemm.cpp` (the
//! symmetric product, on the machines where the original registers it: those whose 8-bit kernel has a symmetric
//! product, [`SymmQgemm::new`], with the table [`BENCH_CASES`] of the math crate), `COMPUTESOFTMAXINPLACE` of
//! `bench_computesoftmax.cpp` and its x86_64 benchmarks of single kernels, the four benchmarks of
//! `bench_transcendental.cpp`, the casts of `bench_cast.cpp`, `RoPE<float>` of `bench_rope.cpp` ([`parts`]) and the
//! convolutions of `bench_sconv.cpp` ([`conv`]). The bench files of kernels the import leaves out (`f16` and 4-bit
//! products, blocked convolutions, quantized attention caches) have no case, as `import/runtime-files.tsv` says.
//!
//! A case runs on one CPU core: the process is pinned by the caller (`taskset -c <cpu>`, as the original's `run.sh`)
//! and `--cpu` records the core in the measure file. The original's cases split their work over a pool (8 threads in
//! `SGEMM`, the case's `Threads` in the others); here the same split runs its tasks in turn on the calling thread
//! ([`InTurn`]), so on one core both sides do the same tasks and only the original's figure carries a pool sharing the
//! core. Each repetition runs as many iterations as the first calibration found to last [`MIN_TIME`] (Google
//! Benchmark's rule) and gives the real and the CPU nanoseconds per iteration.
//!
//! `--measure <file>` writes the measure file `teseladb-runs/embed_record.py` publishes (kind `embed-kernels`);
//! `--repetitions` sets the repetitions (5 by default, as `run.sh`) and `--filter` keeps the cases whose name holds it.

use std::hint::black_box;
use std::time::{Duration, Instant};

use teseladb_infer_math::func::{self, SoftmaxMode, softmax_threaded};
use teseladb_infer_math::gemm::{
    Gemm, PackedB, PackedGemm, Transpose, gemm_batch, packed_gemm_batch,
};
use teseladb_infer_math::parallel::Parallel;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::symm::{
    BENCH_CASES, SymmPackedB, SymmQgemm, SymmQgemmData, SymmShape,
};
use teseladb_infer_math::qgemm::{
    PackedQuantB, QGemm, QuantB, QuantKernel, QuantOperand, ZeroPointB, qgemm_batch,
};

use crate::cli::Args;
use crate::client::{debug, text};
use crate::report::Report;

mod conv;
mod parts;

use conv::ConvArgs;
#[cfg(test)]
use conv::ConvShape;
use parts::SoftmaxPart;
#[cfg(test)]
use parts::{restricted_start, spare};

/// The least wall time of one repetition (`--benchmark_min_time` of `run.sh`).
pub const MIN_TIME: Duration = Duration::from_millis(500);
/// The most iterations of one repetition (Google Benchmark's `kMaxIterations`).
const MAX_ITERATIONS: u64 = 1_000_000_000;
/// The threads of the pool of every `SGEMM` case (`bench_sgemm.cpp`).
const SGEMM_THREADS: usize = 8;
/// The zero points of `QGEMM` (`bench_qgemm.cpp`) and of `SYMMQGEMM` (`bench_symm_qgemm.cpp`).
const QGEMM_ZERO_POINT_A: u8 = 29;
const QGEMM_ZERO_POINT_B: u8 = 179;
const SYMM_ZERO_POINT_A: i32 = 29;
/// The sizes of `GemmSizeProducts`, `GemmSizeWithOne` and `GemmLLMSizeProducts` of `bench_sgemm.cpp`.
const SGEMM_SIZES: [usize; 3] = [63, 255, 1023];
const LLM_M: [usize; 3] = [1, 1024, 2048];
const LLM_NK: [usize; 2] = [4096, 11008];
/// `QGemmSize` of `bench_qgemm.cpp`: `M`, `N`, `K`, batch and threads.
const QGEMM_SIZES: [[usize; 5]; 19] = [
    [1, 512, 512, 1, 1],
    [1, 512, 1024, 1, 1],
    [1, 1024, 1024, 1, 1],
    [384, 1024, 1024, 1, 4],
    [384, 1024, 3072, 1, 4],
    [384, 1024, 4096, 1, 4],
    [384, 4096, 1024, 1, 4],
    [384, 1024, 1024, 1, 16],
    [384, 1024, 3072, 1, 16],
    [384, 1024, 4096, 1, 16],
    [384, 4096, 1024, 1, 16],
    [1536, 1024, 1024, 1, 16],
    [1536, 1024, 3072, 1, 16],
    [1536, 1024, 4096, 1, 16],
    [1536, 4096, 1024, 1, 16],
    [3072, 1024, 1024, 1, 16],
    [3072, 1024, 3072, 1, 16],
    [3072, 1024, 4096, 1, 16],
    [3072, 4096, 1024, 1, 16],
];
/// The captures of `SGEMM` with their sizes: name, `B` packed, `A` transposed, `B` transposed.
const SGEMM_CAPTURES: [(&str, bool, bool, bool, Sizes); 11] = [
    ("NORMAL_NoTrans", false, false, false, Sizes::Products),
    ("NORMAL_TransA", false, true, false, Sizes::Products),
    ("NORMAL_TransB", false, false, true, Sizes::Products),
    ("NORMAL_ABTrans", false, true, true, Sizes::Products),
    ("GEMV_NoTrans", false, false, false, Sizes::WithOne),
    ("GEMV_TransA", false, true, false, Sizes::WithOne),
    ("GEMV_TransB", false, false, true, Sizes::WithOne),
    ("GEMV_ABTrans", false, true, true, Sizes::WithOne),
    ("PACKB_NoTransA", true, false, false, Sizes::Products),
    ("PACKB_TransA", true, true, false, Sizes::Products),
    ("LLM", false, false, true, Sizes::Llm),
];
/// The captures of `QGEMM`: name, `B` packed, `A` signed, `B` signed.
const QGEMM_CAPTURES: [(&str, bool, bool, bool); 6] = [
    ("UnsignedAPackB", true, false, true),
    ("UnsignedANoPackB", false, false, true),
    ("SignedAPackB", true, true, true),
    ("SignedANoPackB", false, true, true),
    ("SignedAUnsignedBPackB", true, true, false),
    ("SignedAUnsignedBNoPackB", false, true, false),
];
/// The kind of the measure file and its fields' values.
const KIND: &str = "embed-kernels";
const SIDE: &str = "teseladb";
const TOOL: &str = "teseladb-bench";
/// The commit of TeselaDB the binary was built from, in `binary`.
const COMMIT_VAR: &str = "TESELADB_COMMIT";

/// The sizes a capture of `SGEMM` applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sizes {
    /// `GemmSizeProducts`: every `M`, `N` and `K` of [`SGEMM_SIZES`].
    Products,
    /// `GemmSizeWithOne`: one of the three is 1, the other two of [`SGEMM_SIZES`].
    WithOne,
    /// `GemmLLMSizeProducts`.
    Llm,
}

impl Sizes {
    /// The `M`, `N` and `K` of each case, in the original's order (`ArgsProduct` varies the last argument fastest).
    fn shapes(self) -> Vec<[usize; 3]> {
        let product = |ms: &[usize], ns: &[usize], ks: &[usize]| -> Vec<[usize; 3]> {
            ms.iter()
                .flat_map(|&m| ns.iter().flat_map(move |&n| ks.iter().map(move |&k| [m, n, k])))
                .collect()
        };
        let s = &SGEMM_SIZES[..];
        match self {
            Sizes::Products => product(s, s, s),
            Sizes::WithOne => {
                [product(&[1], s, s), product(s, &[1], s), product(s, s, &[1])].concat()
            }
            Sizes::Llm => product(&LLM_M, &LLM_NK, &LLM_NK),
        }
    }
}

/// The kernel of a case and how the original calls it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kernel {
    /// `MlasGemm` of `f32`, with `B` packed beforehand or not.
    Sgemm { pack_b: bool, trans_a: bool, trans_b: bool },
    /// `MlasGemmBatch` of 8 bits.
    Qgemm { pack_b: bool, a_signed: bool, b_signed: bool },
    /// `MlasSymmQgemmBatch` with `A` signed.
    Symm,
    /// `MlasComputeSoftmax` of `M` rows of `N` elements.
    Softmax,
    /// A function of `M` elements of `bench_transcendental.cpp`.
    Unary(Unary),
    /// The NEON cast of `M` values of `f16` to `f32` (`to_float`) or back of `bench_cast.cpp`, the output aligned to
    /// 16 bytes or not.
    Cast { to_float: bool, aligned: bool },
    /// `MlasRotaryEmbedOneRow<float>` of one row of `M` values of `bench_rope.cpp`.
    Rope { interleaved: bool },
    /// A single softmax kernel of `bench_computesoftmax.cpp` on `M` values aligned to `byte_aligned` bytes.
    SoftmaxPart { part: SoftmaxPart, byte_aligned: usize },
    /// `MlasConv` of `bench_sconv.cpp` with the arguments of its case, on the calling thread or with its pool.
    Conv { args: ConvArgs, threaded: bool },
}

/// The functions of `bench_transcendental.cpp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unary {
    /// `MlasComputeSilu`.
    Silu,
    /// `MlasComputeLogistic` and then `MlasEltwiseMul` by the input.
    SiluUnfused,
    /// `MlasComputeGeluErf`.
    GeluErf,
    /// The input scaled by `1/√2`, `MlasComputeErf`, then `0.5 · x · (erf + 1)`.
    GeluErfUnfused,
}

/// The benchmarks of `bench_transcendental.cpp` with their function and the bounds of their input.
const UNARY: [(&str, Unary, f32); 4] = [
    ("BM_SiluDispatch", Unary::Silu, 20.0),
    ("BM_SiluUnfusedDispatch", Unary::SiluUnfused, 20.0),
    ("BM_GeluErfDispatchExact", Unary::GeluErf, 10.0),
    ("BM_GeluErfUnfusedExact", Unary::GeluErfUnfused, 10.0),
];
/// `UnaryKernelArgs` of `bench_transcendental.cpp`.
const UNARY_SIZES: [usize; 18] =
    [1, 15, 16, 31, 32, 63, 64, 127, 128, 255, 256, 511, 512, 1024, 4096, 16384, 65536, 262144];
/// `ComputeSoftmaxInplaceArgs` of `bench_computesoftmax.cpp`: the rows and the row width, each with 1 and 8 threads,
/// the buffer aligned to 64 bytes.
const SOFTMAX_SIZES: [[usize; 2]; 16] = [
    [16000, 4],
    [16000, 500],
    [48000, 3],
    [48000, 2000],
    [80000, 5],
    [80000, 2000],
    [112000, 7],
    [112000, 2000],
    [144000, 9],
    [144000, 2000],
    [176000, 11],
    [176000, 2000],
    [208000, 13],
    [208000, 2000],
    [240000, 15],
    [240000, 2000],
];
const SOFTMAX_THREADS: [usize; 2] = [1, 8];
const SOFTMAX_ALIGNMENT: usize = 64;
/// The constant `1/√2` of the unfused GELU.
const INV_SQRT_2: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// One case of the bench: its name in the original's bench, its kernel and its sizes (`M`, `N`, `K`, the batch and
/// the threads of the pool).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Case {
    pub name: String,
    kernel: Kernel,
    m: usize,
    n: usize,
    k: usize,
    batch: usize,
    threads: usize,
}

impl Case {
    /// The same case, of the same name, with `M`, `N` and `K` at most `most`: for the scenario's tests.
    /// A convolution keeps a shape that convolves and a rotary row an even length.
    #[cfg(test)]
    #[must_use]
    pub fn shrunk(&self, most: usize) -> Case {
        match self.kernel {
            Kernel::Conv { args, threaded } => Case {
                kernel: Kernel::Conv { args: conv::shrunk(args, most), threaded },
                ..self.clone()
            },
            Kernel::Rope { .. } => Case { m: (self.m.min(most) / 2 * 2).max(2), ..self.clone() },
            _ => Case {
                m: self.m.min(most),
                n: self.n.min(most),
                k: self.k.min(most),
                ..self.clone()
            },
        }
    }
}

/// Every case of the bench on this machine, in the original's order of registration.
#[must_use]
pub fn cases() -> Vec<Case> {
    let mut out = Vec::new();
    for (capture, pack_b, trans_a, trans_b, sizes) in SGEMM_CAPTURES {
        for [m, n, k] in sizes.shapes() {
            out.push(Case {
                name: format!("SGEMM/{capture}/M:{m}/N:{n}/K:{k}/real_time"),
                kernel: Kernel::Sgemm { pack_b, trans_a, trans_b },
                m,
                n,
                k,
                batch: 1,
                threads: SGEMM_THREADS,
            });
        }
    }
    let quant =
        |family: &str, capture: &str, kernel: Kernel, [m, n, k, batch, threads]: [usize; 5]| Case {
            name: format!(
                "{family}/{capture}/M:{m}/N:{n}/K:{k}/Batch:{batch}/Threads:{threads}/real_time"
            ),
            kernel,
            m,
            n,
            k,
            batch,
            threads,
        };
    for (capture, pack_b, a_signed, b_signed) in QGEMM_CAPTURES {
        let kernel = Kernel::Qgemm { pack_b, a_signed, b_signed };
        out.extend(QGEMM_SIZES.iter().map(|&size| quant("QGEMM", capture, kernel, size)));
    }
    if SymmQgemm::new(QuantKernel::detect()).is_some() {
        out.extend(
            BENCH_CASES
                .iter()
                .map(|&size| quant("SYMMQGEMM", "SignedActivation", Kernel::Symm, size)),
        );
    }
    for threads in SOFTMAX_THREADS {
        out.extend(SOFTMAX_SIZES.iter().map(|&[rows, d]| Case {
            name: format!(
                "COMPUTESOFTMAXINPLACE/ByteAligned:{SOFTMAX_ALIGNMENT}/N:{rows}/D:{d}/Threads:{threads}/real_time"
            ),
            kernel: Kernel::Softmax,
            m: rows,
            n: d,
            k: 1,
            batch: 1,
            threads,
        }));
    }
    for (bench, unary, _) in UNARY {
        out.extend(UNARY_SIZES.iter().map(|&n| Case {
            name: format!("{bench}/{n}/real_time"),
            kernel: Kernel::Unary(unary),
            m: n,
            n: 1,
            k: 1,
            batch: 1,
            threads: 1,
        }));
    }
    out.extend(parts::cast_cases());
    out.extend(parts::softmax_part_cases());
    out.extend(parts::rope_cases());
    out.extend(conv::cases());
    out
}

/// The split of the original's pool of `threads` threads with its tasks run in turn on the calling thread.
pub struct InTurn {
    pub threads: usize,
}

impl Parallel for InTurn {
    fn degree_of_parallelism(&self) -> usize {
        self.threads.max(1)
    }

    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        for task in tasks {
            task();
        }
    }
}

/// Values spread over `[low, high]`, the same on every run (the bench's `RandomVectorUniform` draws its own).
fn uniform(count: usize, seed: u64, low: f32, high: f32) -> Vec<f32> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..count)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            low + (high - low) * ((state >> 40) as f32 / (1u64 << 24) as f32)
        })
        .collect()
}

/// Bytes spread over `[low, high]` as signed values, stored as `u8` (the bench's `uint8_t(-100)` to `uint8_t(100)`).
fn bytes(count: usize, seed: u64, low: i8, high: i8) -> Vec<u8> {
    uniform(count, seed, f32::from(low), f32::from(high))
        .into_iter()
        .map(|v| v as i8 as u8)
        .collect()
}

/// The body of one iteration of a case.
type Body = Box<dyn FnMut() -> Result<(), String>>;

/// The data of a case, built once, and the body that runs its kernel once over it, as the original's loop does.
fn prepare(case: &Case) -> Result<Body, String> {
    match case.kernel {
        Kernel::Sgemm { pack_b, trans_a, trans_b } => sgemm(case, pack_b, trans_a, trans_b),
        Kernel::Qgemm { pack_b, a_signed, b_signed } => qgemm(case, pack_b, a_signed, b_signed),
        Kernel::Symm => symm(case),
        Kernel::Softmax => softmax(case),
        Kernel::Unary(unary) => unary_body(case, unary),
        Kernel::Cast { to_float, aligned } => parts::cast(case, to_float, aligned),
        Kernel::Rope { interleaved } => parts::rope(case, interleaved),
        Kernel::SoftmaxPart { part, byte_aligned } => parts::softmax_part(case, part, byte_aligned),
        Kernel::Conv { args, threaded } => conv::body(case, args, threaded),
    }
}

/// `COMPUTESOFTMAXINPLACE` of `bench_computesoftmax.cpp`: the softmax of every row. The original writes over its
/// input; here the output is a buffer of its own, since the kernel takes the two apart.
fn softmax(case: &Case) -> Result<Body, String> {
    let (rows, d) = (case.m, case.n);
    let input = uniform(rows * d, 7, -1.0, 1.0);
    let mut output = vec![0.0f32; rows * d];
    let kernel = FloatKernel::detect();
    let pool = InTurn { threads: case.threads };
    let mode = SoftmaxMode { log: false, smooth: false, sink: 0.0 };
    Ok(Box::new(move || {
        softmax_threaded(&pool, kernel, &input, &mut output, d, mode).map_err(debug)?;
        black_box(&output);
        Ok(())
    }))
}

/// The input of `bench_transcendental.cpp` (`MakeInput`): spread over `[-bound, bound]`, then 0, -0, -1 and 1 first.
fn unary_input(n: usize, bound: f32) -> Vec<f32> {
    let mut data = uniform(n, 8, -bound, bound);
    for (slot, value) in data.iter_mut().zip([0.0f32, -0.0, -1.0, 1.0]) {
        *slot = value;
    }
    data
}

/// A benchmark of `bench_transcendental.cpp`. The unfused paths write through a buffer of their own where the
/// original passes its output twice (`MlasEltwiseMul(input, output, output)`, `MlasComputeErf(output, output)`).
fn unary_body(case: &Case, unary: Unary) -> Result<Body, String> {
    let n = case.m;
    let bound = UNARY.iter().find(|u| u.1 == unary).map_or(1.0, |u| u.2);
    let input = unary_input(n, bound);
    let mut output = vec![0.0f32; n];
    let mut scratch = vec![0.0f32; n];
    let kernel = FloatKernel::detect();
    Ok(Box::new(move || {
        match unary {
            Unary::Silu => func::silu(kernel, &input, &mut output).map_err(debug)?,
            Unary::GeluErf => func::gelu_erf(kernel, &input, &mut output).map_err(debug)?,
            Unary::SiluUnfused => {
                func::logistic(kernel, &input, &mut scratch).map_err(debug)?;
                func::eltwise_mul(kernel, &input, &scratch, &mut output).map_err(debug)?;
            }
            Unary::GeluErfUnfused => {
                for (s, &x) in scratch.iter_mut().zip(&input) {
                    *s = x * INV_SQRT_2;
                }
                func::erf(kernel, &scratch, &mut output).map_err(debug)?;
                for (o, &x) in output.iter_mut().zip(&input) {
                    *o = 0.5 * x * (*o + 1.0);
                }
            }
        }
        black_box(&output);
        Ok(())
    }))
}

fn transpose(t: bool) -> Transpose {
    if t { Transpose::Yes } else { Transpose::No }
}

/// `SGEMM` of `bench_sgemm.cpp`: `C = A · B` with `alpha` 1 and `beta` 0, `B` packed beforehand or not.
fn sgemm(case: &Case, pack_b: bool, trans_a: bool, trans_b: bool) -> Result<Body, String> {
    let (m, n, k) = (case.m, case.n, case.k);
    let a = uniform(m * k, 1, -1.0, 1.0);
    let b = uniform(n * k, 2, -1.0, 1.0);
    let mut c = vec![0.0f32; m * n];
    let kernel = FloatKernel::detect();
    let pool = InTurn { threads: case.threads };
    let lda = if trans_a { m } else { k };
    if pack_b {
        // The original packs with `ldb = N` whatever the transposition (`MlasGemmPackB(.., B.data(), N, ..)`).
        let packed = PackedB::new(transpose(trans_b), n, k, &b, n).map_err(text)?;
        return Ok(Box::new(move || {
            let product = PackedGemm {
                trans_a: transpose(trans_a),
                m,
                alpha: 1.0,
                a: &a,
                lda,
                b: &packed,
                beta: 0.0,
            };
            packed_gemm_batch(&pool, kernel, &[product], vec![&mut c[..]], n).map_err(text)?;
            black_box(&c);
            Ok(())
        }));
    }
    let ldb = if trans_b { k } else { n };
    Ok(Box::new(move || {
        let product = Gemm {
            trans_a: transpose(trans_a),
            trans_b: transpose(trans_b),
            m,
            n,
            k,
            alpha: 1.0f32,
            a: &a,
            lda,
            b: &b,
            ldb,
            beta: 0.0,
        };
        gemm_batch(&pool, kernel, &[product], vec![&mut c[..]], n).map_err(text)?;
        black_box(&c);
        Ok(())
    }))
}

/// `QGEMM` of `bench_qgemm.cpp`: a batch of products of 8 bits, `B` packed beforehand or not.
fn qgemm(case: &Case, pack_b: bool, a_signed: bool, b_signed: bool) -> Result<Body, String> {
    let (m, n, k, batch) = (case.m, case.n, case.k, case.batch);
    let a = bytes(m * k * batch, 3, -100, 100);
    let b = bytes(n * k * batch, 4, -110, 110);
    let mut c = vec![0i32; m * n * batch];
    let kernel = QuantKernel::detect();
    let pool = InTurn { threads: case.threads };
    let b_of =
        |i: usize| QuantOperand { data: &b[n * k * i..n * k * (i + 1)], ld: n, signed: b_signed };
    let packed = if pack_b {
        (0..batch)
            .map(|i| PackedQuantB::new(kernel, a_signed, n, k, b_of(i)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(debug)?
    } else {
        Vec::new()
    };
    Ok(Box::new(move || {
        let products: Vec<QGemm<'_>> = (0..batch)
            .map(|i| QGemm {
                m,
                n,
                k,
                a: QuantOperand { data: &a[m * k * i..m * k * (i + 1)], ld: k, signed: a_signed },
                zero_point_a: QGEMM_ZERO_POINT_A,
                b: packed.get(i).map_or_else(
                    || {
                        QuantB::Plain(QuantOperand {
                            data: &b[n * k * i..n * k * (i + 1)],
                            ld: n,
                            signed: b_signed,
                        })
                    },
                    QuantB::Packed,
                ),
                zero_point_b: ZeroPointB::Tensor(QGEMM_ZERO_POINT_B),
            })
            .collect();
        qgemm_batch(&pool, kernel, &products, c.chunks_mut(m * n).collect(), n).map_err(debug)?;
        black_box(&c);
        Ok(())
    }))
}

/// `SYMMQGEMM` of `bench_symm_qgemm.cpp`: a batch of symmetric products with `A` signed and `B` packed.
fn symm(case: &Case) -> Result<Body, String> {
    let (m, n, k, batch, threads) = (case.m, case.n, case.k, case.batch, case.threads);
    let product =
        SymmQgemm::new(QuantKernel::detect()).ok_or("no symmetric product on this machine")?;
    // 16 bytes past `A`, as the original's holder.
    let a = bytes(m * k * batch + 16, 5, -120, 120);
    let b: Vec<i8> = bytes(n * k * batch, 6, -122, 122).into_iter().map(|v| v as i8).collect();
    let mut c = vec![0i32; m * n * batch];
    let packed: Vec<SymmPackedB> = (0..batch)
        .map(|i| product.pack_b((n, k), &b[n * k * i..n * k * (i + 1)], n, true, SYMM_ZERO_POINT_A))
        .collect::<Result<_, _>>()
        .map_err(debug)?;
    let pool = InTurn { threads };
    Ok(Box::new(move || {
        let mut data: Vec<SymmQgemmData<'_>> = c
            .chunks_mut(m * n)
            .zip(&packed)
            .enumerate()
            .map(|(i, (c, b))| SymmQgemmData { a: &a[m * k * i..], lda: k, b, c, ldc: n })
            .collect();
        let run = |tasks: &mut [&mut (dyn FnMut() + Send)]| pool.run(tasks);
        product.batch_parallel(SymmShape { m, n, k }, &mut data, threads, &run).map_err(debug)?;
        black_box(&data);
        Ok(())
    }))
}

/// One repetition: the real and CPU nanoseconds per iteration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Repetition {
    pub real_ns: f64,
    pub cpu_ns: f64,
}

/// A case measured: its name, the iterations of each repetition and the repetitions.
#[derive(Clone, Debug, PartialEq)]
pub struct Measured {
    pub name: String,
    pub iterations: u64,
    pub repetitions: Vec<Repetition>,
}

/// The CPU time of the calling thread, the clock of Google Benchmark's `cpu_time`.
fn thread_cpu() -> Result<Duration, String> {
    teseladb_sys::host::thread_cpu_nanos().map(Duration::from_nanos).map_err(text)
}

/// Runs `iterations` of `body`: the wall time and the thread's CPU time.
fn timed(body: &mut Body, iterations: u64) -> Result<(Duration, Duration), String> {
    let (cpu, start) = (thread_cpu()?, Instant::now());
    for _ in 0..iterations {
        body()?;
    }
    Ok((start.elapsed(), thread_cpu()?.saturating_sub(cpu)))
}

/// The iterations that last `min_time`, by Google Benchmark's rule: from 1, each try multiplied by
/// `1.4 · min_time / elapsed`, at most by 10 while a try lasts under a tenth of `min_time`.
fn calibrate(body: &mut Body, min_time: Duration) -> Result<u64, String> {
    let mut iterations = 1u64;
    loop {
        let (elapsed, _) = timed(body, iterations)?;
        if elapsed >= min_time || iterations >= MAX_ITERATIONS {
            return Ok(iterations);
        }
        let seconds = elapsed.as_secs_f64().max(1e-9);
        let mut multiplier = min_time.as_secs_f64() * 1.4 / seconds;
        if seconds / min_time.as_secs_f64() <= 0.1 {
            multiplier = multiplier.min(10.0);
        }
        let next = (iterations as f64 * multiplier) as u64;
        iterations = next.max(iterations + 1).min(MAX_ITERATIONS);
    }
}

/// Measures `case`: its data built once, the iterations calibrated to `min_time`, then `repetitions` repetitions.
///
/// # Errors
///
/// The kernel's error, as text.
pub fn measure(case: &Case, repetitions: usize, min_time: Duration) -> Result<Measured, String> {
    let mut body = prepare(case)?;
    let iterations = calibrate(&mut body, min_time)?;
    let per = |d: Duration| d.as_nanos() as f64 / iterations as f64;
    let repetitions = (0..repetitions.max(1))
        .map(|_| {
            timed(&mut body, iterations)
                .map(|(real, cpu)| Repetition { real_ns: per(real), cpu_ns: per(cpu) })
        })
        .collect::<Result<_, _>>()?;
    Ok(Measured { name: case.name.clone(), iterations, repetitions })
}

/// The architecture as the contract's `machine`: on Linux, the names `uname -m` gives (`aarch64`, `x86_64`).
fn machine() -> &'static str {
    std::env::consts::ARCH
}

/// The measure file of `cases` (`contracts/embed-measures.md`, kind `embed-kernels`), ended at `when` (ISO 8601 with
/// zone), of the binary `binary`, pinned to `cpu`.
#[must_use]
pub fn measure_file(
    cases: &[Measured],
    when: &str,
    binary: &str,
    cpu: u64,
) -> teseladb_json::Value {
    use teseladb_json::{Object, Value as J};
    let mut o = Object::new();
    o.insert("kind", KIND);
    o.insert("side", SIDE);
    o.insert("tool", TOOL);
    o.insert("tool_version", env!("CARGO_PKG_VERSION"));
    o.insert("when", when);
    o.insert("binary", binary);
    o.insert("source_commit", "");
    o.insert("machine", machine());
    // The executor chooses its own 8-bit kernel.
    o.insert("arm_kernel", "");
    o.insert("cores", 1u64);
    o.insert("cpu", cpu);
    let cases = cases
        .iter()
        .map(|c| {
            let mut e = Object::new();
            e.insert("name", c.name.as_str());
            e.insert("iterations", c.iterations);
            let reps = c
                .repetitions
                .iter()
                .map(|r| {
                    let mut x = Object::new();
                    x.insert("real_ns", r.real_ns);
                    x.insert("cpu_ns", r.cpu_ns);
                    J::Object(x)
                })
                .collect::<Vec<_>>();
            e.insert("repetitions", reps);
            J::Object(e)
        })
        .collect::<Vec<_>>();
    o.insert("cases", cases);
    J::Object(o)
}

/// The cases `filter` keeps: those whose name holds it, every case without it.
#[must_use]
pub fn selected(all: Vec<Case>, filter: Option<&str>) -> Vec<Case> {
    all.into_iter().filter(|c| filter.is_none_or(|f| c.name.contains(f))).collect()
}

/// Runs the scenario.
///
/// # Errors
///
/// A kernel's error, no case left by `--filter`, or the measure file that cannot be written.
pub fn run(args: &Args) -> Result<Report, String> {
    if args.target.is_some() {
        return Err(
            "the scenario infer-kernels runs the kernels in its own process: no --target".into()
        );
    }
    let chosen = selected(cases(), args.filter.as_deref());
    if chosen.is_empty() {
        return Err("no case of infer-kernels holds the --filter given".into());
    }
    let measured = chosen
        .iter()
        .map(|c| measure(c, args.repetitions, MIN_TIME))
        .collect::<Result<Vec<_>, _>>()?;
    let mut report = Report::new("infer-kernels");
    for m in &measured {
        let mut real: Vec<f64> = m.repetitions.iter().map(|r| r.real_ns).collect();
        real.sort_by(f64::total_cmp);
        report.push(&m.name, "ns", real[real.len() / 2], None);
    }
    report.notes.push(format!(
        "{} cases, {} repetitions, kernels {} and {}, on CPU {}",
        measured.len(),
        args.repetitions,
        FloatKernel::detect().name(),
        QuantKernel::detect().name(),
        args.cpu
    ));
    if let Some(path) = &args.measure {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(text)?
            .as_millis();
        let when = teseladb_bson::extjson::to_log_time(i64::try_from(now).map_err(text)?)
            .ok_or("the clock is outside the years the measure takes")?;
        let commit = std::env::var(COMMIT_VAR).ok();
        let binary = binary_of(env!("CARGO_PKG_VERSION"), commit.as_deref());
        let file = measure_file(&measured, &when, &binary, args.cpu);
        let json = teseladb_json::to_string_pretty(&file).map_err(debug)?;
        std::fs::write(path, json).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(report)
}

/// The `binary` of the measure: the bench's version, the build's profile and the commit `TESELADB_COMMIT` names.
fn binary_of(version: &str, commit: Option<&str>) -> String {
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    match commit.filter(|c| !c.is_empty()) {
        Some(c) => format!("{version} {profile} {c}"),
        None => format!("{version} {profile}"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
