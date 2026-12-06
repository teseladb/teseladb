//! The harness of the node conformance cases (026 T236, FR-128, SC-019).
//!
//! The cases are those of T049: for each operator in scope and each of its versions in opsets 7 to 26, the format's
//! node test cases, each a model of one node with its data sets (inputs and expected outputs), and the tolerance of the
//! case (`cases.tsv`, the relative and absolute tolerance the format's own test runner compares with). Next to them,
//! per platform, what the original does with each case (`results/<system>-<machine>.tsv`). The files live in
//! teseladb-compat; `scripts/fetch-pinned.sh scripts/conformance-cases.sha256` brings them, checked by SHA-256, to
//! `.tools/conformance/`, and the repository holds none of them.
//!
//! A case runs as a model: its graph is loaded as the executor loads a model, each node finds its kernel in the
//! registry of the CPU's kernels and computes, in order, over the inputs of the data set, and every graph output is
//! compared with the expected one: the same element type, the same shape and each element within the case's tolerance
//! as the format's runner allows it (`|got - expected| <= atol + rtol * |expected|`, two NaN equal). A case passes
//! when every data set does.
//!
//! A case the original does not pass on this platform is annotated with its reason: it is reported with what the
//! executor does with it, and its result does not decide the operator, whose kernel is a translation of the original.
//! Every other case of the operator must pass.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use teseladb_infer::exec::{
    Arena, Budget, Job, KernelContext, KernelOutput, KernelRegistry, NoDeadline, NotCancelled,
    Sequential, SequentialExecutor,
};
use teseladb_infer::model::{self, Graph, GraphError, Model, Node, Weight};
use teseladb_infer::onnx::{
    self, ElemType, Limits, NoExternalFiles, OnnxError, TensorProto, normalize_domain,
};
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_infer::plan::memory_plan::PlanCache;
use teseladb_infer::plan::prepare::prepare;
use teseladb_infer::shape::function::{self, SchemaFunctions};
use teseladb_infer::shape::infer::infer_model;
use teseladb_infer::tensor::{DataType, Element, JobMemory, Tensor, TensorShape};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::QuantKernel;

/// Where `scripts/fetch-pinned.sh` leaves the cases, from the crate's folder.
const CASES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.tools/conformance");
/// The pinned list of the cases.
const CASES_LIST: &str = "scripts/conformance-cases.sha256";
/// The table of cases.
const CASES_TABLE: &str = "cases.tsv";
/// The folder of the cases' models and data sets.
const NODE_DIR: &str = "node";
/// The folder of the original's results.
const RESULTS_DIR: &str = "results";
/// The original's result for a case it passes.
const ORIGINAL_PASS: &str = "pass";
/// The memory of the job a case runs in: more than any case of the format needs.
const CASE_MEMORY_BYTES: usize = 1 << 32;
/// Prefix of the folder of a data set.
const DATA_SET_PREFIX: &str = "test_data_set_";

/// A case of the table.
#[derive(Clone, Debug)]
pub struct Case {
    /// The case's name, which is its folder under `node/`.
    pub name: String,
    /// The operator, of the standard domain.
    pub operator: String,
    /// Relative tolerance.
    pub rtol: f64,
    /// Absolute tolerance.
    pub atol: f64,
}

/// What the original does with a case it does not pass.
#[derive(Clone, Debug)]
pub struct Annotation {
    /// Its result: a difference in an output or an error.
    pub result: String,
    /// Its reason.
    pub reason: String,
}

/// The cases and what the original does with them on this platform.
pub struct Suite {
    dir: PathBuf,
    cases: Vec<Case>,
    annotations: BTreeMap<String, Annotation>,
    platform: String,
}

/// The rows of a table of tab-separated values with a header, each as a map from column to value.
fn read_table(path: &Path) -> Vec<BTreeMap<String, String>> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| {
        panic!("{}: {e}; run scripts/fetch-pinned.sh {CASES_LIST}", path.display())
    });
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split('\t').collect();
    lines
        .filter(|l| !l.is_empty())
        .map(|l| {
            header.iter().map(|h| h.to_string()).zip(l.split('\t').map(str::to_string)).collect()
        })
        .collect()
}

fn column<'r>(row: &'r BTreeMap<String, String>, name: &str, path: &Path) -> &'r str {
    row.get(name)
        .map_or_else(|| panic!("{}: a row without column {name}", path.display()), String::as_str)
}

fn number<T: std::str::FromStr>(row: &BTreeMap<String, String>, name: &str, path: &Path) -> T {
    let text = column(row, name, path);
    text.parse()
        .unwrap_or_else(|_| panic!("{}: column {name} is not a number: {text}", path.display()))
}

/// The variables that force the math kernels the cases run with, by their names in the math crate; the fastest of
/// this CPU without them. `scripts/infer-conformance.sh` sets one at a time to run the cases with each kernel.
pub const FLOAT_KERNEL_VAR: &str = "TESELADB_INFER_FLOAT_KERNEL";
pub const QUANT_KERNEL_VAR: &str = "TESELADB_INFER_QUANT_KERNEL";

/// The target of the cases with the floating-point kernel `float` and the 8-bit kernel `quant`, each the fastest of
/// this CPU when not named.
///
/// # Errors
///
/// A kernel this CPU does not have, by its name.
pub fn forced_cpu(float: Option<&str>, quant: Option<&str>) -> Result<CpuTarget, String> {
    let float = match float {
        None => FloatKernel::detect(),
        Some(name) => FloatKernel::by_name(name)
            .ok_or_else(|| format!("this CPU has no floating-point kernel {name}"))?,
    };
    let quant = match quant {
        None => QuantKernel::detect(),
        Some(name) => QuantKernel::by_name(name)
            .ok_or_else(|| format!("this CPU has no 8-bit kernel {name}"))?,
    };
    Ok(teseladb_infer_ops::cpu::cpu_target(float, quant))
}

/// The target every case runs with: the kernels [`FLOAT_KERNEL_VAR`] and [`QUANT_KERNEL_VAR`] name, read once.
///
/// # Panics
///
/// When a variable names a kernel this CPU does not have.
pub fn case_cpu() -> CpuTarget {
    static CPU: OnceLock<CpuTarget> = OnceLock::new();
    *CPU.get_or_init(|| {
        let float = std::env::var(FLOAT_KERNEL_VAR).ok();
        let quant = std::env::var(QUANT_KERNEL_VAR).ok();
        forced_cpu(float.as_deref(), quant.as_deref()).unwrap_or_else(|e| panic!("{e}"))
    })
}

/// The platform as the original's results name it: `<system>-<machine>`, as Python's `platform` writes them.
pub fn platform() -> String {
    let system = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let machine = match (system, std::env::consts::ARCH) {
        ("darwin", "aarch64") => "arm64",
        (_, arch) => arch,
    };
    format!("{system}-{machine}")
}

impl Suite {
    /// The cases fetched to `.tools/conformance/` and the original's results for this platform, read once for every
    /// test of the binary: under Miri reading the tables takes over a minute.
    ///
    /// # Panics
    ///
    /// When the files are not there, with the command that fetches them, or when the original has no results for this
    /// platform.
    pub fn load() -> &'static Suite {
        static SUITE: OnceLock<Suite> = OnceLock::new();
        SUITE.get_or_init(|| Suite::load_from(Path::new(CASES_DIR), &platform()))
    }

    /// The cases of `dir` and the original's results for `platform`.
    pub fn load_from(dir: &Path, platform: &str) -> Suite {
        let table = dir.join(CASES_TABLE);
        let cases = read_table(&table)
            .iter()
            .map(|row| {
                let domain = column(row, "domain", &table);
                if !onnx::normalize_domain(domain).is_empty() {
                    panic!(
                        "{}: a case of domain {domain}; the harness runs the standard one",
                        table.display()
                    );
                }
                Case {
                    name: column(row, "case", &table).to_string(),
                    operator: column(row, "operator", &table).to_string(),
                    rtol: number(row, "rtol", &table),
                    atol: number(row, "atol", &table),
                }
            })
            .collect();
        let results = dir.join(RESULTS_DIR).join(format!("{platform}.tsv"));
        if !results.is_file() {
            panic!(
                "{}: the original has no results for {platform}; teseladb-compat's embed/conformance/run.sh writes them",
                results.display()
            );
        }
        let annotations = read_table(&results)
            .iter()
            .filter(|row| column(row, "result", &results) != ORIGINAL_PASS)
            .map(|row| {
                let annotation = Annotation {
                    result: column(row, "result", &results).to_string(),
                    reason: column(row, "reason", &results).to_string(),
                };
                (column(row, "case", &results).to_string(), annotation)
            })
            .collect();
        Suite { dir: dir.to_path_buf(), cases, annotations, platform: platform.to_string() }
    }

    /// Every operator of the cases.
    pub fn operators(&self) -> BTreeSet<String> {
        self.cases.iter().map(|c| c.operator.clone()).collect()
    }

    /// The cases of `operator`.
    pub fn cases_of(&self, operator: &str) -> Vec<&Case> {
        self.cases.iter().filter(|c| c.operator == operator).collect()
    }

    /// Runs the cases of `operator` with the kernels of `registry`. Under Miri it stops after the first case that
    /// decides the operator, since the interpreter would take hours over all of them and the kernels' own tests cover
    /// their code there; the cases annotated before it are run too.
    pub fn report(&self, registry: &KernelRegistry, operator: &str) -> OperatorReport {
        let mut report = OperatorReport {
            operator: operator.to_string(),
            platform: self.platform.clone(),
            ..OperatorReport::default()
        };
        for case in self.cases_of(operator) {
            if cfg!(miri) && report.required() > 0 {
                break;
            }
            report.cases += 1;
            let outcome = run_case(registry, &self.dir.join(NODE_DIR).join(&case.name), case);
            let why = match (self.annotations.get(&case.name), &outcome) {
                (Some(original), _) => {
                    Some(format!("the original gives {} ({})", original.result, original.reason))
                }
                (None, Err(CaseFailure::OutsideOpsets(_))) => Some(OUTSIDE_OPSETS.to_string()),
                (None, _) => None,
            };
            let here = outcome.err().map(|f| f.to_string());
            match (why, here) {
                (Some(why), here) => {
                    report.annotated.push(AnnotatedCase { case: case.name.clone(), why, here });
                }
                (None, None) => report.passed += 1,
                (None, Some(reason)) => report.failures.push((case.name.clone(), reason)),
            }
        }
        report
    }
}

/// Why a case whose model imports a standard opset outside 7 to 26 does not decide its operator.
const OUTSIDE_OPSETS: &str = "the model imports an opset of the standard domain outside 7 to 26, which the executor \
                              refuses at load (contracts/graph-runtime.md, «Operadores»)";

/// A case that does not pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaseFailure {
    /// The model imports a standard opset outside the executor's, and is refused at load as it should be.
    OutsideOpsets(String),
    /// Anything else: a load refused for another reason, a node without its kernel, a kernel that fails or an output
    /// that differs.
    Failed(String),
}

impl fmt::Display for CaseFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaseFailure::OutsideOpsets(reason) | CaseFailure::Failed(reason) => f.write_str(reason),
        }
    }
}

impl From<String> for CaseFailure {
    fn from(reason: String) -> CaseFailure {
        CaseFailure::Failed(reason)
    }
}

/// A case that does not decide its operator, with why and what the executor does with it.
#[derive(Clone, Debug)]
pub struct AnnotatedCase {
    /// The case.
    pub case: String,
    /// Why it does not decide the operator.
    pub why: String,
    /// The executor's failure, `None` when it passes.
    pub here: Option<String>,
}

/// What the cases of one operator give.
#[derive(Clone, Debug, Default)]
pub struct OperatorReport {
    /// The operator.
    pub operator: String,
    /// The platform.
    pub platform: String,
    /// Number of cases run.
    pub cases: usize,
    /// Cases that pass among those that decide the operator.
    pub passed: usize,
    /// Cases that fail among those that decide the operator, with their reason.
    pub failures: Vec<(String, String)>,
    /// Cases that do not decide the operator.
    pub annotated: Vec<AnnotatedCase>,
}

impl OperatorReport {
    /// Number of cases that decide the operator.
    pub fn required(&self) -> usize {
        self.cases - self.annotated.len()
    }

    /// Whether the operator has cases that decide it and every one passes.
    pub fn passes(&self) -> bool {
        self.required() > 0 && self.failures.is_empty()
    }
}

impl fmt::Display for OperatorReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} on {}: {} of {} cases pass ({} annotated)",
            self.operator,
            self.platform,
            self.passed,
            self.required(),
            self.annotated.len()
        )?;
        if self.required() == 0 {
            writeln!(f, "  no case decides the operator: every one is annotated")?;
        }
        for (case, reason) in &self.failures {
            writeln!(f, "  fails {case}: {reason}")?;
        }
        for a in &self.annotated {
            let here =
                a.here.as_deref().map_or_else(|| "passes".to_string(), |r| format!("fails: {r}"));
            writeln!(f, "  annotated {}: {}; here it {here}", a.case, a.why)?;
        }
        Ok(())
    }
}

/// An owned tensor of `dtype` and `dims` with the little-endian elements `data`.
fn owned(
    dtype: DataType,
    dims: &[i64],
    data: &[u8],
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, String> {
    /// The elements of `data`, each `size` bytes, as a tensor of `T`.
    fn decode<T: Element>(
        shape: TensorShape,
        data: &[u8],
        size: usize,
        memory: &mut JobMemory,
    ) -> Result<Tensor<'static>, String> {
        let values = data.chunks_exact(size).map(T::read_le).collect();
        Tensor::from_vec(shape, values, memory).map_err(|e| e.to_string())
    }
    let shape = TensorShape::from_i64(dims).map_err(|e| e.to_string())?;
    let size = dtype.size();
    match dtype {
        DataType::Bool => decode::<bool>(shape, data, size, memory),
        DataType::I8 => decode::<i8>(shape, data, size, memory),
        DataType::U8 => decode::<u8>(shape, data, size, memory),
        DataType::I16 => decode::<i16>(shape, data, size, memory),
        DataType::U16 => decode::<u16>(shape, data, size, memory),
        DataType::I32 => decode::<i32>(shape, data, size, memory),
        DataType::U32 => decode::<u32>(shape, data, size, memory),
        DataType::I64 => decode::<i64>(shape, data, size, memory),
        DataType::U64 => decode::<u64>(shape, data, size, memory),
        DataType::F32 => decode::<f32>(shape, data, size, memory),
        DataType::F64 => decode::<f64>(shape, data, size, memory),
    }
}

fn proto_tensor(t: &TensorProto<'_>, memory: &mut JobMemory) -> Result<Tensor<'static>, String> {
    match t.elem {
        ElemType::Tensor(dtype) => owned(dtype, &t.dims, &t.data, memory),
        other => Err(format!("tensor '{}' of {other:?}, outside the executor's types", t.name)),
    }
}

/// The tensor of file `path`.
fn read_tensor_file(path: &Path, memory: &mut JobMemory) -> Result<Tensor<'static>, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let proto = onnx::read_tensor(&bytes, &Limits::default())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    proto_tensor(&proto, memory)
}

/// The inputs and the expected outputs of each data set of a case, in order.
type DataSet = (Vec<Tensor<'static>>, Vec<Tensor<'static>>);

fn data_sets(dir: &Path, memory: &mut JobMemory) -> Result<Vec<DataSet>, String> {
    let mut folders: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(DATA_SET_PREFIX))
        })
        .collect();
    folders.sort();
    folders
        .iter()
        .map(|folder| {
            let read_all =
                |prefix: &str, memory: &mut JobMemory| -> Result<Vec<Tensor<'static>>, String> {
                    (0..)
                        .map(|i| folder.join(format!("{prefix}_{i}.pb")))
                        .take_while(|p| p.is_file())
                        .map(|p| read_tensor_file(&p, memory))
                        .collect()
                };
            Ok((read_all("input", memory)?, read_all("output", memory)?))
        })
        .collect()
}

/// Runs a case, every data set of it; the reason of the first that does not pass.
pub fn run_case(registry: &KernelRegistry, dir: &Path, case: &Case) -> Result<(), CaseFailure> {
    let bytes = fs::read(dir.join("model.onnx")).map_err(|e| format!("{}: {e}", dir.display()))?;
    let loaded =
        model::load(&bytes, &Limits::default(), &NoExternalFiles).map_err(|e| match e {
            GraphError::Onnx(OnnxError::OpsetOutOfRange { .. }) => {
                CaseFailure::OutsideOpsets(format!("load: {e}"))
            }
            other => CaseFailure::Failed(format!("load: {other}")),
        })?;
    let graph = expanded(registry, &loaded.model, &loaded.weights)?;
    let mut data_memory = JobMemory::new(CASE_MEMORY_BYTES);
    let weights = graph
        .initializers
        .iter()
        .map(|init| {
            let w = loaded.weights.get(init.tensor as usize).ok_or("a weight outside the table")?;
            let dims: Vec<i64> = w.dims.iter().map(|&d| d as i64).collect();
            Ok((init.value, owned(w.dtype, &dims, &w.data, &mut data_memory)?))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let has_subgraphs = graph.nodes.iter().any(|n| n.subgraphs().next().is_some());
    for (k, (inputs, expected)) in data_sets(dir, &mut data_memory)?.into_iter().enumerate() {
        let got = if has_subgraphs {
            let model = Model {
                opsets: loaded.model.opsets.clone(),
                graph: graph.clone(),
                functions: Vec::new(),
            };
            run_executor(registry, model, &loaded.weights, &weights, inputs)?
        } else {
            run_graph(registry, &graph, &weights, inputs)?
        };
        compare_outputs(&expected, &got, case).map_err(|e| format!("data set {k}: {e}"))?;
    }
    Ok(())
}

/// The graph of a case as the session runs it: each node of an operator with no kernel in `registry` whose schema has
/// a body (CastLike, for one) expanded into that body, as the original inlines the function of a node no kernel takes,
/// and the types of the values the bodies add inferred. A graph with nothing to expand stays as it was loaded.
fn expanded(
    registry: &KernelRegistry,
    model: &Model,
    weights: &[Weight<'_>],
) -> Result<Graph, CaseFailure> {
    let has_kernel = |n: &Node| {
        let domain = normalize_domain(&n.domain);
        registry.iter().any(|k| k.def().domain() == domain && k.def().op_name() == n.op_type)
    };
    let graph = function::expand(&model.graph, &SchemaFunctions(|n: &Node| !has_kernel(n)))
        .map_err(|e| CaseFailure::Failed(format!("expand: {e}")))?;
    let ops = |g: &Graph| g.nodes.iter().map(|n| n.op_type.clone()).collect::<Vec<_>>();
    // The values of a subgraph in the file may come without types, which the inference writes as the importer does
    // (FR-119): a graph with subgraphs is always inferred.
    let has_subgraphs = graph.nodes.iter().any(|n| n.subgraphs().next().is_some());
    if ops(&graph) == ops(&model.graph) && !has_subgraphs {
        return Ok(model.graph.clone());
    }
    let model = Model { opsets: model.opsets.clone(), graph, functions: Vec::new() };
    infer_model(&model, weights)
        .map(|m| m.graph)
        .map_err(|e| CaseFailure::Failed(format!("inference after the expansion: {e}")))
}

/// Runs a model whose nodes hold subgraphs (If, Loop, Scan) with the executor, which runs the subgraphs: prepared
/// for this CPU with its table of tensors `table`, the graph inputs that are weights fed from `weights` and the others
/// from `inputs`, in order.
fn run_executor(
    registry: &KernelRegistry,
    model: Model,
    table: &[Weight<'_>],
    weights: &[(u32, Tensor<'static>)],
    inputs: Vec<Tensor<'static>>,
) -> Result<Vec<Tensor<'static>>, String> {
    let mut data = inputs.into_iter();
    let fed: Vec<Tensor<'static>> = model
        .graph
        .inputs
        .iter()
        .map(|id| match weights.iter().find(|(w, _)| w == id) {
            Some((_, t)) => Ok(t.clone()),
            None => data
                .next()
                .ok_or_else(|| "the data set has fewer inputs than the graph".to_string()),
        })
        .collect::<Result<_, String>>()?;
    let cpu = case_cpu();
    let prepared = prepare(model, table, registry, cpu, usize::MAX).map_err(|e| e.to_string())?;
    let executor = SequentialExecutor::new(&prepared);
    let mut arena = Arena::new(CASE_MEMORY_BYTES);
    let mut plans = PlanCache::new();
    let mut budget = Budget::new(&NoDeadline, &NotCancelled);
    executor
        .execute(Job {
            inputs: &fed,
            arena: &mut arena,
            plans: &mut plans,
            budget: &mut budget,
            parallel: &Sequential,
            l2_cache_size: 0,
        })
        .map_err(|e| e.to_string())
}

/// Runs the nodes of `graph` in order over its weights and `inputs`, fed to the graph inputs that are not weights; its
/// outputs.
fn run_graph(
    registry: &KernelRegistry,
    graph: &Graph,
    weights: &[(u32, Tensor<'static>)],
    inputs: Vec<Tensor<'static>>,
) -> Result<Vec<Tensor<'static>>, String> {
    let mut values: Vec<Option<Tensor<'static>>> = vec![None; graph.values.len()];
    for (id, w) in weights {
        values[*id as usize] = Some(w.clone());
    }
    let fed: Vec<u32> =
        graph.inputs.iter().copied().filter(|id| values[*id as usize].is_none()).collect();
    if fed.len() != inputs.len() {
        return Err(format!(
            "the graph has {} inputs and the data set {}",
            fed.len(),
            inputs.len()
        ));
    }
    for (id, tensor) in fed.into_iter().zip(inputs) {
        values[id as usize] = Some(tensor);
    }
    let mut memory = JobMemory::new(CASE_MEMORY_BYTES);
    let constants: Vec<(u32, &Tensor<'static>)> = weights.iter().map(|(v, t)| (*v, t)).collect();
    for node in &graph.nodes {
        let kernel = registry.find(graph, node).map_err(|e| e.to_string())?;
        // The math kernels of the cases ([`case_cpu`]), by default the fastest of this CPU, those the node prepares its
        // models for; the weights are the graph's constants, which a kernel may read when it is built.
        let kernel = kernel
            .create_for_with_constants(node, graph, case_cpu(), &constants)
            .map_err(|e| format!("node '{}': {e}", node.label()))?;
        let mut outputs = node
            .outputs
            .iter()
            .map(|o| match o {
                None => Ok(KernelOutput::unused()),
                Some(id) => graph
                    .value(*id)
                    .and_then(|v| v.ty.as_ref())
                    .map(|t| KernelOutput::new(t.dtype))
                    .ok_or_else(|| format!("node '{}': output {id} has no type", node.label())),
            })
            .collect::<Result<Vec<_>, String>>()?;
        {
            let node_inputs =
                node.inputs
                    .iter()
                    .map(|i| match i {
                        None => Ok(None),
                        Some(id) => values[*id as usize].as_ref().map(Some).ok_or_else(|| {
                            format!("node '{}': input {id} has no value", node.label())
                        }),
                    })
                    .collect::<Result<Vec<_>, String>>()?;
            let mut ctx =
                KernelContext::new(node, &node_inputs, &mut outputs, &mut memory, &Sequential);
            kernel.compute(&mut ctx).map_err(|e| format!("node '{}': {e}", node.label()))?;
        }
        for (slot, id) in outputs.iter_mut().zip(&node.outputs) {
            if let Some(id) = id {
                let tensor = slot
                    .take()
                    .ok_or_else(|| format!("node '{}': output {id} not produced", node.label()))?;
                values[*id as usize] = Some(tensor);
            }
        }
    }
    graph
        .outputs
        .iter()
        .map(|id| {
            values[*id as usize].take().ok_or_else(|| format!("graph output {id} has no value"))
        })
        .collect()
}

fn compare_outputs(
    expected: &[Tensor<'static>],
    got: &[Tensor<'static>],
    case: &Case,
) -> Result<(), String> {
    if expected.len() != got.len() {
        return Err(format!("{} outputs, expected {}", got.len(), expected.len()));
    }
    for (i, (want, have)) in expected.iter().zip(got).enumerate() {
        compare(want, have, case.rtol, case.atol).map_err(|e| format!("output {i}: {e}"))?;
    }
    Ok(())
}

/// Whether `got` is `expected` within the tolerance, as the format's test runner compares two arrays.
pub fn compare(
    expected: &Tensor<'_>,
    got: &Tensor<'_>,
    rtol: f64,
    atol: f64,
) -> Result<(), String> {
    if got.dtype() != expected.dtype() {
        return Err(format!("type {}, expected {}", got.dtype(), expected.dtype()));
    }
    if got.shape() != expected.shape() {
        return Err(format!(
            "shape {:?}, expected {:?}",
            got.shape().dims(),
            expected.shape().dims()
        ));
    }
    // Two NaN are equal and an infinity only equals itself, as the format's runner compares.
    let close = |want: f64, have: f64| {
        (want.is_nan() && have.is_nan())
            || want == have
            || (want.is_finite()
                && have.is_finite()
                && (have - want).abs() <= atol + rtol * want.abs())
    };
    let pairs: Vec<(f64, f64)> = match expected.dtype() {
        DataType::F32 => floats::<f32>(expected, got, f64::from),
        DataType::F64 => floats::<f64>(expected, got, |v| v),
        DataType::Bool => floats::<bool>(expected, got, |v| f64::from(u8::from(v))),
        DataType::I8 => return integers::<i8>(expected, got, rtol, atol),
        DataType::U8 => return integers::<u8>(expected, got, rtol, atol),
        DataType::I16 => return integers::<i16>(expected, got, rtol, atol),
        DataType::U16 => return integers::<u16>(expected, got, rtol, atol),
        DataType::I32 => return integers::<i32>(expected, got, rtol, atol),
        DataType::U32 => return integers::<u32>(expected, got, rtol, atol),
        DataType::I64 => return integers::<i64>(expected, got, rtol, atol),
        DataType::U64 => return integers::<u64>(expected, got, rtol, atol),
    };
    let mismatched: Vec<usize> =
        (0..pairs.len()).filter(|&i| !close(pairs[i].0, pairs[i].1)).collect();
    match mismatched.first() {
        None => Ok(()),
        Some(&i) => Err(format!(
            "{} of {} elements differ; element {i} is {}, expected {} (rtol {rtol}, atol {atol})",
            mismatched.len(),
            pairs.len(),
            pairs[i].1,
            pairs[i].0
        )),
    }
}

fn floats<T: Element>(
    expected: &Tensor<'_>,
    got: &Tensor<'_>,
    to: impl Fn(T) -> f64,
) -> Vec<(f64, f64)> {
    let want = expected.to_vec::<T>().unwrap_or_default();
    let have = got.to_vec::<T>().unwrap_or_default();
    want.into_iter().zip(have).map(|(w, h)| (to(w), to(h))).collect()
}

/// Integers compared without rounding: the difference in 128 bits against the tolerance of the expected value.
fn integers<T: Element + Into<i128>>(
    expected: &Tensor<'_>,
    got: &Tensor<'_>,
    rtol: f64,
    atol: f64,
) -> Result<(), String> {
    let want = expected.to_vec::<T>().map_err(|e| e.to_string())?;
    let have = got.to_vec::<T>().map_err(|e| e.to_string())?;
    let differs = |(w, h): &(i128, i128)| {
        (h - w).unsigned_abs() as f64 > atol + rtol * w.unsigned_abs() as f64
    };
    let pairs: Vec<(i128, i128)> =
        want.into_iter().zip(have).map(|(w, h)| (w.into(), h.into())).collect();
    let mismatched: Vec<usize> = (0..pairs.len()).filter(|&i| differs(&pairs[i])).collect();
    match mismatched.first() {
        None => Ok(()),
        Some(&i) => Err(format!(
            "{} of {} elements differ; element {i} is {}, expected {}",
            mismatched.len(),
            pairs.len(),
            pairs[i].1,
            pairs[i].0
        )),
    }
}
