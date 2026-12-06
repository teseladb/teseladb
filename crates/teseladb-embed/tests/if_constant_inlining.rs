//! The original's cases of the folding of an If whose condition is constant, which only pass with the whole
//! optimization pipeline (026 T295, FR-126): `ConstantFoldingIfConstantInlining`,
//! `ConstantFoldingIfConstantInliningRebuildEdges` and `ConstantFoldingIfConstantInliningEdgesWithMiddleArgNonExisting`
//! of its `graph_transform_test.cc`. Each loads a model in a session with the default options, which runs every level,
//! and counts the operators of the graph the session keeps, its subgraphs included; nothing runs.
//!
//! The session loads as the importer reads (`contracts/onnx-import.md`): the two models written in the text syntax
//! through its parser ([`to_onnx`]), the file of the third one, whose inputs are 16-bit floats, through the importer's
//! conversion of those floats ([`halfs::convert_model`]). Then, as the session: the functions of the model expanded
//! before the optimizers (its inlining ahead of time), level 1, the partition, which expands the operators defined as
//! a function that no kernel takes (CastLike), levels 2 and 3, and the preparation of the graph for the CPU.

use std::collections::BTreeMap;

use teseladb_embed::import::halfs;
use teseladb_infer::exec::KernelRegistry;
use teseladb_infer::model::{self, Graph, Loaded, Model, Node, Weight, lift_constants};
use teseladb_infer::onnx::{self, Limits, NoExternalFiles, normalize_domain};
use teseladb_infer::optimize::pipeline::{PipelineOptions, TransformerLevel, manager};
use teseladb_infer::plan::prepare::prepare;
use teseladb_infer::shape::function::{SchemaFunctions, expand, expand_model};
use teseladb_infer::shape::infer::infer_model;
use teseladb_infer::shape::parser::model::{parse_model_text, to_onnx};

/// The repository, from the crate's folder.
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// The pinned list of the copy of the original, whose files `scripts/fetch-pinned.sh` brings to [`PINNED_DIR`].
const PINNED_LIST: &str = "scripts/runtime-origin.sha256";
/// Where the pinned files go, under the repository.
const PINNED_DIR: &str = ".tools/runtime-origin";
/// The end of the path of the model of `ConstantFoldingIfConstantInliningRebuildEdges` in the pinned list.
const NESTED_IFS_SUFFIX: &str =
    "/test/testdata/transform/transform_nested_ifs_toplogical_sorted_nodes.onnx";

/// A model written in the text syntax, loaded.
fn load_text(text: &str) -> Loaded<'static> {
    let parsed = parse_model_text(text).expect("the text parses");
    let onnx_model = to_onnx(&parsed).expect("the reader takes the model");
    onnx::check_model(&onnx_model).expect("the model passes the reader's checks");
    let loaded = model::from_onnx(onnx_model).expect("the model loads");
    owned(&loaded)
}

/// The pinned file of the original whose path ends in `suffix`, loaded with its 16-bit floats in `f32`.
fn load_pinned(suffix: &str) -> Loaded<'static> {
    let read = |path: &str| {
        std::fs::read(path).unwrap_or_else(|e| {
            panic!("cannot open {path} ({e}); fetch it with scripts/fetch-pinned.sh {PINNED_LIST}")
        })
    };
    let list = String::from_utf8(read(&format!("{REPOSITORY}/{PINNED_LIST}"))).expect("a list");
    let relative = list
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .find(|path| path.ends_with(suffix))
        .unwrap_or_else(|| panic!("{PINNED_LIST} has no file ending in {suffix}"));
    let bytes = read(&format!("{REPOSITORY}/{PINNED_DIR}/{relative}"));
    let onnx_model =
        onnx::read_model(&bytes, &Limits::default(), &NoExternalFiles).expect("it reads");
    let loaded = model::from_onnx(halfs::convert_model(onnx_model)).expect("it loads");
    owned(&loaded)
}

/// A loaded model whose weights own their bytes.
fn owned(loaded: &Loaded<'_>) -> Loaded<'static> {
    let weights = loaded
        .weights
        .iter()
        .map(|w| Weight {
            name: w.name.clone(),
            dtype: w.dtype,
            dims: w.dims.clone(),
            data: w.data.to_vec().into(),
        })
        .collect();
    Loaded { model: loaded.model.clone(), weights, constants: loaded.constants.clone() }
}

/// The model with the operators no kernel of `registry` takes expanded into their bodies, the Constant nodes of the
/// bodies made weights and its types inferred again; a model with nothing to expand stays as it is.
fn inlined(registry: &KernelRegistry, model: &Model, weights: &mut Vec<Weight<'static>>) -> Model {
    let has_kernel = |n: &Node| {
        let domain = normalize_domain(&n.domain);
        registry.iter().any(|k| k.def().domain() == domain && k.def().op_name() == n.op_type)
    };
    let graph = expand(&model.graph, &SchemaFunctions(|n: &Node| !has_kernel(n)))
        .expect("the bodies of the functions expand");
    if graph == model.graph {
        return model.clone();
    }
    let (graph, _) = lift_constants(&graph, weights).expect("the constants of the bodies lift");
    infer_model(&Model { graph, ..model.clone() }, weights).expect("the expanded graph infers")
}

/// The graph a session with the default options keeps for a loaded model, prepared for the CPU.
fn session(loaded: &Loaded<'static>) -> Graph {
    let registry = teseladb_infer_ops::cpu_kernels().expect("the registry");
    let mut weights = loaded.weights.clone();
    // The inlining ahead of time, which runs for a model with functions of its own: their calls and the operators
    // no kernel takes.
    let mut model = if loaded.model.functions.is_empty() {
        infer_model(&loaded.model, &weights).expect("the model infers")
    } else {
        let expanded = expand_model(&loaded.model).expect("the model's functions expand");
        let (graph, _) = lift_constants(&expanded.graph, &mut weights)
            .expect("the constants of the bodies lift");
        let typed = infer_model(&Model { graph, ..expanded }, &weights).expect("the model infers");
        inlined(&registry, &typed, &mut weights)
    };
    let standard_opset = model.opsets.iter().find(|o| o.domain.is_empty()).map(|o| o.version);
    let options = PipelineOptions { standard_opset, ..PipelineOptions::default() };
    let manager = manager(&options, &registry).expect("the pipeline");
    for level in TransformerLevel::ALL {
        if level == TransformerLevel::Level2 {
            // The partition, after level 1.
            model = inlined(&registry, &model, &mut weights);
        }
        manager
            .apply_transformers(level, &mut model.graph, &mut weights)
            .expect("the level applies");
    }
    prepare(
        model.clone(),
        &weights,
        &registry,
        teseladb_infer_ops::cpu::detected_cpu(),
        usize::MAX,
    )
    .expect("the session initializes");
    model.graph
}

/// How many nodes of each operator a graph and its subgraphs hold, as the original's `CountOpsInGraph`: the operator
/// of another domain than the standard one as `domain.operator`.
fn count_ops(graph: &Graph) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    add_ops(graph, &mut counts);
    counts
}

fn add_ops(graph: &Graph, counts: &mut BTreeMap<String, usize>) {
    for n in &graph.nodes {
        let domain = normalize_domain(&n.domain);
        let key =
            if domain.is_empty() { n.op_type.clone() } else { format!("{domain}.{}", n.op_type) };
        *counts.entry(key).or_insert(0) += 1;
        for sub in n.subgraphs() {
            add_ops(sub, counts);
        }
    }
}

fn op_count(counts: &BTreeMap<String, usize>, op: &str) -> usize {
    counts.get(op).copied().unwrap_or(0)
}

/// The original's `ConstantFoldingIfConstantInlining`: the function is inlined ahead of time and two of its three If
/// nodes fold; the last one stays, because its condition depends on the size of an input.
#[test]
fn constant_folding_if_constant_inlining() {
    let code = r#"
  <
  ir_version: 8,
  opset_import: [ "" : 16, "local" : 1 ]
  >
  agraph (float[128] x, float[128] x1) => (float[N] y)
  {
      y = local.aten_gather <dim: int = 1, sparse_grad: int = 0> (x, x1)
  }
  <
    opset_import: [ "" : 16, "local" : 1],
    domain: "local"
  >
  aten_gather <dim>(self, index) => (result_16)
  {
     tmp = Shape (index)
     tmp_0 = Size (tmp)
     int64_0 = Constant <value: tensor = int64 int64_0 {0}> ()
     int64_0_cast = CastLike (int64_0, tmp_0)
     cond = Equal (tmp_0, int64_0_cast)
     result_16 = If (cond) <then_branch: graph = thenGraph_10 () => ( result) {
        result = Identity (self)
     }, else_branch: graph = elseGraph_10 () => ( result_15) {
        tmp_1 = Shape (self)
        tmp_2 = Size (tmp_1)
        int64_0_3 = Constant <value: tensor = int64 int64_0_3 {0}> ()
        int64_0_3_cast = CastLike (int64_0_3, tmp_2)
        cond_4 = Equal (tmp_2, int64_0_3_cast)
        self_8 = If (cond_4) <then_branch: graph = thenGraph_13 () => ( self_6) {
           tmp_5 = Constant <value_ints: ints = [-1]> ()
           self_6 = Reshape (self, tmp_5)
        }, else_branch: graph = elseGraph_13 () => ( self_7) {
           self_7 = Identity (self)
        }>
        tmp_9 = Size (index)
        int64_0_10 = Constant <value: tensor = int64 int64_0_10 {0}> ()
        int64_0_10_cast = CastLike (int64_0_10, tmp_9)
        cond_11 = Equal (tmp_9, int64_0_10_cast)
        result_15 = If (cond_11) <then_branch: graph = thenGraph_15 () => ( result_12) {
           result_12 = CastLike (index, self_8)
        }, else_branch: graph = elseGraph_15 () => ( result_14) {
           index_13 = Cast <to: int = 7> (index)
           result_14 = GatherElements <axis: int = @dim> (self_8, index_13)
        }>
     }>
  }
"#;
    let loaded = load_text(code);
    assert_eq!(op_count(&count_ops(&loaded.model.graph), "local.aten_gather"), 1);

    let counts = count_ops(&session(&loaded));
    assert_eq!(op_count(&counts, "local.aten_gather"), 0, "{counts:?}");
    assert_eq!(op_count(&counts, "If"), 1, "{counts:?}");
}

/// The original's `ConstantFoldingIfConstantInliningRebuildEdges`: nested If nodes of a function of the model, whose
/// inputs are 16-bit floats, all fold, down to the branch of the norm of order 2, a ReduceL2.
///
/// The original counts that ReduceL2 as its body (a Mul, a ReduceSum, a Cast to double, a Sqrt and a CastLike that
/// becomes a Cast): its CPU provider has no ReduceL2 of 16-bit floats, so the session expands the operator into its
/// function. Here the importer turns the 16-bit floats into `f32` before anything else (`contracts/onnx-import.md`,
/// step 4), the ReduceL2 of `f32` has its kernel and stays one node; the rest of the graph is the original's.
#[test]
fn constant_folding_if_constant_inlining_rebuild_edges() {
    let counts = count_ops(&session(&load_pinned(NESTED_IFS_SUFFIX)));
    let expected = [
        ("pkg.onnxscript.torch_lib._aten_linalg_vector_norm_no_dim_onnx", 0),
        ("If", 0),
        ("Reshape", 1),
        ("Abs", 1),
        ("ReduceL2", 1),
        ("Mul", 0),
        ("ReduceSum", 0),
        ("Sqrt", 0),
        ("Cast", 0),
    ];
    assert_eq!(counts.values().sum::<usize>(), 3, "{counts:?}");
    for (op, n) in expected {
        assert_eq!(op_count(&counts, op), n, "{op} in {counts:?}");
    }
}

/// The original's `ConstantFoldingIfConstantInliningEdgesWithMiddleArgNonExisting`: the node of a branch that stays,
/// whose second input is missing, keeps its inputs when the If around it folds into the branch of an If.
///
/// The original's node is a Resize, outside the executor's operators, which the inference of types refuses. Here it
/// is a Clip, whose minimum (the second input) is missing in the same way and whose maximum is a scalar, so the
/// scales of the original are one float instead of a list of one: the edges the test checks are the same.
#[test]
fn constant_folding_if_constant_inlining_edges_with_middle_arg_non_existing() {
    let code = r#"
  <
  ir_version: 8,
  opset_import: [ "" : 16, "local" : 1 ]
  >
  agraph (float[128] x, float[128] x1) => (float[N] y)
  {
      y = local.aten_gather <dim: int = 1, sparse_grad: int = 0> (x, x1)
  }
  <
    opset_import: [ "" : 16, "local" : 1],
    domain: "local"
  >
  aten_gather <dim>(self, index) => (result_16)
  {
     resize_scales = Constant <value_float: float = 1.5> ()
     tmp_0 = Size (index)
     int64_0 = Constant <value: tensor = int64 int64_0 {0}> ()
     int64_0_cast = CastLike (int64_0, tmp_0)
     cond = Equal (tmp_0, int64_0_cast)
     result_16 = If (cond) <then_branch: graph = thenGraph_10 () => ( result) {
        result = Identity (self)
     }, else_branch: graph = elseGraph_10 () => ( result_15) {
        tmp_1 = Shape (self)
        tmp_2 = Size (tmp_1)
        int64_0_3 = Constant <value: tensor = int64 int64_0_3 {0}> ()
        int64_0_3_cast = CastLike (int64_0_3, tmp_2)
        cond_4 = Equal (tmp_2, int64_0_3_cast)
        self_8 = If (cond_4) <then_branch: graph = thenGraph_13 () => ( self_6) {
           tmp_5 = Constant <value_ints: ints = [-1]> ()
           self_6 = Reshape (self, tmp_5)
        }, else_branch: graph = elseGraph_13 () => ( self_7) {
           self_71 = Mul(self, self)
           float_size = CastLike (tmp_0, resize_scales)
           non_constant_resize_scales = Mul(float_size, resize_scales)
           self_7 = Clip(self_71,, non_constant_resize_scales)
        }>
        tmp_9 = Size (index)
        int64_0_10 = Constant <value: tensor = int64 int64_0_10 {0}> ()
        int64_0_10_cast = CastLike (int64_0_10, tmp_9)
        cond_11 = Equal (tmp_9, int64_0_10_cast)
        result_15 = If (cond_11) <then_branch: graph = thenGraph_15 () => ( result_12) {
           result_12 = CastLike (index, self_8)
        }, else_branch: graph = elseGraph_15 () => ( result_14) {
           index_13 = Cast <to: int = 7> (index)
           result_14 = GatherElements <axis: int = @dim> (self_8, index_13)
        }>
     }>
  }
  "#;
    let graph = session(&load_text(code));
    let counts = count_ops(&graph);
    assert_eq!(op_count(&counts, "If"), 2, "{counts:?}");
    assert_eq!(op_count(&counts, "Clip"), 1, "{counts:?}");

    let outer = graph.nodes.iter().find(|n| n.op_type == "If").expect("an If");
    let else_branch = outer
        .attributes
        .iter()
        .find(|a| a.name == "else_branch")
        .and_then(|a| match &a.value {
            model::AttrValue::Graph(g) => Some(g),
            _ => None,
        })
        .expect("an else branch");
    let resize = else_branch.nodes.iter().find(|n| n.op_type == "Clip").expect("the Clip");
    // Two input edges, from nodes of the branch, at positions 0 and 2; the input at 1 is missing.
    let edges: Vec<usize> = resize
        .inputs
        .iter()
        .enumerate()
        .filter(|(_, v)| {
            v.is_some_and(|v| else_branch.nodes.iter().any(|n| n.outputs.contains(&Some(v))))
        })
        .map(|(i, _)| i)
        .collect();
    assert_eq!(edges, [0, 2]);
    assert_eq!(resize.inputs.get(1), Some(&None));
}
