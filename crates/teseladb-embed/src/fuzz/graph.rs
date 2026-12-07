//! The graph executor with its kernels against generated and damaged graphs (026 FR-113, SC-021), from the original's
//! targets (`test/fuzzing`: a model read from any bytes, given generated inputs and run).
//!
//! - The models of `teseladb_infer::fuzz::graph_model`, their sections damaged half the time, pass the load check or
//!   are refused, are prepared with the binary's kernels or refused, and run on generated token tensors within a job's
//!   budget of nodes: a run stops at its budget, and one that ends gives an output of the batch's shape.
//! - Damaged graph files go through the importer (read, checks, optimization, section and its run on the texts of
//!   the self-test) and are imported or refused.
//! - Damaged model files of the graph executor are loaded with their preparation or refused.
//!
//! Every target holds memory bounded by its input plus the memory of a job.

use std::time::Duration;

use teseladb_infer::exec::{
    Arena, Budget, Job, KernelRegistry, NoDeadline, NotCancelled, RunError, Sequential,
    SequentialExecutor,
};
use teseladb_infer::fuzz::{INTERFACE, graph_model};
use teseladb_infer::model::check::GraphLimits;
use teseladb_infer::model::section::write_section;
use teseladb_infer::onnx::NoExternalFiles;
use teseladb_infer::plan::memory_plan::PlanCache;
use teseladb_infer::plan::prepare::prepare;
use teseladb_infer::plan::validate::validate_model;
use teseladb_infer::tensor::{DataType, JobMemory, Tensor, TensorShape};
use teseladb_infer_ops::cpu::detected_cpu;
use teseladb_sqltest::fuzz;
use teseladb_sqltest::rand::StdRng;

use super::weights::{any_vocabulary, model_files, reseal};
use super::{bounded, mutated, pinned, run};
use crate::convert::tokenizer::Cap;
use crate::encoder::graph_model::{GraphModel, graph_weights};
use crate::executor::Executor;
use crate::import::tests::{
    cross_encoder_graph, embedding_graph, model_of, options, registry, sparse_graph,
};
use crate::import::{TokenizerConfig, import_onnx};
use crate::weights::descriptor::Kind;
use crate::weights::model_file::ModelFile;

const CASES: u64 = 300;
/// The imports per run without a budget: each runs the importer whole.
const IMPORT_CASES: u64 = 40;
/// The memory of a job's thread.
const ARENA_BYTES: usize = 4 << 20;
/// The bound of a prepared model.
const MODEL_BYTES: usize = 16 << 20;
/// The memory of the importer's self-test, besides the file.
const IMPORT_BYTES: usize = 1 << 31;
/// The most tokens and texts of a generated batch.
const MOST_TOKENS: usize = 48;
const MOST_TEXTS: usize = 3;
const PER_BYTE: usize = 64;
/// The graph files read again for every input.
const GRAPH_FILE_BYTES: usize = 1 << 20;
/// The `tokenizer.json` of the imports: the smallest pinned one.
const TOKENIZER_JSON_BYTES: usize = 1 << 20;

/// Token tensors of `batch` texts of `tokens` tokens of the types `dtypes` the graph declares for its inputs, as
/// the node gives them (`i32` or `i64`): ids drawn at random for the first, a mask of ones and zeros for the others.
fn token_tensors(
    rng: &mut StdRng,
    batch: usize,
    tokens: usize,
    dtypes: &[DataType],
) -> Vec<Tensor<'static>> {
    let mut memory = JobMemory::new(ARENA_BYTES);
    dtypes
        .iter()
        .enumerate()
        .map(|(i, dtype)| {
            let shape = TensorShape::new(&[batch, tokens]).expect("a shape");
            let values: Vec<i64> = (0..batch * tokens)
                .map(|_| {
                    if i == 0 {
                        rng.random_range(-2..1000i64)
                    } else {
                        i64::from(rng.random_bool(0.8))
                    }
                })
                .collect();
            match dtype {
                DataType::I32 => {
                    let narrow = values.into_iter().map(|v| v as i32).collect();
                    Tensor::from_vec(shape, narrow, &mut memory)
                }
                _ => Tensor::from_vec(shape, values, &mut memory),
            }
            .expect("a token tensor")
        })
        .collect()
}

/// Prepares and runs a generated model, its section damaged half the time.
fn generated_run(rng: &mut StdRng, registry: &KernelRegistry) {
    let (model, weights) = graph_model(rng);
    let (other, _) = graph_model(rng);
    let mut section = write_section(&model).expect("a section");
    if rng.random_bool(0.5) {
        let other = write_section(&other).expect("a section");
        section = fuzz::damage(rng, &section, 4, &other);
    }
    let Ok(loaded) = validate_model(&section, &weights, &INTERFACE, &GraphLimits::default()) else {
        return;
    };
    let Ok(prepared) = prepare(loaded, &weights, registry, detected_cpu(), MODEL_BYTES) else {
        return;
    };
    let (batch, tokens) = (rng.random_range(1..=MOST_TEXTS), rng.random_range(1..=MOST_TOKENS));
    let graph = prepared.graph();
    let dtypes: Vec<DataType> = graph
        .inputs
        .iter()
        .filter_map(|&v| graph.value(v))
        .map(|v| v.ty.as_ref().map_or(DataType::I64, |t| t.dtype))
        .collect();
    let inputs = token_tensors(rng, batch, tokens, &dtypes);
    let nodes = *fuzz::pick(rng, &[1u64, 2, 5, 20, u64::MAX]);
    let mut budget = Budget::new(&NoDeadline, &NotCancelled).with_node_budget(nodes);
    let mut arena = Arena::new(ARENA_BYTES);
    let mut plans = PlanCache::new();
    let outcome = SequentialExecutor::new(&prepared).execute(Job {
        inputs: &inputs,
        arena: &mut arena,
        plans: &mut plans,
        budget: &mut budget,
        parallel: &Sequential,
        l2_cache_size: 0,
    });
    assert!(budget.nodes_run() <= nodes, "{} nodes run of a budget of {nodes}", budget.nodes_run());
    match outcome {
        Ok(outputs) => {
            let out = outputs.first().expect("the output");
            assert_eq!(out.shape().dims(), [batch, tokens], "the output of a batch");
        }
        // A run stopped by its budget or its memory, or one whose output is not finite (an exponential that
        // overflows, a division by zero), is refused by design.
        Err(
            RunError::Budget(_)
            | RunError::Memory { .. }
            | RunError::Output { .. }
            | RunError::NonFinite { .. },
        ) => {}
        Err(e) => panic!("a generated model that loaded fails to run: {e}"),
    }
}

/// One input of the generated graphs, with the memory it may hold.
fn generated_case(rng: &mut StdRng, registry: &KernelRegistry) {
    bounded(MODEL_BYTES, 1, ARENA_BYTES + (16 << 20), "a generated graph and its run", || {
        generated_run(rng, registry);
    });
}

#[test]
fn generated_and_damaged_graphs_run_within_their_budget() {
    let registry = registry();
    run(0x4558_0001, CASES, |rng| generated_case(rng, &registry));
}

/// The seeds whose batch failed in a run of 24 hours (026 T376), each replayed on every run:
/// - 14429336851498781420: a damaged section kept a fixed dimension past the address space for a value whose dimension
///   the inference names; the load check let it through and the plan of memory of every run overflowed.
const FOUND_SEEDS: [u64; 1] = [14_429_336_851_498_781_420];

#[test]
fn the_seeds_the_long_runs_found_run_within_their_budget() {
    let registry = registry();
    for seed in FOUND_SEEDS {
        let replay = fuzz::Budget { secs: None, replay: Some(seed) };
        fuzz::run(
            replay,
            seed,
            fuzz::BATCH,
            || Duration::ZERO,
            |rng| generated_case(rng, &registry),
        );
    }
}

/// The graph files the importer is given, damaged: the importer tests' graphs and the pinned ones.
fn graph_files() -> Vec<Vec<u8>> {
    let mut files = pinned(".onnx", GRAPH_FILE_BYTES);
    files.push(model_of(&any_vocabulary(embedding_graph())));
    files.push(model_of(&cross_encoder_graph(1)));
    files.push(model_of(&sparse_graph(100)));
    files
}

#[test]
fn damaged_graph_files_are_imported_or_refused() {
    let seeds = graph_files();
    let json = pinned("/tokenizer.json", TOKENIZER_JSON_BYTES);
    let tokenizer =
        TokenizerConfig::from_json(&json[0], Cap::Graph).expect("the smallest tokenizer");
    let registry = registry();
    run(0x4558_0002, IMPORT_CASES, |rng| {
        let file = mutated(rng, &seeds, 4);
        let kind = *fuzz::pick(rng, &[Kind::Embedding, Kind::CrossEncoder, Kind::Sparse]);
        bounded(file.len(), PER_BYTE, IMPORT_BYTES, "a damaged graph file imported", || {
            if let Ok(imported) =
                import_onnx(&file, &NoExternalFiles, &tokenizer, &options(kind), &registry)
            {
                ModelFile::parse(&imported.file).expect("an imported file reads");
            }
        });
    });
}

#[test]
fn damaged_graph_model_files_are_loaded_with_their_preparation_or_refused() {
    let seeds = model_files();
    let registry = registry();
    run(0x4558_0003, CASES, |rng| {
        let mut file = mutated(rng, seeds, 4);
        if rng.random_range(0..4u8) != 0 {
            reseal(&mut file);
        }
        bounded(
            file.len(),
            PER_BYTE,
            MODEL_BYTES + (16 << 20),
            "a damaged model file loaded",
            || {
                let Ok(model) = ModelFile::parse(&file) else {
                    return;
                };
                if model.executor() != Executor::Graph {
                    return;
                }
                let Ok(weights) = graph_weights(&model) else {
                    return;
                };
                let _ = GraphModel::load(&model, &weights, &registry, detected_cpu());
            },
        );
    });
}
