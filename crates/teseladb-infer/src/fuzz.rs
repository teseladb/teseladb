//! The fuzzing of the graph executor (026 FR-113, SC-021), starting from the original's targets (`test/fuzzing`:
//! a model read from any bytes, given generated inputs and run): the reader of the format, the graph section with
//! its load check, and the graphs this module generates.
//!
//! [`graph_model`] draws a model of the interface of a token embedding: the two token inputs cast to `f32` and then a
//! chain of elementwise operators, a reduction and a softmax over the tokens, with `f32` weights of one element that
//! broadcast. The targets of this crate check that a generated model's section passes the load check, and that a
//! damaged section or file is read or refused without panicking. The crate holds no kernel, so the targets that
//! prepare and run the generated and damaged graphs within a job's budget, and those that bound the memory of each
//! reading with a counting allocator (this crate admits no unsafe code), are in `teseladb-embed`'s `fuzz::graph`,
//! which takes this module through the `fuzz` feature.

use teseladb_sqltest::rand::StdRng;

use crate::model::{
    AttrValue, Attribute, Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight,
};
use crate::plan::validate::ModelInterface;
use crate::schema::operator_set::OPERATOR_SET_VERSION;
use crate::tensor::{DataType, Dim, SymbolicShape};

/// The standard opset of the generated models.
pub const OPSET: i64 = 17;
/// The token inputs of the generated models.
pub const INPUT_IDS: &str = "input_ids";
/// The attention mask of the generated models.
pub const ATTENTION_MASK: &str = "attention_mask";
/// The output of the generated models, `f32` of shape (batch, tokens).
pub const OUTPUT: &str = "out";
/// What a generated model offers the load check.
pub const INTERFACE: ModelInterface<'static> = ModelInterface {
    inputs: &[INPUT_IDS, ATTENTION_MASK],
    output: OUTPUT,
    output_ranks: &[2],
    operator_set: OPERATOR_SET_VERSION,
};
/// The most operators a generated model chains after its casts.
pub const MOST_NODES: usize = 24;

/// The format's code of `f32`, the `to` of the casts.
const FLOAT_CODE: i64 = 1;
/// Operators of one `f32` input.
const UNARY: [&str; 10] =
    ["Relu", "Neg", "Abs", "Sigmoid", "Tanh", "Exp", "Sqrt", "Identity", "Floor", "Erf"];
/// Operators of two `f32` inputs that broadcast.
const BINARY: [&str; 7] = ["Add", "Mul", "Sub", "Div", "Max", "Min", "Pow"];

fn batch_by_tokens() -> Vec<Dim> {
    vec![Dim::Param("batch".into()), Dim::Param("tokens".into())]
}

fn typed(name: String, dtype: DataType, dims: Vec<Dim>) -> Value {
    let shape = SymbolicShape::new(dims).expect("a shape of named or fixed dimensions");
    Value { name, ty: Some(ValueType { dtype, shape: Some(shape) }) }
}

fn node(name: String, op: &str, inputs: &[u32], output: u32, attributes: Vec<Attribute>) -> Node {
    Node {
        name,
        domain: String::new(),
        op_type: op.into(),
        overload: String::new(),
        version: OPSET,
        inputs: inputs.iter().map(|&i| Some(i)).collect(),
        outputs: vec![Some(output)],
        attributes,
    }
}

/// A model drawn at random and the weights its initializers name, in the order of the table of tensors.
pub fn graph_model(rng: &mut StdRng) -> (Model, Vec<Weight<'static>>) {
    let mut values = vec![
        typed(INPUT_IDS.into(), DataType::I64, batch_by_tokens()),
        typed(ATTENTION_MASK.into(), DataType::I64, batch_by_tokens()),
    ];
    let mut nodes = Vec::new();
    let mut initializers = Vec::new();
    let mut weights = Vec::new();
    let mut floats: Vec<u32> = Vec::new();
    let new_value = |values: &mut Vec<Value>, name: String| -> u32 {
        values.push(typed(name, DataType::F32, batch_by_tokens()));
        (values.len() - 1) as u32
    };
    for (input, name) in [(0u32, "ids_f"), (1, "mask_f")] {
        let out = new_value(&mut values, name.into());
        let to = vec![Attribute { name: "to".into(), value: AttrValue::Int(FLOAT_CODE) }];
        nodes.push(node(format!("cast_{name}"), "Cast", &[input], out, to));
        floats.push(out);
    }
    for i in 0..rng.random_range(0..MOST_NODES) {
        let a = floats[rng.random_range(0..floats.len())];
        let out = new_value(&mut values, format!("v{i}"));
        match rng.random_range(0..4u8) {
            0 => {
                let op = UNARY[rng.random_range(0..UNARY.len())];
                nodes.push(node(format!("n{i}"), op, &[a], out, Vec::new()));
            }
            1 => {
                // A weight of one element, broadcast over the batch and the tokens.
                let name = format!("w{i}");
                values.push(typed(name.clone(), DataType::F32, vec![Dim::Value(1)]));
                let w = (values.len() - 1) as u32;
                initializers.push(Initializer { value: w, tensor: weights.len() as u32 });
                let x: f32 = rng.random_range(-4.0..4.0) as f32;
                weights.push(Weight {
                    name,
                    dtype: DataType::F32,
                    dims: vec![1],
                    data: x.to_le_bytes().to_vec().into(),
                });
                let op = BINARY[rng.random_range(0..BINARY.len())];
                nodes.push(node(format!("n{i}"), op, &[a, w], out, Vec::new()));
            }
            2 => {
                let b = floats[rng.random_range(0..floats.len())];
                let op = BINARY[rng.random_range(0..BINARY.len())];
                nodes.push(node(format!("n{i}"), op, &[a, b], out, Vec::new()));
            }
            _ => {
                let axis = vec![Attribute { name: "axis".into(), value: AttrValue::Int(-1) }];
                nodes.push(node(format!("n{i}"), "Softmax", &[a], out, axis));
            }
        }
        floats.push(out);
    }
    let last = *floats.last().expect("the casts");
    let out = new_value(&mut values, OUTPUT.into());
    nodes.push(node("output".into(), "Identity", &[last], out, Vec::new()));
    let graph = Graph {
        name: "main".into(),
        values,
        inputs: vec![0, 1],
        outputs: vec![out],
        initializers,
        nodes,
    };
    let model = Model {
        opsets: vec![Opset { domain: String::new(), version: OPSET }],
        graph,
        functions: Vec::new(),
    };
    (model, weights)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod targets {
    use std::time::Instant;

    use teseladb_sqltest::fuzz::{self, Budget};
    use teseladb_sqltest::rand::StdRng;

    use super::{INTERFACE, graph_model};
    use crate::model::check::GraphLimits;
    use crate::model::section::write_section;
    use crate::onnx::build::{
        graph, model, node, opset, simple_add_graph, tensor_floats, value_info,
    };
    use crate::onnx::{Limits, NoExternalFiles, read_model};
    use crate::plan::validate::validate_model;

    /// The rounds of each target; under Miri the first 30 of them, which a native run also checks (2,000 rounds did
    /// not end in 45 minutes there).
    const CASES: u64 = if cfg!(miri) { 30 } else { 2000 };
    /// The format's code of `f32` in a file.
    const FLOAT: i32 = 1;
    /// The repository, from the crate's folder.
    const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    /// The pinned list of the embedding models' originals, which holds graph files.
    const WEIGHTS_LIST: &str = "scripts/embed-weights.sha256";
    const WEIGHTS_DIR: &str = ".tools/embed";
    /// The graph files read again for every input.
    const MOST_FILE_BYTES: usize = 1 << 20;

    fn run(first_seed: u64, rounds: u64, input: impl FnMut(&mut StdRng)) {
        let budget = Budget::parse(
            std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
            std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
        );
        let start = Instant::now();
        fuzz::run(budget, first_seed, rounds, || start.elapsed(), input);
    }

    #[test]
    fn a_generated_model_passes_the_load_check_with_its_weights() {
        run(0x4752_0001, CASES, |rng| {
            let (model, weights) = graph_model(rng);
            let section = write_section(&model).expect("a section");
            let loaded = validate_model(&section, &weights, &INTERFACE, &GraphLimits::default())
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(loaded.graph.nodes.len(), model.graph.nodes.len());
        });
    }

    #[test]
    fn a_damaged_section_is_loaded_or_refused() {
        run(0x4752_0002, CASES, |rng| {
            let (model, weights) = graph_model(rng);
            let (other, _) = graph_model(rng);
            let section = write_section(&model).expect("a section");
            let other = write_section(&other).expect("a section");
            let damaged = fuzz::damage(rng, &section, 4, &other);
            if let Ok(loaded) =
                validate_model(&damaged, &weights, &INTERFACE, &GraphLimits::default())
            {
                write_section(&loaded).expect("a model loaded writes again");
            }
        });
    }

    /// The graph files of the pinned originals small enough to read again for every input.
    fn pinned_graphs() -> Vec<Vec<u8>> {
        let list = std::fs::read_to_string(format!("{REPOSITORY}/{WEIGHTS_LIST}"))
            .expect("the pinned list of the originals");
        let files: Vec<Vec<u8>> = list
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split_whitespace().nth(1))
            .filter(|path| path.ends_with(".onnx"))
            .map(|path| {
                let full = format!("{REPOSITORY}/{WEIGHTS_DIR}/{path}");
                std::fs::read(&full).unwrap_or_else(|e| {
                    panic!("cannot open {full} ({e}); fetch it with scripts/fetch-pinned.sh {WEIGHTS_LIST}")
                })
            })
            .filter(|bytes| bytes.len() <= MOST_FILE_BYTES)
            .collect();
        assert!(!files.is_empty(), "the pinned list has no small graph file");
        files
    }

    /// A file of a chain of additions over a weight, of `n` nodes.
    fn chain(n: usize) -> Vec<u8> {
        let nodes: Vec<_> = (0..n)
            .map(|i| {
                let a = if i == 0 { "x".to_string() } else { format!("v{}", i - 1) };
                node("Add", &[&a, "w"], &[&format!("v{i}")])
            })
            .collect();
        let last = format!("v{}", n.saturating_sub(1));
        let g = graph(
            "g",
            &nodes,
            &[tensor_floats("w", &[2], &[1.5, -2.0])],
            &[value_info("x", FLOAT, &[2])],
            &[value_info(&last, FLOAT, &[2])],
        );
        model(8, &[opset("", 13)], &g).finish()
    }

    #[test]
    fn a_damaged_graph_file_is_read_or_refused() {
        let mut seeds = pinned_graphs();
        seeds.push(model(8, &[opset("", 13)], &simple_add_graph(None)).finish());
        seeds.extend([1, 2, 16].map(chain));
        run(0x4752_0003, CASES, |rng| {
            let base = fuzz::pick(rng, &seeds);
            let other = fuzz::pick(rng, &seeds);
            let damaged = fuzz::damage(rng, base, 6, other);
            if let Ok(first) = read_model(&damaged, &Limits::default(), &NoExternalFiles) {
                let again = read_model(&damaged, &Limits::default(), &NoExternalFiles)
                    .expect("a file read once reads again");
                assert_eq!(format!("{first:?}"), format!("{again:?}"));
            }
        });
    }
}
