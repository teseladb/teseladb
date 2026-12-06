//! The node conformance cases of every operator in scope, run with the kernels of the CPU (026 T236, FR-128, SC-019).
//!
//! One test per operator, a ratchet over the ledger `tests/conformance-kernels.txt` of the operators whose cases
//! pass. For a listed operator the test runs its cases (T049) with [`teseladb_infer_ops::cpu_kernels`] and fails with
//! the operator's report unless every case the original passes on this platform passes. For an operator not listed it
//! checks that the registry has no kernel of it, so that a kernel lands with its line in the ledger, and prints the
//! operator's report. The report says how many cases pass and, for each one that fails, why; a case the original does
//! not pass is annotated with its reason and does not decide the test. A family of kernels runs its own tests by name,
//! `cargo test -p teseladb-infer-ops --test conformance <operator>`, and `-- --nocapture` prints every report.
//!
//! The cases are fetched with `scripts/fetch-pinned.sh scripts/conformance-cases.sha256`; the harness is in
//! `support/`. The list of tests is checked against the operators of the cases, so none is left without its test, and
//! the ledger against the list. Under Miri a listed operator runs its first case only and the others none.
//!
//! The cases run with the fastest math kernels of the CPU, or with those `TESELADB_INFER_FLOAT_KERNEL` and
//! `TESELADB_INFER_QUANT_KERNEL` name (T328): `scripts/infer-conformance.sh` runs them with each kernel of the CPU
//! forced in turn, reading the kernels and the registry from the lines two tests here print.

mod support;

use std::collections::BTreeSet;
use std::sync::OnceLock;

use support::{Case, CaseFailure, Suite, case_cpu, compare, forced_cpu, platform, run_case};
use teseladb_infer::exec::KernelRegistry;
use teseladb_infer::onnx::normalize_domain;
use teseladb_infer::tensor::{JobMemory, Tensor, TensorShape};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::QuantKernel;

/// The ledger of the operators whose cases pass.
const LEDGER: &str = include_str!("conformance-kernels.txt");
/// The first word of the lines `scripts/infer-conformance.sh` reads.
const FLOAT_KERNEL_LINE: &str = "float-kernel";
const QUANT_KERNEL_LINE: &str = "quant-kernel";
const KERNEL_LINE: &str = "kernel";

/// The operators of the ledger, in its order: every line that is not empty or a comment.
fn ledger() -> Vec<&'static str> {
    LEDGER.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect()
}

/// The first versions of the kernels of standard operator `operator` in `registry`, each once.
fn kernels_of(registry: &KernelRegistry, operator: &str) -> BTreeSet<i64> {
    registry
        .iter()
        .map(|k| k.def())
        .filter(|d| d.domain() == normalize_domain("") && d.op_name() == operator)
        .map(|d| d.since_version().0)
        .collect()
}

/// The kernels of the CPU, registered once for every test of the binary, as Miri runs them in a long time otherwise.
fn cpu_kernels() -> &'static KernelRegistry {
    static KERNELS: OnceLock<KernelRegistry> = OnceLock::new();
    KERNELS
        .get_or_init(|| teseladb_infer_ops::cpu_kernels().expect("the kernels of the CPU register"))
}

/// The test of `operator`: its cases pass when the ledger lists it, and it has no kernel when the ledger does not.
fn conformance(operator: &str) {
    let registry = cpu_kernels();
    if ledger().contains(&operator) {
        let report = Suite::load().report(registry, operator);
        println!("{report}");
        assert!(report.passes(), "{report}");
        return;
    }
    let kernels = kernels_of(registry, operator);
    assert!(
        kernels.is_empty(),
        "{operator} has kernels from versions {kernels:?} and is not in tests/conformance-kernels.txt: add its line \
         in the commit whose cases make it pass"
    );
    if !cfg!(miri) {
        println!("{}", Suite::load().report(registry, operator));
    }
}

/// The tests of the operators in two modules, from A to L and from M to Z, so that `scripts/miri-infer.sh` runs each
/// half in a stretch of its own.
macro_rules! operators {
    ($($first:ident => $first_operator:literal,)* ; $($second:ident => $second_operator:literal,)*) => {
        /// Every operator with a test, as the cases name it.
        const OPERATORS: &[&str] = &[$($first_operator,)* $($second_operator),*];
        mod a_to_l {
            $(
                #[test]
                fn $first() {
                    super::conformance($first_operator);
                }
            )*
        }
        mod m_to_z {
            $(
                #[test]
                fn $second() {
                    super::conformance($second_operator);
                }
            )*
        }
    };
}

operators! {
    abs => "Abs",
    acos => "Acos",
    acosh => "Acosh",
    add => "Add",
    and => "And",
    arg_max => "ArgMax",
    arg_min => "ArgMin",
    asin => "Asin",
    asinh => "Asinh",
    atan => "Atan",
    atanh => "Atanh",
    attention => "Attention",
    average_pool => "AveragePool",
    batch_normalization => "BatchNormalization",
    bit_cast => "BitCast",
    bit_shift => "BitShift",
    bitwise_and => "BitwiseAnd",
    bitwise_not => "BitwiseNot",
    bitwise_or => "BitwiseOr",
    bitwise_xor => "BitwiseXor",
    cast => "Cast",
    cast_like => "CastLike",
    ceil => "Ceil",
    celu => "Celu",
    clip => "Clip",
    compress => "Compress",
    concat => "Concat",
    constant => "Constant",
    constant_of_shape => "ConstantOfShape",
    conv => "Conv",
    conv_integer => "ConvInteger",
    conv_transpose => "ConvTranspose",
    cos => "Cos",
    cosh => "Cosh",
    cum_prod => "CumProd",
    cum_sum => "CumSum",
    dequantize_linear => "DequantizeLinear",
    det => "Det",
    div => "Div",
    dropout => "Dropout",
    dynamic_quantize_linear => "DynamicQuantizeLinear",
    einsum => "Einsum",
    elu => "Elu",
    equal => "Equal",
    erf => "Erf",
    exp => "Exp",
    expand => "Expand",
    eye_like => "EyeLike",
    flatten => "Flatten",
    floor => "Floor",
    gru => "GRU",
    gather => "Gather",
    gather_elements => "GatherElements",
    gather_nd => "GatherND",
    gelu => "Gelu",
    gemm => "Gemm",
    global_average_pool => "GlobalAveragePool",
    global_max_pool => "GlobalMaxPool",
    greater => "Greater",
    greater_or_equal => "GreaterOrEqual",
    hard_sigmoid => "HardSigmoid",
    hardmax => "Hardmax",
    identity => "Identity",
    if_ => "If",
    instance_normalization => "InstanceNormalization",
    is_inf => "IsInf",
    is_nan => "IsNaN",
    lstm => "LSTM",
    layer_normalization => "LayerNormalization",
    leaky_relu => "LeakyRelu",
    less => "Less",
    less_or_equal => "LessOrEqual",
    log => "Log",
    log_softmax => "LogSoftmax",
    loop_ => "Loop",
    lp_normalization => "LpNormalization",
    lp_pool => "LpPool",
    ;
    mat_mul => "MatMul",
    mat_mul_integer => "MatMulInteger",
    max => "Max",
    max_pool => "MaxPool",
    mean => "Mean",
    mean_variance_normalization => "MeanVarianceNormalization",
    min => "Min",
    mod_ => "Mod",
    mul => "Mul",
    neg => "Neg",
    non_zero => "NonZero",
    not => "Not",
    one_hot => "OneHot",
    or => "Or",
    prelu => "PRelu",
    pad => "Pad",
    pow => "Pow",
    q_linear_conv => "QLinearConv",
    q_linear_mat_mul => "QLinearMatMul",
    quantize_linear => "QuantizeLinear",
    rms_normalization => "RMSNormalization",
    rnn => "RNN",
    reciprocal => "Reciprocal",
    reduce_l1 => "ReduceL1",
    reduce_l2 => "ReduceL2",
    reduce_log_sum => "ReduceLogSum",
    reduce_log_sum_exp => "ReduceLogSumExp",
    reduce_max => "ReduceMax",
    reduce_mean => "ReduceMean",
    reduce_min => "ReduceMin",
    reduce_prod => "ReduceProd",
    reduce_sum => "ReduceSum",
    reduce_sum_square => "ReduceSumSquare",
    relu => "Relu",
    reshape => "Reshape",
    reverse_sequence => "ReverseSequence",
    rotary_embedding => "RotaryEmbedding",
    round => "Round",
    scan => "Scan",
    scatter => "Scatter",
    scatter_elements => "ScatterElements",
    scatter_nd => "ScatterND",
    selu => "Selu",
    shape => "Shape",
    shrink => "Shrink",
    sigmoid => "Sigmoid",
    sign => "Sign",
    sin => "Sin",
    sinh => "Sinh",
    size => "Size",
    slice => "Slice",
    softmax => "Softmax",
    softplus => "Softplus",
    softsign => "Softsign",
    split => "Split",
    sqrt => "Sqrt",
    squeeze => "Squeeze",
    sub => "Sub",
    sum => "Sum",
    tan => "Tan",
    tanh => "Tanh",
    tensor_scatter => "TensorScatter",
    thresholded_relu => "ThresholdedRelu",
    tile => "Tile",
    top_k => "TopK",
    transpose => "Transpose",
    trilu => "Trilu",
    unique => "Unique",
    unsqueeze => "Unsqueeze",
    where_ => "Where",
    xor => "Xor",
}

// The harness itself.

#[test]
fn a_forced_kernel_is_the_target_of_the_cases() {
    let scalar =
        forced_cpu(Some("scalar"), Some("scalar")).expect("every CPU has the scalar kernels");
    assert_eq!((scalar.float_kernel(), scalar.quant_kernel()), ("scalar", "scalar"));
    let float_only = forced_cpu(Some("scalar"), None).expect("scalar");
    assert_eq!(float_only.float_kernel(), "scalar");
    assert_eq!(float_only.quant_kernel(), QuantKernel::detect().name());
    assert_eq!(forced_cpu(None, None), Ok(teseladb_infer_ops::cpu::detected_cpu()));
    let absent = forced_cpu(Some("no-such-kernel"), None).expect_err("an unknown kernel");
    assert!(absent.contains("no-such-kernel"), "{absent}");
    let absent = forced_cpu(None, Some("no-such-kernel")).expect_err("an unknown kernel");
    assert!(absent.contains("no-such-kernel"), "{absent}");
}

/// The math kernels of this CPU, one line each (`float-kernel <name>`, `quant-kernel <name>`), which
/// `scripts/infer-conformance.sh` reads to force each one in turn.
#[test]
fn the_math_kernels_of_this_cpu() {
    let floats: Vec<&str> = FloatKernel::available().into_iter().map(FloatKernel::name).collect();
    let quants: Vec<&str> = QuantKernel::available().into_iter().map(QuantKernel::name).collect();
    for name in &floats {
        println!("{FLOAT_KERNEL_LINE} {name}");
    }
    for name in &quants {
        println!("{QUANT_KERNEL_LINE} {name}");
    }
    assert_eq!((floats[0], quants[0]), ("scalar", "scalar"));
    let cpu = case_cpu();
    assert!(floats.contains(&cpu.float_kernel()) && quants.contains(&cpu.quant_kernel()));
}

/// Every kernel of the registry, one line each (`kernel`, domain, operator, first and last version, by tabs), which
/// `scripts/infer-conformance.sh` checks the in-scope rows of the table of operators against.
#[test]
fn the_registry_lists_its_kernels() {
    let lines: Vec<String> = cpu_kernels()
        .iter()
        .map(|k| {
            let def = k.def();
            let (since, until) = def.since_version();
            format!("{KERNEL_LINE}\t{}\t{}\t{since}\t{until}", def.domain(), def.op_name())
        })
        .collect();
    for line in &lines {
        println!("{line}");
    }
    assert!(lines.iter().any(|l| l.contains("\tAbs\t")), "no kernel of Abs");
}

#[test]
fn every_operator_of_the_cases_has_its_test() {
    let tested: BTreeSet<String> = OPERATORS.iter().map(|o| o.to_string()).collect();
    assert_eq!(Suite::load().operators(), tested);
}

#[test]
fn the_ledger_names_operators_of_the_cases_once() {
    let listed = ledger();
    let unique: BTreeSet<&str> = listed.iter().copied().collect();
    assert_eq!(unique.len(), listed.len(), "an operator twice in the ledger: {listed:?}");
    let unknown: Vec<&str> = listed.iter().copied().filter(|o| !OPERATORS.contains(o)).collect();
    assert!(unknown.is_empty(), "operators of the ledger without cases: {unknown:?}");
}

#[test]
fn the_original_has_results_for_this_platform() {
    let suite = Suite::load();
    assert!(!suite.cases_of("Abs").is_empty(), "no case of Abs on {}", platform());
}

#[test]
fn a_case_without_its_kernel_fails_with_the_node_operator_and_version() {
    let suite = Suite::load();
    let case = suite.cases_of("Abs")[0].clone();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tools/conformance/node")
        .join(&case.name);
    match run_case(&KernelRegistry::new(), &dir, &case) {
        Err(CaseFailure::Failed(reason)) => {
            assert!(reason.contains("no kernel of ai.onnx Abs version 13"), "{reason}");
        }
        other => panic!("expected the missing kernel, got {other:?}"),
    }
}

#[test]
fn a_node_of_a_function_without_its_kernel_runs_as_its_body() {
    // CastLike is a function of the format: with no kernel of it, the harness expands it into its body, Cast, as the
    // session does, and the case asks for the kernel of Cast.
    let suite = Suite::load();
    let case = suite.cases_of("CastLike")[0].clone();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tools/conformance/node")
        .join(&case.name);
    match run_case(&KernelRegistry::new(), &dir, &case) {
        Err(CaseFailure::Failed(reason)) => {
            assert!(reason.contains("no kernel of ai.onnx Cast version"), "{reason}");
        }
        other => panic!("expected the missing kernel of Cast, got {other:?}"),
    }
}

#[test]
fn a_model_of_constants_alone_passes_with_no_kernel() {
    let report = Suite::load().report(&KernelRegistry::new(), "Constant");
    assert!(report.passes(), "{report}");
}

#[test]
fn a_case_of_an_opset_the_executor_refuses_is_annotated_and_decides_nothing() {
    // The three cases of Not are of opset 1; their copies at opset 7 (T049) decide the operator.
    let report = Suite::load().report(&KernelRegistry::new(), "Not");
    assert!(
        report.annotated.iter().all(|a| !a.case.ends_with("_opset7")
            && a.here.as_deref().is_some_and(|h| h.starts_with("load: "))),
        "{report}"
    );
    // Under Miri the report stops at the first case that decides: test_not_2d_opset7, after test_not_2d.
    let counts = if cfg!(miri) { (1, 1) } else { (3, 3) };
    assert_eq!((report.annotated.len(), report.required()), counts, "{report}");
    assert!(report.failures.iter().all(|(case, _)| case.ends_with("_opset7")), "{report}");
}

fn floats(values: &[f32]) -> Tensor<'static> {
    let mut memory = JobMemory::new(1 << 10);
    Tensor::from_vec(
        TensorShape::new(&[values.len()]).expect("shape"),
        values.to_vec(),
        &mut memory,
    )
    .expect("tensor")
}

#[test]
fn the_comparison_takes_the_tolerance_of_the_case() {
    let case = Case { name: String::new(), operator: String::new(), rtol: 1e-3, atol: 1e-7 };
    let want = floats(&[1000.0, 0.0, f32::NAN, f32::INFINITY]);
    assert_eq!(
        compare(&want, &floats(&[1000.9, 0.0, f32::NAN, f32::INFINITY]), case.rtol, case.atol),
        Ok(())
    );
    assert!(
        compare(&want, &floats(&[1001.1, 0.0, f32::NAN, f32::INFINITY]), case.rtol, case.atol)
            .is_err()
    );
    assert!(
        compare(&want, &floats(&[1000.0, 1e-6, f32::NAN, f32::INFINITY]), case.rtol, case.atol)
            .is_err()
    );
    assert!(
        compare(&want, &floats(&[1000.0, 0.0, 0.0, f32::INFINITY]), case.rtol, case.atol).is_err()
    );
    assert!(
        compare(&want, &floats(&[1000.0, 0.0, f32::NAN, f32::NEG_INFINITY]), case.rtol, case.atol)
            .is_err()
    );
    assert!(compare(&want, &floats(&[1000.0, 0.0, f32::NAN]), case.rtol, case.atol).is_err());
}

#[test]
fn integers_are_compared_without_rounding() {
    let mut memory = JobMemory::new(1 << 10);
    let shape = TensorShape::new(&[1]).expect("shape");
    let big =
        |v: i64, memory: &mut JobMemory| Tensor::from_vec(shape, vec![v], memory).expect("tensor");
    let want = big(i64::MAX, &mut memory);
    assert_eq!(compare(&want, &big(i64::MAX, &mut memory), 0.0, 0.0), Ok(()));
    assert!(compare(&want, &big(i64::MAX - 1, &mut memory), 0.0, 0.0).is_err());
    let other = Tensor::from_vec(shape, vec![1i32], &mut memory).expect("tensor");
    assert!(compare(&want, &other, 0.0, 0.0).is_err());
}
