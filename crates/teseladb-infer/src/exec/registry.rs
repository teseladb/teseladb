// Origin: 8820eae2c7eb52e156678c6b0555303c0f7398cbdc25ed93d1b3de9d5b095b76
// Origin: 673de532d7c809499962f56a78ba7c9d90a74ae290ca50fab43d8b07b1217268
// Origin: 9f70b63b755ecccda785a308075921b1ac1a6cfbbb81754e0a9ea137107a9c66
// Origin: 4e860cf6fef9e7258b656ec81307f48edca317932ed1d62d7f5928e76572bcab
// Origin: 27783f163b59c4f44927e1c3f85ac4cc73c50dccd2a0dfe5632baf81450fce63
//! The definition of a kernel and the registry of kernels (026 FR-117, FR-121), from the original's kernel definition
//! with its builder, its registry and the lookup the session does with it.
//!
//! A kernel is registered for an operator by domain and name, a range of versions of its schema and, for each type
//! constraint it cares about, the element types it computes ([`KernelDef`]). The range is closed, or open at its end
//! for a kernel of the newest version: the original then takes the kernel for that one version only, since a later
//! version of the schema may not be one the kernel computes. Two kernels of the same operator conflict when their
//! ranges meet and their types overlap in every constraint they share, unless they declare different reuse of inputs
//! by outputs; the second registration is refused. The standard domain is one domain whether written empty or with
//! its name.
//!
//! A node finds its kernel by its domain, its operator and the version of the schema its opset resolves to, among the
//! kernels whose range holds that version and whose constraints admit the element types of the node's values. With
//! several versions of an operator registered, that is the kernel of the highest version the model's opset admits. A
//! node without one comes back with its domain, operator and opset version, and the reason each candidate was turned
//! down. The original's execution providers are not translated: every kernel is a kernel of the CPU.

use std::collections::BTreeMap;
use std::fmt;

use super::kernel::{KernelError, KernelInfo, OpKernel};
use crate::model::{Graph, Node};
use crate::onnx::normalize_domain;
use crate::plan::cpu_adjust::CpuTarget;
use crate::schema::{FormalParameter, OpSchema, SchemaError, registry as schemas};
use crate::tensor::{DataType, Tensor};

/// End of the range of a kernel registered for its first version and every later one.
pub const OPEN_END: i64 = i64::MAX;

/// What a kernel computes: operator, range of versions and element types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelDef {
    op_name: &'static str,
    domain: &'static str,
    since_start: i64,
    since_end: i64,
    type_constraints: Vec<(&'static str, Vec<DataType>)>,
    may_inplace: Vec<(usize, usize)>,
    alias: Vec<(usize, usize)>,
}

impl KernelDef {
    /// A builder for a kernel of operator `op_name`, of the standard domain and every version from 1.
    #[must_use]
    pub fn builder(op_name: &'static str) -> KernelDefBuilder {
        KernelDefBuilder {
            def: KernelDef {
                op_name,
                domain: normalize_domain(""),
                since_start: 1,
                since_end: OPEN_END,
                type_constraints: Vec::new(),
                may_inplace: Vec::new(),
                alias: Vec::new(),
            },
        }
    }

    /// The operator.
    #[must_use]
    pub fn op_name(&self) -> &'static str {
        self.op_name
    }

    /// The domain; empty for the standard one.
    #[must_use]
    pub fn domain(&self) -> &'static str {
        self.domain
    }

    /// First and last version of the range, the last [`OPEN_END`] for an open one.
    #[must_use]
    pub fn since_version(&self) -> (i64, i64) {
        (self.since_start, self.since_end)
    }

    /// The element types of each type constraint the kernel declares.
    #[must_use]
    pub fn type_constraints(&self) -> &[(&'static str, Vec<DataType>)] {
        &self.type_constraints
    }

    /// The element types of type constraint `name`, if the kernel declares it.
    #[must_use]
    pub fn type_constraint(&self, name: &str) -> Option<&[DataType]> {
        self.type_constraints.iter().find(|(n, _)| *n == name).map(|(_, t)| t.as_slice())
    }

    /// Pairs (input, output) where the output may reuse the input's buffer.
    #[must_use]
    pub fn may_inplace(&self) -> &[(usize, usize)] {
        &self.may_inplace
    }

    /// Pairs (input, output) where the output is the input itself.
    #[must_use]
    pub fn alias(&self) -> &[(usize, usize)] {
        &self.alias
    }

    /// Whether `other` is registered for the same operator, versions and types, so that the two cannot be told apart.
    #[must_use]
    pub fn is_conflict(&self, other: &KernelDef) -> bool {
        if self.op_name != other.op_name || self.domain != other.domain {
            return false;
        }
        // An open range is taken, as the original does, to hold its first version only: a later version of the schema
        // is not known to be one the kernel computes.
        let (start, end) = (self.since_start, self.conservative_end());
        let (other_start, other_end) = (other.since_start, other.conservative_end());
        if start > other_end || other_start > end {
            return false;
        }
        // The one case of the original where they do not conflict on types: a constraint both declare with no type in
        // common.
        let types_apart = self.type_constraints.iter().any(|(name, types)| {
            other
                .type_constraint(name)
                .is_some_and(|theirs| !types.iter().any(|t| theirs.contains(t)))
        });
        if types_apart {
            return false;
        }
        // Same operator, versions and types: they still differ if one reuses an input or aliases one where the other
        // does not.
        pairs_within(&self.may_inplace, &other.may_inplace)
            && pairs_within(&self.alias, &other.alias)
    }

    fn conservative_end(&self) -> i64 {
        if self.since_end == OPEN_END { self.since_start } else { self.since_end }
    }
}

/// Whether the pairs of one kernel are all among those of another, and one has none only when the other has none, as
/// the original compares the reuse and the aliases of two kernels.
fn pairs_within(mine: &[(usize, usize)], theirs: &[(usize, usize)]) -> bool {
    if mine.is_empty() { theirs.is_empty() } else { mine.iter().all(|p| theirs.contains(p)) }
}

/// The builder of a [`KernelDef`].
#[derive(Clone, Debug)]
pub struct KernelDefBuilder {
    def: KernelDef,
}

impl KernelDefBuilder {
    /// The domain of the operator; the standard one may be written empty or with its name.
    #[must_use]
    pub fn domain(mut self, domain: &'static str) -> KernelDefBuilder {
        self.def.domain = normalize_domain(domain);
        self
    }

    /// A kernel of version `version` of the schema and every later one it is not told apart from.
    #[must_use]
    pub fn since_version(mut self, version: i64) -> KernelDefBuilder {
        self.def.since_start = version;
        self.def.since_end = OPEN_END;
        self
    }

    /// A kernel of the versions `start` to `end` of the schema, both included.
    #[must_use]
    pub fn since_versions(mut self, start: i64, end: i64) -> KernelDefBuilder {
        self.def.since_start = start;
        self.def.since_end = end;
        self
    }

    /// The element types the kernel computes for type constraint `name`; a second call for the same name replaces
    /// the first.
    #[must_use]
    pub fn type_constraint(mut self, name: &'static str, types: &[DataType]) -> KernelDefBuilder {
        let types = types.to_vec();
        match self.def.type_constraints.iter_mut().find(|(n, _)| *n == name) {
            Some(entry) => entry.1 = types,
            None => self.def.type_constraints.push((name, types)),
        }
        self
    }

    /// Output `output` may reuse the buffer of input `input`.
    #[must_use]
    pub fn may_inplace(mut self, input: usize, output: usize) -> KernelDefBuilder {
        self.def.may_inplace.push((input, output));
        self
    }

    /// Output `output` is input `input` itself.
    #[must_use]
    pub fn alias(mut self, input: usize, output: usize) -> KernelDefBuilder {
        self.def.alias.push((input, output));
        self
    }

    /// The definition.
    #[must_use]
    pub fn build(self) -> KernelDef {
        self.def
    }
}

/// Builds the kernel of a node.
pub type KernelCreateFn = fn(&KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError>;

/// A registered kernel: its definition and how it is built.
#[derive(Clone)]
pub struct KernelCreateInfo {
    def: KernelDef,
    create: KernelCreateFn,
}

impl fmt::Debug for KernelCreateInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KernelCreateInfo").field("def", &self.def).finish_non_exhaustive()
    }
}

impl KernelCreateInfo {
    /// The definition.
    #[must_use]
    pub fn def(&self) -> &KernelDef {
        &self.def
    }

    /// Builds the kernel of `node` of `graph`.
    ///
    /// # Errors
    ///
    /// The [`KernelError`] of a node the kernel refuses, an attribute for instance.
    pub fn create(&self, node: &Node, graph: &Graph) -> Result<Box<dyn OpKernel>, KernelError> {
        (self.create)(&KernelInfo::new(node, graph, &self.def))
    }

    /// Builds the kernel of `node` of `graph`, which sees `constants`, the graph's constant tensors by value
    /// ([`KernelInfo::try_get_constant_input`]).
    ///
    /// # Errors
    ///
    /// The [`KernelError`] of a node the kernel refuses, an attribute for instance.
    pub fn create_with_constants(
        &self,
        node: &Node,
        graph: &Graph,
        constants: &[(u32, &Tensor<'_>)],
    ) -> Result<Box<dyn OpKernel>, KernelError> {
        (self.create)(&KernelInfo::new(node, graph, &self.def).with_constant_inputs(constants))
    }

    /// Builds the kernel of `node` of `graph` for the math kernels of `cpu`.
    ///
    /// # Errors
    ///
    /// The [`KernelError`] of a node the kernel refuses.
    pub fn create_for(
        &self,
        node: &Node,
        graph: &Graph,
        cpu: CpuTarget,
    ) -> Result<Box<dyn OpKernel>, KernelError> {
        (self.create)(&KernelInfo::new(node, graph, &self.def).with_cpu(cpu))
    }

    /// Builds the kernel of `node` of `graph` for the math kernels of `cpu`, which sees `constants`, the graph's
    /// constant tensors by value.
    ///
    /// # Errors
    ///
    /// The [`KernelError`] of a node the kernel refuses.
    pub fn create_for_with_constants(
        &self,
        node: &Node,
        graph: &Graph,
        cpu: CpuTarget,
        constants: &[(u32, &Tensor<'_>)],
    ) -> Result<Box<dyn OpKernel>, KernelError> {
        (self.create)(
            &KernelInfo::new(node, graph, &self.def).with_cpu(cpu).with_constant_inputs(constants),
        )
    }
}

/// A registration the registry refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelRegistryError {
    /// A kernel of the operator is registered for the same versions and types.
    Conflict {
        /// Domain; empty for the standard one.
        domain: String,
        /// Operator.
        op_type: String,
        /// First version of the kernel already registered.
        since: i64,
    },
}

impl fmt::Display for KernelRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KernelRegistryError::Conflict { domain, op_type, since } => write!(
                f,
                "a kernel of {} {op_type} is already registered for the same versions and types, from version \
                 {since}",
                domain_label(domain)
            ),
        }
    }
}

impl std::error::Error for KernelRegistryError {}

/// A node the registry has no kernel for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelLookupError {
    /// The node's operator has no schema in its opset: it is out of scope.
    Schema(SchemaError),
    /// No kernel of the operator admits the node's version and types.
    NotFound {
        /// The node, by name or operator.
        node: String,
        /// Domain; empty for the standard one.
        domain: String,
        /// Operator.
        op_type: String,
        /// The opset version of the node's domain.
        version: i64,
        /// Why each kernel of the operator was turned down; empty when it has none.
        reasons: Vec<String>,
    },
}

impl fmt::Display for KernelLookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KernelLookupError::Schema(e) => write!(f, "{e}"),
            KernelLookupError::NotFound { node, domain, op_type, version, reasons } => {
                write!(
                    f,
                    "node '{node}': no kernel of {} {op_type} version {version}",
                    domain_label(domain)
                )?;
                if !reasons.is_empty() {
                    write!(f, " ({})", reasons.join("; "))?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for KernelLookupError {}

/// A domain for a message: its name, the standard one by the name the format gives it.
fn domain_label(domain: &str) -> &str {
    if domain.is_empty() { teseladb_names::ONNX_DOMAIN_STANDARD } else { domain }
}

/// The kernels of the executor, by domain and operator.
#[derive(Clone, Debug, Default)]
pub struct KernelRegistry {
    kernels: BTreeMap<&'static str, BTreeMap<&'static str, Vec<KernelCreateInfo>>>,
}

impl KernelRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> KernelRegistry {
        KernelRegistry::default()
    }

    /// Whether it has no kernel.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kernels.is_empty()
    }

    /// Number of kernels.
    #[must_use]
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    /// Every kernel, by domain, operator and order of registration.
    pub fn iter(&self) -> impl Iterator<Item = &KernelCreateInfo> {
        self.kernels.values().flat_map(BTreeMap::values).flatten()
    }

    /// Registers the kernel of `def`, built by `create`.
    ///
    /// # Errors
    ///
    /// [`KernelRegistryError::Conflict`] when a kernel registered before cannot be told apart from it; the registry
    /// is left as it was.
    pub fn register(
        &mut self,
        def: KernelDef,
        create: KernelCreateFn,
    ) -> Result<(), KernelRegistryError> {
        let kernels = self.kernels.entry(def.domain).or_default().entry(def.op_name).or_default();
        if let Some(registered) = kernels.iter().find(|k| k.def.is_conflict(&def)) {
            return Err(KernelRegistryError::Conflict {
                domain: def.domain.to_string(),
                op_type: def.op_name.to_string(),
                since: registered.def.since_start,
            });
        }
        kernels.push(KernelCreateInfo { def, create });
        Ok(())
    }

    /// The kernels of an operator, in the order of registration.
    fn candidates(&self, domain: &str, op_type: &str) -> &[KernelCreateInfo] {
        self.kernels
            .get(normalize_domain(domain))
            .and_then(|ops| ops.get(op_type))
            .map_or(&[], Vec::as_slice)
    }

    /// Of the kernels `accept` takes, the one of the highest first version, or why each was turned down.
    fn best<'r>(
        &'r self,
        domain: &str,
        op_type: &str,
        accept: impl Fn(&KernelDef) -> Result<(), String>,
    ) -> Result<&'r KernelCreateInfo, Vec<String>> {
        let mut best: Option<&KernelCreateInfo> = None;
        let mut reasons = Vec::new();
        for kernel in self.candidates(domain, op_type) {
            match accept(&kernel.def) {
                Ok(()) => {
                    if best.is_none_or(|b| b.def.since_start < kernel.def.since_start) {
                        best = Some(kernel);
                    }
                }
                Err(reason) => reasons.push(reason),
            }
        }
        best.ok_or(reasons)
    }

    /// The kernel of `node` of `graph`: the one whose range holds the version of the schema the node's opset resolves
    /// to and whose type constraints admit the element types of the node's values.
    ///
    /// # Errors
    ///
    /// [`KernelLookupError::Schema`] for an operator with no schema in the node's opset, and
    /// [`KernelLookupError::NotFound`] with the node's domain, operator and opset version when no kernel admits it.
    pub fn find(&self, graph: &Graph, node: &Node) -> Result<&KernelCreateInfo, KernelLookupError> {
        self.find_retyped(graph, node, &[])
    }

    /// The kernel `node` of `graph` would have if each input of `retyped` held its element type, present even where
    /// the node leaves it out: the kernel of a node an adjustment would change, before changing it.
    ///
    /// # Errors
    ///
    /// Those of [`KernelRegistry::find`].
    pub fn find_retyped(
        &self,
        graph: &Graph,
        node: &Node,
        retyped: &[(usize, DataType)],
    ) -> Result<&KernelCreateInfo, KernelLookupError> {
        let schema = schemas::resolve(node).map_err(KernelLookupError::Schema)?.schema;
        self.best(&node.domain, &node.op_type, |def| {
            verify_version(schema.since_version, def)?;
            match_node_types(def, schema, graph, node, retyped)
        })
        .map_err(|reasons| not_found(node, reasons))
    }

    /// The kernel of operator `op_type` of `domain` for version `version` of its schema, with one element type per
    /// type constraint (`types`), for a node that does not exist yet (an optimizer's).
    ///
    /// # Errors
    ///
    /// [`KernelLookupError::NotFound`] when no kernel admits them.
    pub fn find_by_types(
        &self,
        op_type: &str,
        domain: &str,
        version: i64,
        types: &[(&str, DataType)],
    ) -> Result<&KernelCreateInfo, KernelLookupError> {
        self.best(domain, op_type, |def| {
            verify_version(version, def)?;
            match_given_types(def, types)
        })
        .map_err(|reasons| KernelLookupError::NotFound {
            node: op_type.to_string(),
            domain: normalize_domain(domain).to_string(),
            op_type: op_type.to_string(),
            version,
            reasons,
        })
    }
}

/// Whether the range of `def` holds version `since` of the schema: its first version, or any version of a closed
/// range. An open range holds its first version only, as in the original.
fn verify_version(since: i64, def: &KernelDef) -> Result<(), String> {
    let (start, end) = def.since_version();
    if start == since || (end != OPEN_END && start <= since && since <= end) {
        return Ok(());
    }
    let end = if end == OPEN_END { "on".to_string() } else { format!("to {end}") };
    Err(format!(
        "version mismatch: the node's schema is version {since}, the kernel's from {start} {end}"
    ))
}

/// The formal inputs (`true`) and outputs (`false`) of `schema` typed by type constraint `name`, by index.
fn constraint_args(schema: &OpSchema, name: &str) -> Vec<(bool, usize)> {
    let typed = |params: &[FormalParameter], input: bool| -> Vec<(bool, usize)> {
        params
            .iter()
            .enumerate()
            .filter(|(_, p)| p.type_str == name)
            .map(|(i, _)| (input, i))
            .collect()
    };
    let mut args = typed(schema.inputs, true);
    args.extend(typed(schema.outputs, false));
    args
}

/// Whether the element types of the node's values match the type constraints of `def`: for each constraint, the
/// first value of the node it types, a missing optional one skipped. A formal variadic parameter is the last one, so
/// its first value is at its own index. An input of `retyped` holds the element type given there.
fn match_node_types(
    def: &KernelDef,
    schema: &OpSchema,
    graph: &Graph,
    node: &Node,
    retyped: &[(usize, DataType)],
) -> Result<(), String> {
    for (name, enabled) in &def.type_constraints {
        let args = constraint_args(schema, name);
        if args.is_empty() {
            return Err(format!(
                "type constraint {name} of the kernel is not in the schema of {} version {}",
                schema.name, schema.since_version
            ));
        }
        for (input, index) in args {
            let given = retyped.iter().find(|(i, _)| input && *i == index).map(|&(_, t)| t);
            let dtype = match given {
                Some(dtype) => dtype,
                None => {
                    let values = if input { &node.inputs } else { &node.outputs };
                    let Some(id) = values.get(index).copied().flatten() else { continue };
                    value_dtype(graph, id)?
                }
            };
            if !enabled.contains(&dtype) {
                return Err(format!(
                    "type constraint {name} of the kernel takes {} and the node has {dtype}",
                    type_list(enabled)
                ));
            }
            break;
        }
    }
    Ok(())
}

/// The element type of value `id` of `graph`.
fn value_dtype(graph: &Graph, id: u32) -> Result<DataType, String> {
    let value = graph.value(id).ok_or_else(|| format!("value {id} is not in the graph"))?;
    value.ty.as_ref().map(|t| t.dtype).ok_or_else(|| format!("value '{}' has no type", value.name))
}

/// Whether each given type constraint is one of `def` and admits its element type.
fn match_given_types(def: &KernelDef, types: &[(&str, DataType)]) -> Result<(), String> {
    for (name, dtype) in types {
        match def.type_constraint(name) {
            Some(enabled) if enabled.contains(dtype) => {}
            Some(enabled) => {
                return Err(format!(
                    "type constraint {name} of the kernel takes {} and not {dtype}",
                    type_list(enabled)
                ));
            }
            None => return Err(format!("the kernel has no type constraint {name}")),
        }
    }
    Ok(())
}

fn type_list(types: &[DataType]) -> String {
    types.iter().map(|t| t.name()).collect::<Vec<_>>().join(", ")
}

fn not_found(node: &Node, reasons: Vec<String>) -> KernelLookupError {
    KernelLookupError::NotFound {
        node: node.label().to_string(),
        domain: normalize_domain(&node.domain).to_string(),
        op_type: node.op_type.clone(),
        version: node.version,
        reasons,
    }
}
