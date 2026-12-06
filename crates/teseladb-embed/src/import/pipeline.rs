//! The importer's pipeline (`contracts/onnx-import.md`, «Pasos»): from the bytes of a model in the graph format to the
//! model file of the executor `graph`.
//!
//! 1. Reads the model with the executor's own reader, which checks its opsets, its topological order and that its
//!    weights lie inside their files.
//! 2. Checks every operator against the executor's scope ([`super::scope`]).
//! 3. Turns the 16-bit floats into `f32` ([`super::halfs`]) and builds the graph, whose structure check refuses a
//!    value written twice.
//! 4. Expands the model's functions, and the operators defined as a function that have no kernel, with the types of
//!    their inputs; the Constant nodes of their bodies become weights.
//! 5. Infers the types and shapes of every value, a declared shape the inference contradicts replaced with a warning
//!    ([`super::graph_edit::infer_types`]).
//! 6. Keeps the output the descriptor reads. With `--quantize dynamic`, quantizes, refusing an opset of 9 or older,
//!    and infers again: the values the quantization adds come without a type. The quantization reads the types the
//!    format's tool infers from the file ([`super::graph_edit::infer_file_types`]), as the original's tool does.
//! 7. Applies the optimization pipeline of the executor's crate, then infers again; a node the optimizers fuse into
//!    an operator of the original's own domain brings the import of that domain into the model. The original
//!    quantizes the graph as read and optimizes the quantized graph when a session loads it, so the optimizers come
//!    after the quantization.
//! 8. Checks the inputs and the output against the kind of output and the limits, and works out the set of operators
//!    and the memory bound of the prepared model (`plan::memory_bound`).
//! 9. Runs the result on the fixed set of texts ([`super::selftest`]).
//! 10. Writes the model file with its descriptor and checks it as a node checks it at load (`plan::validate`). A
//!     sparse model's file carries its query weight table after the graph's weights, one weight per term of the
//!     output, and the activation of its output.
//!
//! The contract lists the expansion before the conversion of types. Here the conversion comes first because the graph
//! the expansion works on has no 16-bit type; the two commute, so the file is the same. Everything is a function of the
//! input: the same bytes and options give the same file and the same SHA-256.

use teseladb_infer::exec::KernelRegistry;
use teseladb_infer::model::check::GraphLimits;
use teseladb_infer::model::section::write_section;
use teseladb_infer::model::{self, Graph, Model, Node, Opset, lift_constants};
use teseladb_infer::onnx::{self, ExternalFiles, Limits};
use teseladb_infer::optimize::pipeline::{PipelineOptions, optimize};
use teseladb_infer::plan::memory_bound::memory_bound;
use teseladb_infer::plan::validate::{ModelInterface, validate_model};
use teseladb_infer::quantize::{DynamicOptions, quantize_dynamic};
use teseladb_infer::schema::{SchemaError, domain_range, min_operator_set};
use teseladb_infer::shape::function::{SchemaFunctions, expand, expand_model};

use super::descriptor::{
    DescriptorParts, MAX_TOKENS, build_descriptor, check_interface, interface, output_rank,
    tensors, weight_names, weight_shapes,
};
use super::graph_edit::{compact_weights, infer_file_types, infer_types, keep_output};
use super::selftest::self_test;
use super::sparse::{QUERY_WEIGHTS_OPTION, SPARSE_ACTIVATION_OPTION};
use super::{ImportError, ImportOptions, ImportTokenizer, Quantize, halfs, scope};
use crate::executor::TENSOR_QUERY_WEIGHTS;
use crate::weights::descriptor::Kind;
use crate::weights::format::{DIGEST_LEN, DType, MAX_GRAPH_VOCABULARY};
use crate::weights::model_writer::{TensorData, write_model};

/// Largest vocabulary of a model of level 2 (`contracts/encoder.md`, «Límites de un modelo»).
pub const MAX_VOCABULARY: u64 = MAX_GRAPH_VOCABULARY as u64;

/// A step of the pipeline, in the order the importer runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// 1, the reading.
    Read,
    /// 2, the check of the scope.
    Scope,
    /// 4, the conversion of the 16-bit floats.
    ConvertTypes,
    /// 3, the expansion of the functions.
    ExpandFunctions,
    /// 5, the inference of types and shapes.
    InferTypes,
    /// 6, the dynamic quantization.
    Quantize,
    /// 7, the optimizers.
    Optimize,
    /// 8, the inputs, the output and the descriptor's figures.
    Descriptor,
    /// 9, the run on the fixed set of texts.
    SelfTest,
    /// 10, the writing of the model file.
    Write,
}

/// An imported model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Imported {
    /// The model file.
    pub file: Vec<u8>,
    /// Its SHA-256, the last bytes of the file.
    pub sha256: [u8; DIGEST_LEN],
    /// The memory the descriptor declares: the bound of the prepared model.
    pub memory_bytes: u64,
    /// What the importer changed that whoever imports should know, in order.
    pub warnings: Vec<String>,
    /// The steps run, in order.
    pub steps: Vec<Step>,
}

/// Imports a model: `bytes` is its file, `files` hands its files of external data, `tokenizer` its tokenizer and
/// `registry` the kernels that fold constants, bound the memory and run the test.
///
/// # Errors
///
/// [`ImportError`] for the first step that refuses the model, with what it names.
pub fn import_onnx<'a>(
    bytes: &'a [u8],
    files: &dyn ExternalFiles<'a>,
    tokenizer: &dyn ImportTokenizer,
    options: &ImportOptions,
    registry: &KernelRegistry,
) -> Result<Imported, ImportError> {
    let mut steps = Vec::new();
    let mut warnings = Vec::new();
    check_sparse_options(options)?;
    if options.dimensions.is_some() {
        warnings.push(
            "the dimensions cut only the table of a static model; a graph keeps its output".into(),
        );
    }
    let read = onnx::read_model(bytes, &Limits::default(), files)
        .map_err(|e| ImportError::Read(e.into()))?;
    steps.push(Step::Read);
    scope::check_scope(&read)?;
    steps.push(Step::Scope);

    let converted = halfs::convert_model(read.clone());
    if converted != read {
        warnings.push("the 16-bit floats of the model are converted to float32".to_string());
    }
    let loaded = model::from_onnx(converted).map_err(ImportError::Read)?;
    let mut constants = loaded.constants;
    let mut weights = loaded.weights;
    steps.push(Step::ConvertTypes);

    let mut expanded = expand_model(&loaded.model).map_err(ImportError::Function)?;
    // The domains of the model's functions go with their calls: the file imports only the executor's.
    expanded.opsets.retain(|o| domain_range(&o.domain).is_some());
    let (typed, found) = infer_types(&expanded, &weights).map_err(ImportError::Inference)?;
    warnings.extend(found);
    let no_kernel = |node: &Node| !has_kernel(registry, node);
    let graph = expand(&typed.graph, &SchemaFunctions(no_kernel)).map_err(ImportError::Function)?;
    // The Constant nodes of the bodies become weights, as the original's inlining makes them initializers.
    let (graph, lifted) = lift_constants(&graph, &mut weights).map_err(ImportError::Read)?;
    constants.extend(lifted);
    let expanded = Model { graph, ..typed };
    steps.push(Step::ExpandFunctions);

    let (typed, found) = infer_types(&expanded, &weights).map_err(ImportError::Inference)?;
    warnings.extend(found);
    steps.push(Step::InferTypes);

    let iface = interface(&typed.graph, options)?;
    let mut model = keep_output(&typed, &iface.output);
    // The original quantizes the graph as it is read and optimizes the quantized graph when a session loads it; the
    // fusions it finds then (a product with its scale, a sum with its normalization) round as its kernels do only in
    // that order. Its tool quantizes the types the format's tool infers from the file, whose names for unknown sizes
    // decide which sums the session fuses with their normalization.
    if options.quantize == Quantize::Dynamic {
        let file_types = infer_file_types(&model, &loaded.model.graph, &weights)
            .map_err(ImportError::Inference)?;
        let (quantized, table) =
            quantize_dynamic(&file_types, &weights, &constants, &DynamicOptions::default())
                .map_err(ImportError::Quantize)?;
        let (typed, found) = infer_types(&quantized, &table).map_err(ImportError::Inference)?;
        warnings.extend(found);
        model = typed;
        weights = table;
        steps.push(Step::Quantize);
    }

    optimize(&mut model.graph, &mut weights, &PipelineOptions::default(), registry)
        .map_err(ImportError::Optimize)?;
    import_fused_domain(&mut model);
    let (model, found) = infer_types(&model, &weights).map_err(ImportError::Inference)?;
    warnings.extend(found);
    steps.push(Step::Optimize);

    let (model, weights) = compact_weights(&model, &weights);
    check_interface(&model.graph, &iface, options)?;
    check_limits(options, tokenizer)?;
    let operator_set = min_operator_set(&model).map_err(out_of_scope)?;
    let memory_bytes =
        memory_bound(&model, &weights, registry).map_err(ImportError::Prepare)? as u64;
    steps.push(Step::Descriptor);

    let dimensions = self_test(&model, &weights, registry, &iface, tokenizer, options)?;
    check_query_weights(options, dimensions)?;
    steps.push(Step::SelfTest);

    let section = write_section(&model).map_err(ImportError::Section)?;
    let names = weight_names(weights.len());
    let shapes = weight_shapes(&weights);
    let vocabulary = tokenizer.vocabulary();
    let vocabulary_shape = [vocabulary.len() as u64];
    let origin = origin_of(bytes);
    let descriptor = build_descriptor(
        options,
        &DescriptorParts {
            interface: &iface,
            tokenizer,
            dimensions,
            operator_set,
            memory_bytes,
            origin: &origin,
        },
    );
    let mut table =
        tensors(&weights, &names, &shapes, tokenizer.tensors(), vocabulary, &vocabulary_shape);
    let query_shape = [u64::from(dimensions)];
    if let Some(query) = &options.query_weights {
        let query = TensorData {
            name: TENSOR_QUERY_WEIGHTS,
            dtype: DType::F32,
            shape: &query_shape,
            bytes: query,
        };
        table.insert(names.len(), query);
    }
    let file = write_model(&descriptor, &section, &table).map_err(ImportError::Write)?;
    let inputs = iface.inputs();
    let check = ModelInterface {
        inputs: &inputs,
        output: &iface.output,
        output_ranks: &[output_rank(options)],
        operator_set,
    };
    validate_model(&section, &weights, &check, &GraphLimits::default())
        .map_err(ImportError::Load)?;
    steps.push(Step::Write);

    let mut sha256 = [0u8; DIGEST_LEN];
    sha256.copy_from_slice(&file[file.len() - DIGEST_LEN..]);
    Ok(Imported { file, sha256, memory_bytes, warnings, steps })
}

/// Whether a node of `graph` or of its subgraphs is of `domain`.
fn uses_domain(graph: &Graph, domain: &str) -> bool {
    graph.nodes.iter().any(|n| n.domain == domain || n.subgraphs().any(|g| uses_domain(g, domain)))
}

/// The optimizers fuse nodes into operators of the original's own domain, as the original does on a graph that
/// imports every domain it knows; the model imports that domain, at its opset, when a node of it is there, so that the
/// load check and the node take the fused nodes (the quantization does the same for its own nodes).
fn import_fused_domain(model: &mut Model) {
    let contrib = teseladb_names::ONNX_DOMAIN_CONTRIB;
    if !model.opsets.iter().any(|o| o.domain == contrib) && uses_domain(&model.graph, contrib) {
        model.opsets.push(Opset { domain: contrib.to_string(), version: onnx::CONTRIB_OPSET });
    }
}

/// A sparse model comes with its query weight table, and the options of a sparse model come with no other kind.
fn check_sparse_options(options: &ImportOptions) -> Result<(), ImportError> {
    let refused = |option, reason: String| Err(ImportError::SparseOption { option, reason });
    match (options.kind, &options.query_weights, options.sparse_activation) {
        (Kind::Sparse, None, _) => refused(
            QUERY_WEIGHTS_OPTION,
            "a sparse model needs its query weight table, which the operator sparse reads".into(),
        ),
        (Kind::Sparse, Some(_), _) => Ok(()),
        (kind, Some(_), _) => {
            refused(QUERY_WEIGHTS_OPTION, format!("only a sparse model has one, not {kind:?}"))
        }
        (kind, None, Some(_)) => {
            refused(SPARSE_ACTIVATION_OPTION, format!("only a sparse model has one, not {kind:?}"))
        }
        (_, None, None) => Ok(()),
    }
}

/// The query weight table has one weight per term of the vocabulary the graph's output gives.
fn check_query_weights(options: &ImportOptions, dimensions: u32) -> Result<(), ImportError> {
    match &options.query_weights {
        Some(table) if table.len() != dimensions as usize * std::mem::size_of::<f32>() => {
            Err(ImportError::QueryWeights {
                reason: format!(
                    "{} weights, and the graph's output has {dimensions} terms",
                    table.len() / std::mem::size_of::<f32>()
                ),
            })
        }
        _ => Ok(()),
    }
}

/// Whether the registry has a kernel of the node's operator for the version of its opset.
fn has_kernel(registry: &KernelRegistry, node: &Node) -> bool {
    let domain = onnx::normalize_domain(&node.domain);
    registry.iter().any(|k| {
        let def = k.def();
        let (start, end) = def.since_version();
        def.op_name() == node.op_type
            && onnx::normalize_domain(def.domain()) == domain
            && (start..=end).contains(&node.version)
    })
}

/// The limits of `contracts/encoder.md` on what the options and the tokenizer give.
fn check_limits(
    options: &ImportOptions,
    tokenizer: &dyn ImportTokenizer,
) -> Result<(), ImportError> {
    if options.max_tokens == 0 || options.max_tokens > MAX_TOKENS {
        return Err(ImportError::Limit {
            what: "the maximum length in tokens",
            value: u64::from(options.max_tokens),
            limit: u64::from(MAX_TOKENS),
        });
    }
    let vocabulary = tokenizer.vocabulary_size() as u64;
    if vocabulary > MAX_VOCABULARY {
        return Err(ImportError::Limit {
            what: "the vocabulary",
            value: vocabulary,
            limit: MAX_VOCABULARY,
        });
    }
    Ok(())
}

fn out_of_scope(e: SchemaError) -> ImportError {
    match e {
        SchemaError::NotFound { domain, name, version } => {
            ImportError::OutOfScope { domain, op: name, version, node: String::new() }
        }
        other => ImportError::OutOfScope {
            domain: String::new(),
            op: other.to_string(),
            version: 0,
            node: String::new(),
        },
    }
}

/// The origin the descriptor gives a model of one's own: the SHA-256 of the file it was imported from.
pub(crate) fn origin_of(bytes: &[u8]) -> String {
    let digest = teseladb_hash::sha256(bytes);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}
