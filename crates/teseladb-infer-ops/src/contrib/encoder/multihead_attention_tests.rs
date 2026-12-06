// Origin: d6ef65f2bba218b7255b1ff8dabd508720d27da7dada43bc2a446c1d247e672f
// Origin: f1bd809c141335aee601d5380c8d4c43306edbcce1f172c351d41e6cdd6ae57d
// Origin: 2fe17df7a042e8772b032fccfb4e9b543b702472460ee00457e15283ba4ffc0b
// Origin: 0f6100f4f83fe527be5669647966bb069398ac3f5c253835ed25130df5629532
// Origin: 762dec97a4dcf17501b781303eac5403200a20a78437f6a0fd54a4989fa82516
//! The tests of MultiHeadAttention of the original's own domain (026 T261), translated from the original's
//! `test/contrib_ops/multihead_attention_op_test.cc` with the data of `attention_op_test_helper.cc`, which reads its
//! tensors from `testdata/attention/attention_test_data.txt` (`tensors_from_file.cc`). The file comes from the pinned
//! copy of the original: `scripts/fetch-pinned.sh scripts/runtime-origin.sha256` brings it to `.tools/runtime-origin/`.
//!
//! Each data test runs as the original's `RunMultiHeadAttentionTests` runs it on the CPU: with the attention by blocks
//! turned off (the original's `AttentionKernel_Unfused`, its variable `ORT_DISABLE_FLASH_ATTENTION` set), then with the
//! kernel as registered (`AttentionKernel_Default`). Here the variable is the kernel's option, which the test sets in a
//! registry of its own; one more run gives the kernel a second-level cache of [`SMALL_L2_CACHE_BYTES`], as the program
//! gives the size it reads from its system, so the blocks split the queries and the keys of every case on every
//! machine.
//!
//! The original's tests that do not run on its CPU provider stay out: those that turn the CPU off
//! (`CrossAttention_Batch2_HeadSize32_RightSidePadding_Mask1D` and `_Mask2D`,
//! `CrossAttention_Batch1_HeadSize32_LeftSidePadding_Mask2D`, `SelfAttention_WithPast_WithAttnBias_ForT5`,
//! `SelfAttention_PastPresentBufferShare_UsingDMMHAInsideMHA` and `CrossAttention_DiffSequenceLengths_UsingDMMHAInsideMHA`),
//! those whose data has only 16-bit floats, which the CPU kernel does not register
//! (`CrossAttention_Batch2_HeadSize32_NoBias_NoMask_PackedKV`, `SelfAttention_Batch2_HeadSize32_NoBias_NoMask_PackedQKV`
//! and `AttentionCutlassRelPosBias`), and the disabled `CrossAttention_WithPastPassedInDirectly_NoMask`. The original
//! also loads `packed_multihead_attention_test_data.txt`, whose tensors only the tests of another operator read.

use std::collections::HashMap;
use std::sync::OnceLock;

use teseladb_infer::exec::{KernelError, KernelInfo, KernelRegistry, OpKernel};
#[cfg(target_arch = "aarch64")]
use teseladb_infer_math::platform::cache::{SysfsCache, l2_from_sysfs};
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::multihead_attention::{Options, create_with, register_with};
use crate::tests::support::OpTester;

const MULTI_HEAD_ATTENTION: &str = "MultiHeadAttention";
const CONTRIB_VERSION: i64 = 1;
/// The `mask_filter_value` of the original's tests.
const MASK_FILTER_VALUE: f32 = -10000.0;
/// The absolute tolerance of the float outputs of `RunMultiHeadAttentionTest`; its relative tolerance is 0.
const ABS_ERROR: f64 = 0.02;
/// The second-level cache of the extra run of the attention by blocks: blocks of 1 to 6 keys for the head sizes of the
/// data.
const SMALL_L2_CACHE_BYTES: usize = 4096;
/// The repository, from the crate's folder.
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// The pinned list of the copy of the original, whose files `scripts/fetch-pinned.sh` brings to [`PINNED_DIR`].
const PINNED_LIST: &str = "scripts/runtime-origin.sha256";
/// Where the pinned files go, under the repository.
const PINNED_DIR: &str = ".tools/runtime-origin";
/// The end of the path of the test data in the pinned list.
const TEST_DATA_SUFFIX: &str = "/test/testdata/attention/attention_test_data.txt";

/// The original's `LoadTensorsFromFile`: blocks of a `name:` line, lines of comma-separated floats and a `===` line.
fn load_tensors_from_file(text: &str) -> HashMap<String, Vec<f32>> {
    let mut tensors = HashMap::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.is_empty() {
            continue;
        }
        let name = line
            .strip_prefix("name:")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| panic!("Failed to find name in line:{line}"));
        let mut values = Vec::new();
        for line in lines.by_ref() {
            if line.is_empty() {
                continue;
            }
            if line.starts_with("===") {
                break;
            }
            for token in line.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                let value = token.parse::<f32>().unwrap_or_else(|_| {
                    panic!("Failed to parse float from name='{name}, token='{token}")
                });
                values.push(value);
            }
        }
        assert!(!values.is_empty(), "No values for name={name}");
        assert!(
            tensors.insert(name.to_string(), values).is_none(),
            "Failed to insert: duplicated name={name}"
        );
    }
    tensors
}

/// The text of the original's test data: its path is the one the pinned list gives it, under the folder the files
/// are fetched to. The reading is the test's own (the crate reads no file, principle II).
#[cfg(test)]
fn read_test_data() -> String {
    let read = |path: &str| {
        std::fs::read_to_string(path).unwrap_or_else(|e| {
            panic!(
                "Cannot open file:{path} ({e}); fetch it with scripts/fetch-pinned.sh {PINNED_LIST}"
            )
        })
    };
    let list = read(&format!("{REPOSITORY}/{PINNED_LIST}"));
    let relative = list
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .find(|path| path.ends_with(TEST_DATA_SUFFIX))
        .unwrap_or_else(|| panic!("{PINNED_LIST} has no file ending in {TEST_DATA_SUFFIX}"));
    read(&format!("{REPOSITORY}/{PINNED_DIR}/{relative}"))
}

/// The original's `LoadTensor`: the tensor `name` of the test data, read once.
fn load_tensor(name: &str) -> Vec<f32> {
    static TENSORS: OnceLock<HashMap<String, Vec<f32>>> = OnceLock::new();
    let tensors = TENSORS.get_or_init(|| load_tensors_from_file(&read_test_data()));
    tensors.get(name).unwrap_or_else(|| panic!("Failed to find key:{name}")).clone()
}

/// The original's `AttentionMaskType`, as the tests that run on its CPU provider give the shape of `key_padding_mask`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MaskType {
    #[default]
    None,
    KeyPadding2d,
}

/// The original's `AttentionTestData`, the fields of the tests that run on its CPU provider. None of their data skips
/// a kernel the CPU provider runs, so the list of kernels to skip is not kept.
#[derive(Clone, Debug, Default)]
struct AttentionTestData {
    hidden_size: usize,
    v_hidden_size: usize,
    num_heads: usize,
    batch_size: usize,
    sequence_length: usize,
    kv_sequence_length: usize,
    mask_type: MaskType,
    key_padding_mask_data: Vec<i32>,
    query_data: Vec<f32>,
    key_data: Vec<f32>,
    value_data: Vec<f32>,
    bias_data: Vec<f32>,
    past_key_data: Vec<f32>,
    past_value_data: Vec<f32>,
    present_key_data: Vec<f32>,
    present_value_data: Vec<f32>,
    fp32_output_data: Vec<f32>,
    is_static_kv: bool,
}

/// The kernel with the attention by blocks turned off, as the original's `ORT_DISABLE_FLASH_ATTENTION=1`.
fn create_unfused(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with(info, Options { disable_flash: true, ..Options::detect() })
}

fn unfused_registry() -> &'static KernelRegistry {
    static REGISTRY: OnceLock<KernelRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = KernelRegistry::new();
        register_with(&mut registry, create_unfused).expect("registry of the test");
        registry
    })
}

/// How a data test runs the kernel.
#[derive(Clone, Copy)]
enum KernelRun {
    /// The attention by blocks off (the original's `AttentionKernel_Unfused`).
    Unfused,
    /// The kernel as the executor registers it (the original's `AttentionKernel_Default`).
    Registered,
    /// The kernel as registered, the run given a second-level cache of these bytes, as the node gives the size it read
    /// ([`SMALL_L2_CACHE_BYTES`] for blocks that split every case).
    Cache(usize),
}

/// The original's `RunMultiHeadAttentionTest` on the CPU in 32-bit floats.
fn run_multi_head_attention_test(d: &AttentionTestData, run: KernelRun) {
    let (b, s, n) = (d.batch_size, d.sequence_length, d.num_heads);
    let kv = if d.kv_sequence_length == 0 { s } else { d.kv_sequence_length };
    let head_size = d.hidden_size / n;
    let kv_rows = if d.is_static_kv { kv } else { s };

    let mut tester =
        OpTester::with_domain(MULTI_HEAD_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    match run {
        KernelRun::Unfused => tester.set_registry(unfused_registry()),
        KernelRun::Registered => &mut tester,
        KernelRun::Cache(bytes) => tester.set_l2_cache_size(bytes),
    };
    tester.add_attribute_int("num_heads", n as i64);
    tester.add_attribute_int("unidirectional", 0);
    tester.add_attribute_float("mask_filter_value", MASK_FILTER_VALUE);

    let past_key_dims = [b, n, kv, head_size];
    tester.add_input::<f32>(&[b, s, d.hidden_size], &d.query_data);
    if !d.key_data.is_empty() {
        tester.add_input::<f32>(&[b, kv_rows, d.hidden_size], &d.key_data);
    } else if !d.past_key_data.is_empty() && d.is_static_kv {
        tester.add_input::<f32>(&past_key_dims, &d.past_key_data);
    } else {
        tester.add_optional_input_edge::<f32>();
    }
    if !d.value_data.is_empty() {
        tester.add_input::<f32>(&[b, kv_rows, d.v_hidden_size], &d.value_data);
    } else if !d.past_value_data.is_empty() && d.is_static_kv {
        tester.add_input::<f32>(&past_key_dims, &d.past_value_data);
    } else {
        tester.add_optional_input_edge::<f32>();
    }
    if d.bias_data.is_empty() {
        tester.add_optional_input_edge::<f32>();
    } else {
        tester.add_input::<f32>(&[2 * d.hidden_size + d.v_hidden_size], &d.bias_data);
    }
    if d.key_padding_mask_data.is_empty() {
        tester.add_optional_input_edge::<i32>();
    } else {
        let dims = match d.mask_type {
            MaskType::KeyPadding2d => vec![b, kv],
            MaskType::None => vec![3 * b + 2],
        };
        tester.add_input::<i32>(&dims, &d.key_padding_mask_data);
    }
    tester.add_optional_input_edge::<f32>();
    if !d.past_key_data.is_empty() && !d.is_static_kv {
        tester.add_input::<f32>(&past_key_dims, &d.past_key_data);
    } else {
        tester.add_optional_input_edge::<f32>();
    }
    if !d.past_value_data.is_empty() && !d.is_static_kv {
        tester.add_input::<f32>(&past_key_dims, &d.past_value_data);
    } else {
        tester.add_optional_input_edge::<f32>();
    }
    tester.add_optional_input_edge::<i32>();
    tester.add_optional_input_edge::<i32>();

    tester.add_output::<f32>(&[b, s, d.v_hidden_size], &d.fp32_output_data);
    let present_dims = [b, n, if d.is_static_kv { kv } else { s + kv }, head_size];
    if d.present_key_data.is_empty() {
        tester.add_optional_output_edge::<f32>();
    } else {
        tester.add_output::<f32>(&present_dims, &d.present_key_data);
    }
    if d.present_value_data.is_empty() {
        tester.add_optional_output_edge::<f32>();
    } else {
        tester.add_output::<f32>(&present_dims, &d.present_value_data);
    }
    tester.add_optional_output_edge::<f32>();
    tester.set_output_abs_err(ABS_ERROR).set_output_rel_err(0.0);
    tester.run();
}

/// The original's `RunMultiHeadAttentionTests` on the CPU, and the extra run with small blocks.
fn run_multi_head_attention_tests(d: &AttentionTestData) {
    assert!(!d.fp32_output_data.is_empty(), "a test the original does not run on its CPU provider");
    run_multi_head_attention_test(d, KernelRun::Unfused);
    run_multi_head_attention_test(d, KernelRun::Registered);
    run_multi_head_attention_test(d, KernelRun::Cache(SMALL_L2_CACHE_BYTES));
}

fn get_cross_attention_data_head_size40() -> AttentionTestData {
    AttentionTestData {
        hidden_size: 80,
        v_hidden_size: 80,
        num_heads: 2,
        batch_size: 2,
        sequence_length: 3,
        kv_sequence_length: 5,
        query_data: load_tensor("CrossAttentionData_HeadSize40.query_data"),
        key_data: load_tensor("CrossAttentionData_HeadSize40.key_data"),
        value_data: load_tensor("CrossAttentionData_HeadSize40.value_data"),
        bias_data: load_tensor("CrossAttentionData_HeadSize40.bias_data"),
        fp32_output_data: load_tensor("CrossAttentionData_HeadSize40.fp32_output_data"),
        is_static_kv: true,
        ..AttentionTestData::default()
    }
}

fn get_cross_attention_data_head_size40_no_bias() -> AttentionTestData {
    AttentionTestData {
        bias_data: Vec::new(),
        fp32_output_data: load_tensor("CrossAttentionData_HeadSize40_NoBias.fp32_output_data"),
        ..get_cross_attention_data_head_size40()
    }
}

fn get_cross_attention_data_head_size16_8() -> AttentionTestData {
    AttentionTestData {
        hidden_size: 48,
        v_hidden_size: 24,
        num_heads: 3,
        batch_size: 2,
        sequence_length: 1,
        kv_sequence_length: 3,
        query_data: load_tensor("CrossAttentionData_HeadSize16_8.query_data"),
        key_data: load_tensor("CrossAttentionData_HeadSize16_8.key_data"),
        value_data: load_tensor("CrossAttentionData_HeadSize16_8.value_data"),
        bias_data: load_tensor("CrossAttentionData_HeadSize16_8.bias_data"),
        fp32_output_data: load_tensor("CrossAttentionData_HeadSize16_8.fp32_output_data"),
        is_static_kv: true,
        ..AttentionTestData::default()
    }
}

fn get_cross_attention_data_head_size16_8_no_bias() -> AttentionTestData {
    AttentionTestData {
        bias_data: Vec::new(),
        fp32_output_data: load_tensor("CrossAttentionData_HeadSize16_8_NoBias.fp32_output_data"),
        ..get_cross_attention_data_head_size16_8()
    }
}

fn get_cross_attention_data_head_size16() -> AttentionTestData {
    AttentionTestData {
        hidden_size: 32,
        v_hidden_size: 32,
        num_heads: 2,
        batch_size: 1,
        sequence_length: 2,
        kv_sequence_length: 3,
        query_data: load_tensor("CrossAttentionData_HeadSize16.query_data"),
        key_data: load_tensor("CrossAttentionData_HeadSize16.key_data"),
        value_data: load_tensor("CrossAttentionData_HeadSize16.value_data"),
        bias_data: load_tensor("CrossAttentionData_HeadSize16.bias_data"),
        fp32_output_data: load_tensor("CrossAttentionData_HeadSize16.fp32_output_data"),
        is_static_kv: true,
        ..AttentionTestData::default()
    }
}

fn get_cross_attention_data_head_size16_no_bias() -> AttentionTestData {
    AttentionTestData {
        bias_data: Vec::new(),
        fp32_output_data: load_tensor("CrossAttentionData_HeadSize16_NoBias.fp32_output_data"),
        ..get_cross_attention_data_head_size16()
    }
}

fn get_cross_attention_data_head_size8() -> AttentionTestData {
    AttentionTestData {
        hidden_size: 16,
        v_hidden_size: 16,
        num_heads: 2,
        batch_size: 1,
        sequence_length: 2,
        kv_sequence_length: 3,
        query_data: load_tensor("CrossAttention_Batch1_HeadSize8.query_data"),
        key_data: load_tensor("CrossAttention_Batch1_HeadSize8.key_data"),
        value_data: load_tensor("CrossAttention_Batch1_HeadSize8.value_data"),
        bias_data: load_tensor("CrossAttention_Batch1_HeadSize8.bias_data"),
        fp32_output_data: load_tensor("CrossAttention_Batch1_HeadSize8.output"),
        is_static_kv: true,
        ..AttentionTestData::default()
    }
}

fn get_cross_attention_data_head_size8_no_bias() -> AttentionTestData {
    AttentionTestData {
        bias_data: Vec::new(),
        fp32_output_data: load_tensor("CrossAttention_Batch1_HeadSize8_NoBias.output"),
        ..get_cross_attention_data_head_size8()
    }
}

fn get_cross_attention_data_with_past() -> AttentionTestData {
    AttentionTestData {
        hidden_size: 8,
        v_hidden_size: 8,
        num_heads: 2,
        batch_size: 1,
        sequence_length: 2,
        kv_sequence_length: 3,
        mask_type: MaskType::KeyPadding2d,
        key_padding_mask_data: vec![1, 1, 1],
        query_data: load_tensor("CrossAttentionDataWithPast.query_data"),
        // The past key and value data will be passed to the kernel as input 'key' and 'value'.
        past_key_data: load_tensor("CrossAttentionDataWithPast.past_key_data"),
        past_value_data: load_tensor("CrossAttentionDataWithPast.past_value_data"),
        fp32_output_data: load_tensor("CrossAttentionDataWithPast.fp32_output_data"),
        is_static_kv: true,
        ..AttentionTestData::default()
    }
}

fn get_cross_attention_data_diff_sequence_lengths() -> AttentionTestData {
    AttentionTestData {
        hidden_size: 8,
        v_hidden_size: 8,
        num_heads: 2,
        batch_size: 2,
        sequence_length: 2,
        kv_sequence_length: 4,
        query_data: load_tensor("CrossAttentionData_DiffSequenceLengths.query_data"),
        key_data: load_tensor("CrossAttentionData_DiffSequenceLengths.key_data"),
        value_data: load_tensor("CrossAttentionData_DiffSequenceLengths.value_data"),
        bias_data: load_tensor("CrossAttentionData_DiffSequenceLengths.bias_data"),
        fp32_output_data: load_tensor("CrossAttentionData_DiffSequenceLengths.fp32_output_data"),
        present_key_data: load_tensor("CrossAttentionData_DiffSequenceLengths.present_key_data"),
        present_value_data: load_tensor(
            "CrossAttentionData_DiffSequenceLengths.present_value_data",
        ),
        is_static_kv: true,
        ..AttentionTestData::default()
    }
}

fn get_cross_attention_data_diff_sequence_lengths_head_size8() -> AttentionTestData {
    const NAME: &str = "CrossAttentionData_DiffSequenceLengths_HeadSize8";
    AttentionTestData {
        hidden_size: 16,
        v_hidden_size: 16,
        num_heads: 2,
        batch_size: 1,
        sequence_length: 2,
        kv_sequence_length: 4,
        query_data: load_tensor(&format!("{NAME}.query_data")),
        key_data: load_tensor(&format!("{NAME}.key_data")),
        value_data: load_tensor(&format!("{NAME}.value_data")),
        bias_data: load_tensor(&format!("{NAME}.bias_data")),
        fp32_output_data: load_tensor(&format!("{NAME}.fp32_output_data")),
        present_key_data: load_tensor(&format!("{NAME}.present_key_data")),
        present_value_data: load_tensor(&format!("{NAME}.present_value_data")),
        is_static_kv: true,
        ..AttentionTestData::default()
    }
}

fn get_cross_attention_data_diff_sequence_lengths_head_size8_no_bias() -> AttentionTestData {
    const NAME: &str = "CrossAttentionData_DiffSequenceLengths_HeadSize8_NoBias";
    AttentionTestData {
        bias_data: Vec::new(),
        fp32_output_data: load_tensor(&format!("{NAME}.fp32_output_data")),
        present_key_data: load_tensor(&format!("{NAME}.present_key_data")),
        present_value_data: load_tensor(&format!("{NAME}.present_value_data")),
        ..get_cross_attention_data_diff_sequence_lengths_head_size8()
    }
}

fn get_self_attention_data_with_past_and_present_no_mask_no_attn_bias() -> AttentionTestData {
    const NAME: &str = "SelfAttentionData_WithPastAndPresent_NoMask_NoAttnBias";
    AttentionTestData {
        hidden_size: 8,
        v_hidden_size: 8,
        num_heads: 2,
        batch_size: 2,
        sequence_length: 1,
        kv_sequence_length: 1,
        query_data: load_tensor(&format!("{NAME}.query_data")),
        key_data: load_tensor(&format!("{NAME}.key_data")),
        value_data: load_tensor(&format!("{NAME}.value_data")),
        bias_data: load_tensor(&format!("{NAME}.bias_data")),
        past_key_data: load_tensor(&format!("{NAME}.past_key_data")),
        past_value_data: load_tensor(&format!("{NAME}.past_value_data")),
        fp32_output_data: load_tensor(&format!("{NAME}.fp32_output_data")),
        present_key_data: load_tensor(&format!("{NAME}.present_key_data")),
        present_value_data: load_tensor(&format!("{NAME}.present_value_data")),
        is_static_kv: false,
        ..AttentionTestData::default()
    }
}

fn get_self_attention_data_with_past_and_present_head_size8_no_mask_no_attn_bias()
-> AttentionTestData {
    const NAME: &str = "SelfAttentionData_WithPastAndPresent_HeadSize8_NoMask_NoAttnBias";
    AttentionTestData {
        hidden_size: 16,
        v_hidden_size: 16,
        num_heads: 2,
        batch_size: 2,
        sequence_length: 1,
        kv_sequence_length: 1,
        query_data: load_tensor(&format!("{NAME}.query_data")),
        key_data: load_tensor(&format!("{NAME}.key_data")),
        value_data: load_tensor(&format!("{NAME}.value_data")),
        bias_data: load_tensor(&format!("{NAME}.bias_data")),
        past_key_data: load_tensor(&format!("{NAME}.past_key_data")),
        past_value_data: load_tensor(&format!("{NAME}.past_value_data")),
        fp32_output_data: load_tensor(&format!("{NAME}.fp32_output_data")),
        present_key_data: load_tensor(&format!("{NAME}.present_key_data")),
        present_value_data: load_tensor(&format!("{NAME}.present_value_data")),
        is_static_kv: false,
        ..AttentionTestData::default()
    }
}

fn get_self_attention_data_with_past_and_present_head_size8_no_mask_no_attn_bias_no_bias()
-> AttentionTestData {
    const NAME: &str = "SelfAttentionData_WithPastAndPresent_HeadSize8_NoMask_NoAttnBias_NoBias";
    AttentionTestData {
        bias_data: Vec::new(),
        past_key_data: load_tensor(&format!("{NAME}.past_key_data")),
        past_value_data: load_tensor(&format!("{NAME}.past_value_data")),
        fp32_output_data: load_tensor(&format!("{NAME}.fp32_output_data")),
        present_key_data: load_tensor(&format!("{NAME}.present_key_data")),
        present_value_data: load_tensor(&format!("{NAME}.present_value_data")),
        is_static_kv: false,
        ..get_self_attention_data_with_past_and_present_head_size8_no_mask_no_attn_bias()
    }
}

/// The inputs of the tests of the cache of beams: one head of 4, a past of 4 positions of which 2 are filled.
fn cache_indirection_tester(batch_size: usize, cache_dims: &[usize], cache: &[i32]) -> OpTester {
    let b = batch_size;
    let mut tester =
        OpTester::with_domain(MULTI_HEAD_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 1);
    tester.add_input::<f32>(&[b, 1, 4], &vec![0.1; 4 * b]);
    tester.add_input::<f32>(&[b, 1, 4], &vec![0.2; 4 * b]);
    tester.add_input::<f32>(&[b, 1, 4], &vec![0.3; 4 * b]);
    tester.add_optional_input_edge::<f32>();
    tester.add_optional_input_edge::<i32>();
    tester.add_optional_input_edge::<f32>();
    tester.add_input::<f32>(&[b, 1, 4, 4], &vec![0.4; 16 * b]);
    tester.add_input::<f32>(&[b, 1, 4, 4], &vec![0.5; 16 * b]);
    tester.add_input::<i32>(&[1], &[2]);
    tester.add_input::<i32>(cache_dims, cache);
    tester.add_output::<f32>(&[b, 1, 4], &vec![0.0; 4 * b]);
    tester.add_output::<f32>(&[b, 1, 4, 4], &vec![0.0; 16 * b]);
    tester.add_output::<f32>(&[b, 1, 4, 4], &vec![0.0; 16 * b]);
    tester.add_optional_output_edge::<f32>();
    tester
}

#[test]
fn cache_indirection_beam_index_out_of_range() {
    cache_indirection_tester(2, &[1, 2, 4], &[0, 2, 0, 0, 0, 0, 0, 0])
        .run_expect_failure("cache_indirection beam index out of range");
}

#[test]
fn cache_indirection_batch_beam_not_divisible_by_num_beams() {
    // num_beams = 2 does not evenly divide batch_beam_size = 3.
    // cache_indirection dim 0 is a valid-looking 1 (= 3 / 2 with truncating division),
    // but the shape is inconsistent with batch_beam_size and must be rejected up front.
    cache_indirection_tester(3, &[1, 2, 4], &[0; 8])
        .run_expect_failure("must equal batch_beam_size");
}

/// A node over a shared past and present buffer of one head: query, key and value of `(1, S, H)`, the past of
/// `(1, N, M, H)` and its length, every input a weight as in the original's tests.
fn shared_cache_tester(
    num_heads: i64,
    (q, k, v): (&[usize], &[usize], &[usize]),
    (key, value): (&[f32], &[f32]),
    (past_k, past_v): (&[usize], &[usize]),
    (past_key, past_value): (&[f32], &[f32]),
    past_sequence_length: i32,
) -> OpTester {
    let mut tester =
        OpTester::with_domain(MULTI_HEAD_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", num_heads);
    let query = vec![0.0; q.iter().product()];
    tester.add_input_initializer::<f32>(q, &query, true);
    tester.add_input_initializer::<f32>(k, key, true);
    tester.add_input_initializer::<f32>(v, value, true);
    tester.add_optional_input_edge::<f32>();
    tester.add_optional_input_edge::<i32>();
    tester.add_optional_input_edge::<f32>();
    tester.add_input_initializer::<f32>(past_k, past_key, true);
    tester.add_input_initializer::<f32>(past_v, past_value, true);
    tester.add_input_initializer::<i32>(&[1], &[past_sequence_length], true);
    tester
}

// MultiHeadAttentionTest.CpuSharedCacheInitializerOnlyUsesPastSequenceLength
#[test]
fn cpu_shared_cache_initializer_only_uses_past_sequence_length() {
    type Case<'a> = (i32, usize, [&'a [f32]; 5]);
    let cases: [Case<'_>; 2] = [
        (0, 2, [&[-1.0, -1.0], &[-1.0, -1.0], &[2.0, 3.0], &[20.0, 30.0], &[25.0, 25.0]]),
        (
            1,
            3,
            [
                &[10.0, -1.0, -1.0],
                &[100.0, -1.0, -1.0],
                &[10.0, 2.0, 3.0],
                &[100.0, 20.0, 30.0],
                &[50.0, 50.0],
            ],
        ),
    ];
    for (past_sequence_length, m, [past_key, past_value, present_key, present_value, output]) in
        cases
    {
        let past = [1, 1, m, 1];
        let mut tester = shared_cache_tester(
            1,
            (&[1, 2, 1], &[1, 2, 1], &[1, 2, 1]),
            (&[2.0, 3.0], &[20.0, 30.0]),
            (&past, &past),
            (past_key, past_value),
            past_sequence_length,
        );
        tester.add_output::<f32>(&[1, 2, 1], output);
        tester.add_output::<f32>(&past, present_key);
        tester.add_output::<f32>(&past, present_value);
        tester.run();
    }
}

// MultiHeadAttentionTest.CpuSharedCacheCopiesEachHeadFromCorrectInputStride
#[test]
fn cpu_shared_cache_copies_each_head_from_correct_input_stride() {
    let past = [1, 2, 3, 1];
    let mut tester = shared_cache_tester(
        2,
        (&[1, 2, 2], &[1, 2, 2], &[1, 2, 2]),
        (&[2.0, 20.0, 3.0, 30.0], &[20.0, 200.0, 30.0, 300.0]),
        (&past, &past),
        (&[10.0, -1.0, -1.0, 100.0, -1.0, -1.0], &[100.0, -1.0, -1.0, 1000.0, -1.0, -1.0]),
        1,
    );
    tester.add_output::<f32>(&[1, 2, 2], &[50.0, 500.0, 50.0, 500.0]);
    tester.add_output::<f32>(&past, &[10.0, 2.0, 3.0, 100.0, 20.0, 30.0]);
    tester.add_output::<f32>(&past, &[100.0, 20.0, 30.0, 1000.0, 200.0, 300.0]);
    tester.run();
}

// MultiHeadAttentionTest.SharedCacheRejectsDistinctValueHeadSize
#[test]
fn shared_cache_rejects_distinct_value_head_size() {
    let mut tester = shared_cache_tester(
        1,
        (&[1, 2, 2], &[1, 2, 2], &[1, 2, 1]),
        (&[2.0, 3.0, 4.0, 5.0], &[20.0, 30.0]),
        (&[1, 1, 3, 2], &[1, 1, 3, 1]),
        (&[10.0, 11.0, -1.0, -1.0, -1.0, -1.0], &[100.0, -1.0, -1.0]),
        1,
    );
    tester.add_output::<f32>(&[1, 2, 1], &[0.0, 0.0]);
    tester.add_output::<f32>(&[1, 1, 3, 2], &[0.0; 6]);
    tester.add_output::<f32>(&[1, 1, 3, 1], &[0.0; 3]);
    tester.run_expect_failure("Input 'past_value' dimension 3 should be same as head_size");
}

// MultiHeadAttentionTest.SharedCacheRequiresPresentOutputs
#[test]
fn shared_cache_requires_present_outputs() {
    let past = [1, 1, 3, 1];
    let mut tester = shared_cache_tester(
        1,
        (&[1, 2, 1], &[1, 2, 1], &[1, 2, 1]),
        (&[2.0, 3.0], &[20.0, 30.0]),
        (&past, &past),
        (&[10.0, -1.0, -1.0], &[100.0, -1.0, -1.0]),
        1,
    );
    tester.add_output::<f32>(&[1, 2, 1], &[0.0, 0.0]);
    tester.add_optional_output_edge::<f32>();
    tester.add_optional_output_edge::<f32>();
    tester.run_expect_failure(
        "Shared past/present buffer requires both present_key and present_value outputs.",
    );
}

// MultiHeadAttentionTest.SharedCacheRejectsSequenceBeyondCapacity
#[test]
fn shared_cache_rejects_sequence_beyond_capacity() {
    let past = [1, 1, 3, 1];
    let mut tester = shared_cache_tester(
        1,
        (&[1, 2, 1], &[1, 2, 1], &[1, 2, 1]),
        (&[2.0, 3.0], &[20.0, 30.0]),
        (&past, &past),
        (&[10.0, 11.0, -1.0], &[100.0, 110.0, -1.0]),
        2,
    );
    tester.add_output::<f32>(&[1, 2, 1], &[0.0, 0.0]);
    tester.add_output::<f32>(&past, &[0.0; 3]);
    tester.add_output::<f32>(&past, &[0.0; 3]);
    tester.run_expect_failure("must not exceed max_sequence_length");
}

#[test]
fn output_qk_with_padding_mask_and_attention_bias() {
    let mut tester =
        OpTester::with_domain(MULTI_HEAD_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 1);
    tester.add_attribute_float("mask_filter_value", MASK_FILTER_VALUE);
    tester.add_input::<f32>(&[1, 2, 1], &[1.0, 2.0]);
    tester.add_input::<f32>(&[1, 2, 1], &[3.0, 4.0]);
    tester.add_input::<f32>(&[1, 2, 1], &[1.0, 2.0]);
    tester.add_optional_input_edge::<f32>();
    tester.add_input::<i32>(&[1, 2], &[1, 0]);
    tester.add_input::<f32>(&[1, 1, 2, 2], &[0.5, 0.25, -0.5, 0.75]);
    tester.add_output::<f32>(&[1, 2, 1], &[1.0, 1.0]);
    tester.add_optional_output_edge::<f32>();
    tester.add_optional_output_edge::<f32>();
    tester.add_output::<f32>(&[1, 1, 2, 2], &[3.5, -9995.75, 5.5, -9991.25]);
    tester.run();
}

#[test]
fn empty_batch() {
    let mut tester =
        OpTester::with_domain(MULTI_HEAD_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 1);
    tester.add_input::<f32>(&[0, 2, 1], &[]);
    tester.add_input::<f32>(&[0, 2, 1], &[]);
    tester.add_input::<f32>(&[0, 2, 1], &[]);
    tester.add_output::<f32>(&[0, 2, 1], &[]);
    tester.run();
}

#[test]
fn empty_query_sequence() {
    let mut tester =
        OpTester::with_domain(MULTI_HEAD_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 1);
    tester.add_input::<f32>(&[1, 0, 1], &[]);
    tester.add_input::<f32>(&[1, 2, 1], &[3.0, 4.0]);
    tester.add_input::<f32>(&[1, 2, 1], &[1.0, 2.0]);
    tester.add_output::<f32>(&[1, 0, 1], &[]);
    tester.run();
}

#[test]
fn empty_key_value_sequence() {
    let mut tester =
        OpTester::with_domain(MULTI_HEAD_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 1);
    tester.add_input::<f32>(&[1, 2, 1], &[1.0, 2.0]);
    tester.add_input::<f32>(&[1, 0, 1], &[]);
    tester.add_input::<f32>(&[1, 0, 1], &[]);
    tester.add_output::<f32>(&[1, 2, 1], &[0.0, 0.0]);
    tester.run();
}

#[test]
fn cache_indirection_beam_width_one_invalid_index() {
    cache_indirection_tester(2, &[2, 1, 4], &[0, 1, 0, 0, 0, 0, 0, 0])
        .run_expect_failure("cache_indirection beam index out of range");
}

/// The caches of the first core of an aarch64 machine as sysfs lists them (`/sys/devices/system/cpu/cpu0/cache`):
/// two of level 1 and a unified one of level 2 of 2 MiB.
#[cfg(target_arch = "aarch64")]
const AARCH64_SYSFS_CACHES: [SysfsCache<'static>; 3] = [
    SysfsCache { level: "1\n", cache_type: "Data\n", size: "64K\n" },
    SysfsCache { level: "1\n", cache_type: "Instruction\n", size: "64K\n" },
    SysfsCache { level: "2\n", cache_type: "Unified\n", size: "2048K\n" },
];

/// On aarch64 the identification words of the CPU give no second-level cache (as `sysconf` gives none to the
/// original), so the attention by blocks is off unless the run gets the size the node read from sysfs at start, which
/// the executor gives every kernel (026 T276); with it, the kernel takes the attention by blocks and gives the
/// original's outputs.
#[test]
#[cfg(target_arch = "aarch64")]
fn the_attention_by_blocks_turns_on_on_aarch64_when_sysfs_lists_the_cache() {
    let options = Options::detect();
    assert_eq!(options.l2_cache_size_given(0), 0, "no cache known: the attention by blocks is off");
    let read = l2_from_sysfs(&AARCH64_SYSFS_CACHES);
    assert_eq!(read, 2048 * 1024);
    assert_eq!(options.l2_cache_size_given(read), read, "the size the node read turns it on");
    run_multi_head_attention_test(&get_cross_attention_data_head_size40(), KernelRun::Cache(read));
}

// Test fused cross attention kernel
// It requires head_size > 32 and head_size <= 64 for T4 GPU; hidden_size == v_hidden_size.
#[test]
fn cross_attention_batch2_head_size40() {
    run_multi_head_attention_tests(&get_cross_attention_data_head_size40());
    run_multi_head_attention_tests(&get_cross_attention_data_head_size40_no_bias());
}

// This tests qk_head_size != v_head_size
#[test]
fn cross_attention_batch2_head_size16_8() {
    run_multi_head_attention_tests(&get_cross_attention_data_head_size16_8());
    run_multi_head_attention_tests(&get_cross_attention_data_head_size16_8_no_bias());
}

#[test]
fn cross_attention_batch1_head_size16() {
    run_multi_head_attention_tests(&get_cross_attention_data_head_size16());
    run_multi_head_attention_tests(&get_cross_attention_data_head_size16_no_bias());
}

#[test]
fn cross_attention_batch1_head_size8() {
    run_multi_head_attention_tests(&get_cross_attention_data_head_size8_no_bias());
}

#[test]
fn cross_attention_with_past() {
    run_multi_head_attention_tests(&get_cross_attention_data_with_past());
}

#[test]
fn cross_attention_diff_sequence_lengths() {
    // Whisper decoder cross attention without mask and different sequence lengths for Q and K/V
    run_multi_head_attention_tests(&get_cross_attention_data_diff_sequence_lengths());
    run_multi_head_attention_tests(&get_cross_attention_data_diff_sequence_lengths_head_size8());
    run_multi_head_attention_tests(
        &get_cross_attention_data_diff_sequence_lengths_head_size8_no_bias(),
    );
}

#[test]
fn self_attention_with_past_and_present_no_mask_no_rel_pos_bias() {
    // Whisper decoder self attention with past_kv and present_kv
    run_multi_head_attention_tests(
        &get_self_attention_data_with_past_and_present_no_mask_no_attn_bias(),
    );
    run_multi_head_attention_tests(
        &get_self_attention_data_with_past_and_present_head_size8_no_mask_no_attn_bias(),
    );
    run_multi_head_attention_tests(
        &get_self_attention_data_with_past_and_present_head_size8_no_mask_no_attn_bias_no_bias(),
    );
}

/// The attention of the beams with one beam, whose cache names beam 0 everywhere, gives the output of the attention
/// over the same past without the shared buffer, and appends the new key and value to the present. The original's
/// tests of this path turn its CPU off; this one is the executor's own.
#[test]
fn beams_of_one_beam_match_the_attention_over_the_past() {
    let (b, n, h, m, p) = (2usize, 2usize, 4usize, 4usize, 2usize);
    let d = n * h;
    let values = |seed: usize, len: usize| -> Vec<f32> {
        (0..len).map(|i| (((i * 7 + seed * 13) % 17) as f32 - 8.0) / 8.0).collect()
    };
    let (q, k, v) = (values(1, b * d), values(2, b * d), values(3, b * d));
    let shared_key = values(4, b * n * m * h);
    let shared_value = values(5, b * n * m * h);
    let first_p = |shared: &[f32]| -> Vec<f32> {
        shared.chunks(m * h).flat_map(|head| head[..p * h].to_vec()).collect()
    };
    let new_tester = || {
        let mut tester =
            OpTester::with_domain(MULTI_HEAD_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
        tester.add_attribute_int("num_heads", n as i64);
        tester.add_input::<f32>(&[b, 1, d], &q);
        tester.add_input::<f32>(&[b, 1, d], &k);
        tester.add_input::<f32>(&[b, 1, d], &v);
        tester.add_optional_input_edge::<f32>();
        tester.add_optional_input_edge::<i32>();
        tester.add_optional_input_edge::<f32>();
        tester
    };

    let mut plain = new_tester();
    plain.add_input::<f32>(&[b, n, p, h], &first_p(&shared_key));
    plain.add_input::<f32>(&[b, n, p, h], &first_p(&shared_value));
    plain.add_optional_input_edge::<i32>();
    plain.add_optional_input_edge::<i32>();
    plain.add_output::<f32>(&[b, 1, d], &vec![0.0; b * d]);
    plain.add_output::<f32>(&[b, n, p + 1, h], &vec![0.0; b * n * (p + 1) * h]);
    plain.add_output::<f32>(&[b, n, p + 1, h], &vec![0.0; b * n * (p + 1) * h]);
    plain.add_optional_output_edge::<f32>();
    let expected = plain.outputs().expect("attention over the past");

    let mut beams = new_tester();
    beams.add_input::<f32>(&[b, n, m, h], &shared_key);
    beams.add_input::<f32>(&[b, n, m, h], &shared_value);
    beams.add_input::<i32>(&[1], &[p as i32]);
    beams.add_input::<i32>(&[b, 1, m], &vec![0; b * m]);
    beams.add_output::<f32>(&[b, 1, d], expected[0].as_slice::<f32>().expect("output"));
    let present = |shared: &[f32], plain: &[f32]| -> Vec<f32> {
        let mut out = shared.to_vec();
        for (head, new) in out.chunks_mut(m * h).zip(plain.chunks((p + 1) * h)) {
            head[p * h..(p + 1) * h].copy_from_slice(&new[p * h..]);
        }
        out
    };
    let present_key = present(&shared_key, expected[1].as_slice::<f32>().expect("present key"));
    let present_value =
        present(&shared_value, expected[2].as_slice::<f32>().expect("present value"));
    beams.add_output::<f32>(&[b, n, m, h], &present_key);
    beams.add_output::<f32>(&[b, n, m, h], &present_value);
    beams.add_optional_output_edge::<f32>();
    beams.set_output_abs_err(1e-5).set_output_rel_err(1e-5);
    beams.run();
}

/// The reader of the original's test data, on a text of its format.
#[test]
fn load_tensors_from_file_reads_blocks() {
    let tensors = load_tensors_from_file("name:A.x\n1.5, -2,\n\n3e-1\n===\nname: B.y \n4\n===\n");
    assert_eq!(tensors["A.x"], vec![1.5, -2.0, 0.3]);
    assert_eq!(tensors["B.y"], vec![4.0]);
}
