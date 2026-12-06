//! The run of the imported model on a fixed set of texts the binary carries (`contracts/onnx-import.md`, step 9).
//!
//! Each text goes through the model's tokenizer, up to the maximum length, alone in a batch padded to the next
//! multiple of 16 as the node pads its batches, with the mask at 1 on its tokens and 0 on the padding and the token
//! types at 0. The executor runs the prepared graph on it, and the output has to have the rank of its kind, a batch of
//! one, the padded tokens where its kind has them, one value per text in a cross encoder, the same last dimension for
//! every text and only finite numbers. That last dimension is the `dimensions` of the descriptor.

use teseladb_infer::exec::{
    Arena, Budget, Job, KernelRegistry, NoDeadline, NotCancelled, Sequential, SequentialExecutor,
};
use teseladb_infer::model::{Model, Weight};
use teseladb_infer::plan::memory_plan::PlanCache;
use teseladb_infer::plan::prepare::prepare;
use teseladb_infer::tensor::{DataType, JobMemory, Tensor, TensorShape};

use super::descriptor::{Interface, output_rank};
use super::{ImportError, ImportOptions, ImportTokenizer};
use crate::weights::descriptor::{Kind, dimension_limit};

/// The texts of the run: several scripts, punctuation, digits and a symbol outside the basic plane.
pub const SELF_TEST_TEXTS: [&str; 6] = [
    "The quick brown fox jumps over the lazy dog.",
    "¿Dónde está la biblioteca más cercana a la estación?",
    "Ein kurzer Satz mit Umlauten: Größe, Übung und Ärger.",
    "文档存储在每个节点上。",
    "Numbers 12345, symbols #@% and an emoji 🙂.",
    "a",
];
/// The memory a run takes at most: far over what a batch of one text needs.
pub const SELF_TEST_MEMORY_BYTES: usize = 1 << 30;
/// The multiple the tokens of a batch are padded to (`contracts/encoder.md`, «Lotes»).
pub use crate::encoder::PAD_MULTIPLE;

/// Runs the model on each text of the set and gives the last dimension of its output.
///
/// # Errors
///
/// [`ImportError::Prepare`] for a model the executor cannot prepare, and [`ImportError::SelfTest`] with the text whose
/// run fails or gives another shape or a value that is not a finite number.
pub fn self_test(
    model: &Model,
    weights: &[Weight<'_>],
    registry: &KernelRegistry,
    interface: &Interface,
    tokenizer: &dyn ImportTokenizer,
    options: &ImportOptions,
) -> Result<u32, ImportError> {
    let mut model = model.clone();
    let initialized: Vec<u32> = model.graph.initializers.iter().map(|i| i.value).collect();
    model.graph.inputs.retain(|id| !initialized.contains(id));
    let inputs: Vec<(String, DataType)> = model
        .graph
        .inputs
        .iter()
        .filter_map(|&id| model.graph.value(id))
        .map(|v| (v.name.clone(), v.ty.as_ref().map_or(DataType::I64, |t| t.dtype)))
        .collect();
    let prepared =
        prepare(model, weights, registry, teseladb_infer_ops::cpu::detected_cpu(), usize::MAX)
            .map_err(ImportError::Prepare)?;
    let executor = SequentialExecutor::new(&prepared);
    let mut dimension: Option<usize> = None;
    for text in SELF_TEST_TEXTS {
        let fail = |reason: String| ImportError::SelfTest { text, reason };
        let ids = tokenizer.encode(text, options.max_tokens as usize);
        if ids.is_empty() {
            return Err(fail("the tokenizer gives no token".to_string()));
        }
        let padded = ids.len().div_ceil(PAD_MULTIPLE) * PAD_MULTIPLE;
        let mut memory = JobMemory::new(SELF_TEST_MEMORY_BYTES);
        let data = inputs
            .iter()
            .map(|(name, dtype)| {
                let values: Vec<i64> = (0..padded)
                    .map(|i| token_input(name, i, &ids, interface, tokenizer.padding_token()))
                    .collect();
                input_tensor(values, *dtype, padded, &mut memory)
            })
            .collect::<Result<Vec<_>, String>>()
            .map_err(fail)?;
        let mut arena = Arena::new(SELF_TEST_MEMORY_BYTES);
        let mut plans = PlanCache::new();
        let mut budget = Budget::new(&NoDeadline, &NotCancelled);
        let outputs = executor
            .execute(Job {
                inputs: &data,
                arena: &mut arena,
                plans: &mut plans,
                budget: &mut budget,
                parallel: &Sequential,
                l2_cache_size: 0,
            })
            .map_err(|e| fail(e.to_string()))?;
        let output =
            outputs.first().ok_or_else(|| fail("the graph gives no output".to_string()))?;
        let last = check_output(output, padded, options).map_err(fail)?;
        if dimension.is_some_and(|d| d != last) {
            return Err(fail(format!(
                "a last dimension of {last}, where the other texts give {}",
                dimension.unwrap_or(last)
            )));
        }
        dimension = Some(last);
    }
    let dimension = dimension.unwrap_or(0);
    let limit = dimension_limit(options.kind);
    u32::try_from(dimension).ok().filter(|&d| d <= limit).ok_or(ImportError::Limit {
        what: "the last dimension of the output",
        value: dimension as u64,
        limit: u64::from(limit),
    })
}

/// The value of a token input at position `i` of the padded text.
fn token_input(name: &str, i: usize, ids: &[u32], interface: &Interface, padding: u32) -> i64 {
    let token = ids.get(i);
    if name == interface.input_ids {
        i64::from(*token.unwrap_or(&padding))
    } else if name == interface.attention_mask {
        i64::from(token.is_some())
    } else {
        0
    }
}

fn input_tensor(
    values: Vec<i64>,
    dtype: DataType,
    padded: usize,
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, String> {
    let shape = TensorShape::new(&[1, padded]).map_err(|e| e.to_string())?;
    let tensor = match dtype {
        DataType::I32 => Tensor::from_vec(
            shape,
            values.into_iter().map(|v| i32::try_from(v).unwrap_or(i32::MAX)).collect(),
            memory,
        ),
        _ => Tensor::from_vec(shape, values, memory),
    };
    tensor.map_err(|e| e.to_string())
}

/// Checks the output of one text and gives its last dimension.
fn check_output(
    output: &Tensor<'_>,
    padded: usize,
    options: &ImportOptions,
) -> Result<usize, String> {
    let dims = output.shape().dims();
    let rank = output_rank(options);
    let last = dims.last().copied().unwrap_or(0);
    let shape_ok = dims.len() == rank
        && dims[0] == 1
        && (rank != 3 || dims[1] == padded)
        && (options.kind != Kind::CrossEncoder || last == 1)
        && last > 0;
    if output.dtype() != DataType::F32 || !shape_ok {
        return Err(format!(
            "an output of {} {dims:?}, where its kind of output takes float of rank {rank} for a batch of one \
             padded to {padded} tokens",
            output.dtype()
        ));
    }
    let values = output.to_vec::<f32>().map_err(|e| e.to_string())?;
    match values.iter().position(|v| !v.is_finite()) {
        Some(i) => Err(format!("element {i} is {}, not a finite number", values[i])),
        None => Ok(last),
    }
}
