//! Keyed stages on the cores and nodes of the cluster (025 FR-039, FR-043, FR-046, T225): the final half of an
//! aggregation by its groups and the hash join, each spread over the partitions the cut gives it, so neither runs
//! whole at the coordinator.
//!
//! [`keyed_cut`] finds, at a node of a physical plan, a keyed stage whose inputs are leaves the fragments of ranges
//! read: an aggregation with groups over one leaf (its fragments run the partial half, as [`crate::leaf`] cuts it,
//! and send each group's states by the hash of its keys) or a hash join over two leaves (each side sends its rows by
//! the hash of its keys). Each partition of the stage receives, from every fragment of its inputs, the rows whose
//! key hashes to it, runs the stage's operator over them and sends what it gives to the coordinator, which gathers.
//!
//! A stage travels as a [`StageSpec`], as a leaf travels as a [`FragmentSpec`]: its operator by kind, its join keys
//! by column, its join condition as an expression, and the specification of each leaf that feeds it, from which the
//! node that runs the stage rebuilds the schema of what it receives and the aggregates of the final half (the same
//! functions, arguments and names the partial half was built with). The spec rides in the `spec` bytes of an
//! `SqlFragment` frame; a document with the key `stage` is a stage, any other a leaf.
//!
//! What stays at the coordinator (the cut does not match): an aggregation without groups (one group: nothing to
//! spread), a null-aware anti join (`NOT IN` needs every right row), a cross join, a join whose keys differ in type
//! on its two sides (their hashes would differ), a join condition over columns whose names repeat across the sides,
//! and any input a fragment cannot carry whole.

use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_bson::{Document, Limits, RawDoc, Value};
use teseladb_columns::datatypes::{FieldRef, Schema, SchemaRef};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};

use crate::aggregate::{AggregateMode, HashAggregate};
use crate::driver::Node;
use crate::error;
use crate::fragment::{
    ExprSpec, FragmentSpec, MAX_BATCH_ROWS, OutKind, OutSpec, PartialSpec, SPEC_VERSION,
    ScanSpec as FragmentScan, StatementSpec, array, bad, boolean, document, get, int, string,
};
use crate::fragment_expr::{NodeFunctions, physical_of, spec_of};
use crate::fragment_plan::{
    aggregation_of, chain_operators, fragment_operators, read_schema, type_name,
};
use crate::join::{BuildSide, HashJoin, JoinType};
use crate::leaf::{LeafCut, LeafFactory, leaf_cut, partial_spec};
use crate::operator::Operator;
use crate::physical_expr::{PhysicalExpr, conjunction_opt};
use crate::physical_planner::{OperatorSpec, PhysicalPlan, ScanSpec};
use crate::source::BatchSource;
use crate::stage::split_aggregate;

/// The key of the document of a keyed stage.
const STAGE: &str = "stage";

/// What a keyed stage runs over what it receives.
#[derive(Debug, Clone, PartialEq)]
pub enum StageOp {
    /// The final half of the aggregation whose partial half its one input's leaf runs.
    FinalAggregate,
    /// A hash join of its two inputs, the left first.
    HashJoin {
        /// The kind; never a cross join.
        kind: JoinType,
        /// The key columns on the left side.
        left_keys: Vec<usize>,
        /// The key columns on the right side.
        right_keys: Vec<usize>,
        /// The condition a pair must also meet, over the left columns followed by the right ones.
        filter: Option<ExprSpec>,
        /// Whether a null key matches a null key.
        null_equal: bool,
        /// The side that builds, as the coordinator chose it by the rows of the ranges.
        build: BuildSide,
    },
}

/// An input of a keyed stage: the exchange that brings it and the leaf whose fragments send it.
#[derive(Debug, Clone, PartialEq)]
pub struct StageInput {
    /// The exchange.
    pub exchange: u32,
    /// The number of its first sender: its senders are `first_sender..first_sender + senders`.
    pub first_sender: u32,
    /// Its senders, the fragments of the leaf.
    pub senders: u32,
    /// The specification of the leaf's fragments (the scan's stretch is any range's).
    pub leaf: FragmentSpec,
}

/// The specification of one partition of a keyed stage.
#[derive(Debug, Clone, PartialEq)]
pub struct StageSpec {
    /// The partition it is, of the partitions its inputs send to.
    pub partition: u32,
    /// The core of its node it runs on.
    pub core: u32,
    /// Its inputs, in the order its operator takes them.
    pub inputs: Vec<StageInput>,
    /// Its operator.
    pub op: StageOp,
    /// What it runs over what its join gives before it sends, step by step: each step a fragment's filter and
    /// projection over the columns of the step below (its `scan` names their columns and types), the last one with
    /// the partial half of the aggregation above the join, whose final half the coordinator runs. Empty when it sends
    /// what its operator gives.
    pub post: Vec<FragmentSpec>,
    /// Where it sends what it gives: the exchange that gathers to the coordinator.
    pub out: OutSpec,
    /// The rows of a batch.
    pub batch_rows: u32,
    /// The bytes of credit each sender of its inputs starts with (`sqlExchangeCreditBytes` of the coordinator, which
    /// grants that first credit when it opens each fragment).
    pub credit: u64,
}

/// A keyed stage of a plan with the leaves that feed it.
#[derive(Debug, Clone)]
pub struct KeyedCut {
    /// The leaves that feed it, each sending by the hash of its key to the stage's partitions: one for a final
    /// aggregation, the left side then the right side for a join.
    pub inputs: Vec<LeafCut>,
    /// What each partition runs; the caller fills each input's exchange and senders, the partition, its core and
    /// where it sends.
    pub stage: StageSpec,
    /// The partitions, as (node, core).
    pub partitions: Vec<(u32, u32)>,
    /// The schema of what each partition sends.
    pub schema: SchemaRef,
    /// What each partition runs, as the plan's operator: the final half of the aggregation, or the join. `EXPLAIN`
    /// shows it as the stage's one operator, and a partition's counters are its (FR-039).
    pub operator: OperatorSpec,
    /// What the coordinator runs over what the partitions send, if anything: the final half of the aggregation whose
    /// partial half ends the chain of a join's partitions ([`StageSpec::post`]).
    pub above: Option<OperatorSpec>,
}

fn join_name(kind: JoinType) -> Option<&'static str> {
    Some(match kind {
        JoinType::Inner => "inner",
        JoinType::Left => "left",
        JoinType::Right => "right",
        JoinType::Full => "full",
        JoinType::Semi => "semi",
        JoinType::Anti => "anti",
        JoinType::Cross => return None,
    })
}

fn join_of(name: &str) -> Result<JoinType> {
    Ok(match name {
        "inner" => JoinType::Inner,
        "left" => JoinType::Left,
        "right" => JoinType::Right,
        "full" => JoinType::Full,
        "semi" => JoinType::Semi,
        "anti" => JoinType::Anti,
        _ => return Err(bad("kind of join")),
    })
}

fn columns_value(columns: &[usize]) -> Value {
    Value::Array(
        columns
            .iter()
            .map(|&column| Value::Int64(i64::try_from(column).unwrap_or(i64::MAX)))
            .collect(),
    )
}

fn columns_of(doc: &Document, key: &str) -> Result<Vec<usize>> {
    array(doc, key)?
        .iter()
        .map(|value| match value {
            Value::Int64(column) => usize::try_from(*column).map_err(|_| bad(key)),
            Value::Int32(column) => usize::try_from(*column).map_err(|_| bad(key)),
            _ => Err(bad(key)),
        })
        .collect()
}

fn u32_of(doc: &Document, key: &str) -> Result<u32> {
    u32::try_from(int(doc, key)?).map_err(|_| bad(key))
}

impl StageSpec {
    /// What the functions of the stage see of the statement: its first input's.
    pub fn statement(&self) -> StatementSpec {
        self.inputs.first().map(|input| input.leaf.statement.clone()).unwrap_or_default()
    }

    /// The specification as a document.
    pub fn to_document(&self) -> Document {
        let mut stage = Document::new();
        stage.push("partition", Value::Int64(i64::from(self.partition)));
        stage.push("core", Value::Int64(i64::from(self.core)));
        let inputs = self
            .inputs
            .iter()
            .map(|input| {
                let mut item = Document::new();
                item.push("exchange", Value::Int64(i64::from(input.exchange)));
                item.push("firstSender", Value::Int64(i64::from(input.first_sender)));
                item.push("senders", Value::Int64(i64::from(input.senders)));
                item.push("leaf", Value::Document(input.leaf.to_document()));
                Value::Document(item)
            })
            .collect();
        stage.push("inputs", Value::Array(inputs));
        let mut op = Document::new();
        match &self.op {
            StageOp::FinalAggregate => op.push("kind", "finalAggregate"),
            StageOp::HashJoin { kind, left_keys, right_keys, filter, null_equal, build } => {
                op.push("kind", "hashJoin");
                op.push("join", join_name(*kind).unwrap_or("inner"));
                op.push("leftKeys", columns_value(left_keys));
                op.push("rightKeys", columns_value(right_keys));
                if let Some(filter) = filter {
                    op.push("filter", filter.to_value());
                }
                op.push("nullEqual", *null_equal);
                op.push(
                    "build",
                    match build {
                        BuildSide::Left => "left",
                        BuildSide::Right => "right",
                    },
                );
            }
        }
        stage.push("op", Value::Document(op));
        // Only with a chain: the specification of every other stage is unchanged.
        if !self.post.is_empty() {
            let post = self.post.iter().map(|step| Value::Document(step.to_document())).collect();
            stage.push("post", Value::Array(post));
        }
        stage.push("out", self.out.to_value());
        stage.push("batchRows", Value::Int64(i64::from(self.batch_rows)));
        stage.push("credit", Value::Int64(i64::try_from(self.credit).unwrap_or(i64::MAX)));
        let mut doc = Document::new();
        doc.push("v", Value::Int32(SPEC_VERSION));
        doc.push(STAGE, Value::Document(stage));
        doc
    }

    /// The specification as bytes of BSON.
    ///
    /// # Errors
    ///
    /// The document does not encode.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.to_document()
            .to_bytes()
            .map_err(|e| SqlError::Internal(format!("a keyed stage does not encode: {e}")))
    }

    /// Whether `bytes`, the spec of an `SqlFragment` frame, are a keyed stage's (else a leaf's, or nothing).
    pub fn is_stage(bytes: &[u8]) -> bool {
        RawDoc::from_bytes_with(bytes, Limits::default())
            .is_ok_and(|raw| Document::from(raw).get(STAGE).is_some())
    }

    /// The specification in `bytes`, which come from another node: whatever they hold, a specification or an error.
    ///
    /// # Errors
    ///
    /// Bytes that are not BSON, or a document that is not a keyed stage of this version.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let raw = RawDoc::from_bytes_with(bytes, Limits::default())
            .map_err(|e| SqlError::Plan(format!("a keyed stage specification is not BSON: {e}")))?;
        let doc = Document::from(raw);
        if int(&doc, "v")? != i64::from(SPEC_VERSION) {
            return Err(SqlError::Plan("a keyed stage specification of another version".into()));
        }
        let stage = document(get(&doc, STAGE)?, STAGE)?;
        let inputs = array(stage, "inputs")?
            .iter()
            .map(|value| {
                let item = document(value, "input")?;
                Ok(StageInput {
                    exchange: u32_of(item, "exchange")?,
                    first_sender: u32_of(item, "firstSender")?,
                    senders: u32_of(item, "senders")?,
                    leaf: FragmentSpec::from_document(document(get(item, "leaf")?, "leaf")?)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let op_doc = document(get(stage, "op")?, "op")?;
        let op = match string(op_doc, "kind")?.as_str() {
            "finalAggregate" => {
                let partial = inputs.first().and_then(|input| input.leaf.partial.as_ref());
                if inputs.len() != 1 || !matches!(partial, Some(PartialSpec::Aggregate { .. })) {
                    return Err(bad("input of a final aggregation"));
                }
                StageOp::FinalAggregate
            }
            "hashJoin" => {
                if inputs.len() != 2 {
                    return Err(bad("inputs of a join"));
                }
                let left_keys = columns_of(op_doc, "leftKeys")?;
                let right_keys = columns_of(op_doc, "rightKeys")?;
                if left_keys.is_empty() || left_keys.len() != right_keys.len() {
                    return Err(bad("keys of a join"));
                }
                StageOp::HashJoin {
                    kind: join_of(&string(op_doc, "join")?)?,
                    left_keys,
                    right_keys,
                    filter: op_doc
                        .get("filter")
                        .map(|value| ExprSpec::from_value(value, "filter"))
                        .transpose()?,
                    null_equal: boolean(op_doc, "nullEqual")?,
                    build: match string(op_doc, "build")?.as_str() {
                        "left" => BuildSide::Left,
                        "right" => BuildSide::Right,
                        _ => return Err(bad("build side")),
                    },
                }
            }
            _ => return Err(bad("kind of keyed stage")),
        };
        let post = match stage.get("post") {
            None => Vec::new(),
            Some(_) => array(stage, "post")?
                .iter()
                .map(|value| FragmentSpec::from_document(document(value, "post")?))
                .collect::<Result<Vec<_>>>()?,
        };
        // A chain follows a join only, and only its last step reduces, by an aggregation.
        let last = post.len().saturating_sub(1);
        let chained = post.iter().enumerate().all(|(index, step)| {
            step.scan.limit.is_none()
                && match &step.partial {
                    None => true,
                    Some(PartialSpec::Aggregate { .. }) => index == last,
                    Some(PartialSpec::TopK { .. }) => false,
                }
        });
        if !post.is_empty() && (!matches!(op, StageOp::HashJoin { .. }) || !chained) {
            return Err(bad("chain of a keyed stage"));
        }
        let batch_rows = u32_of(stage, "batchRows")?;
        if batch_rows == 0 || batch_rows > MAX_BATCH_ROWS {
            return Err(bad("batchRows"));
        }
        Ok(Self {
            partition: u32_of(stage, "partition")?,
            core: u32_of(stage, "core")?,
            inputs,
            op,
            post,
            out: OutSpec::from_value(get(stage, "out")?)?,
            batch_rows,
            credit: u64::try_from(int(stage, "credit")?).map_err(|_| bad("credit"))?,
        })
    }

    /// Every function the stage names: those of its inputs' leaves and of its join condition.
    pub fn functions(&self) -> Vec<&str> {
        let mut out: Vec<&str> =
            self.inputs.iter().flat_map(|input| input.leaf.functions()).collect();
        if let StageOp::HashJoin { filter: Some(filter), .. } = &self.op {
            filter.functions(&mut out);
        }
        out.extend(self.post.iter().flat_map(FragmentSpec::functions));
        out
    }

    /// Checks that the node knows every function the stage names; an unknown one refuses it with
    /// `CommandNotSupported`.
    ///
    /// # Errors
    ///
    /// `CommandNotSupported` naming the first unknown function.
    pub fn check_functions(&self, known: impl Fn(&str) -> bool) -> Result<()> {
        match self.functions().into_iter().find(|name| !known(name)) {
            Some(name) => Err(error::not_supported(format!(
                "the function {name} of a keyed stage is not known here"
            ))),
            None => Ok(()),
        }
    }
}

/// The names of `columns` of `schema`, when each names its column alone (a key travels by name).
fn key_names(schema: &Schema, columns: &[usize]) -> Option<Vec<String>> {
    columns
        .iter()
        .map(|&column| {
            let name = schema.fields().get(column)?.name().clone();
            (schema.index_of(&name).ok()? == column).then_some(name)
        })
        .collect()
}

/// `leaf` sends by the hash of its columns `names` instead of gathering.
fn keyed_out(leaf: &mut LeafCut, names: &[String]) {
    leaf.spec.out.kind = OutKind::Hash;
    leaf.spec.out.keys = names.iter().map(|name| ExprSpec::Column(name.clone())).collect();
}

/// The kind of exchange the fragment of `spec` reading a range on `here` (node, core) sends with: a local exchange
/// resolves to the place of `here` among the destinations `outputs`; when no partition runs there, to the hash of its
/// keys, or without keys to the first partition (any partition joins the rows of a broadcast build). Any other kind
/// stays.
pub fn resolve_local(spec: &FragmentSpec, outputs: &[(u32, u32)], here: (u32, u32)) -> OutKind {
    let OutKind::Local(_) = spec.out.kind else { return spec.out.kind.clone() };
    match outputs.iter().position(|&output| output == here) {
        Some(place) => OutKind::Local(u32::try_from(place).unwrap_or(0)),
        None if spec.out.keys.is_empty() => OutKind::Local(0),
        None => OutKind::Hash,
    }
}

/// `leaf` sends all its rows to every partition instead of by a hash.
fn broadcast_out(leaf: &mut LeafCut) {
    leaf.spec.out.kind = OutKind::Broadcast;
    leaf.spec.out.keys = Vec::new();
}

/// A leaf that carries a chain over its scan and nothing above it.
fn plain_leaf(plan: &PhysicalPlan, leaves: &dyn LeafFactory, batch_rows: u32) -> Option<LeafCut> {
    let leaf = leaf_cut(plan, leaves, batch_rows)?;
    (leaf.above.is_none() && leaf.spec.partial.is_none() && leaf.spec.scan.limit.is_none())
        .then_some(leaf)
}

/// The columns of a join's left side followed by its right side, when no name repeats (its condition travels by the
/// names of its columns).
fn joined_schema(left: &Schema, right: &Schema) -> Option<Schema> {
    let fields: Vec<FieldRef> =
        left.fields().iter().chain(right.fields().iter()).cloned().collect();
    let unique = fields.iter().map(|field| field.name()).collect::<BTreeSet<&String>>().len()
        == fields.len();
    unique.then(|| Schema::new(fields))
}

/// The keyed stage at `plan` with the leaves that feed it, when `plan` is an aggregation with groups over a leaf or a
/// hash join of two leaves, `leaves` gives it partitions, and fragments can carry all of it; `None` otherwise.
fn plain_keyed_cut(
    plan: &PhysicalPlan,
    leaves: &dyn LeafFactory,
    batch_rows: u32,
) -> Option<KeyedCut> {
    let (mut inputs, op, operator) = match &plan.op {
        OperatorSpec::Aggregate(aggregate)
            if aggregate.mode == AggregateMode::Single && !aggregate.group_by.is_empty() =>
        {
            let mut leaf = leaf_cut(plan, leaves, batch_rows)?;
            if !matches!(leaf.spec.partial, Some(PartialSpec::Aggregate { .. })) {
                return None;
            }
            // The keys of the groups are the first columns of the states the fragments send.
            let columns: Vec<usize> = (0..aggregate.group_by.len()).collect();
            let names = key_names(&leaf.schema, &columns)?;
            keyed_out(&mut leaf, &names);
            // The final half, which the partitions run instead of the coordinator.
            let last = leaf.above.take()?;
            (vec![leaf], StageOp::FinalAggregate, last)
        }
        OperatorSpec::HashJoin(join) if !join.null_aware && !join.left_keys.is_empty() => {
            join_name(join.kind)?;
            let (left_plan, right_plan) = (plan.inputs.first()?, plan.inputs.get(1)?);
            let mut left = plain_leaf(left_plan, leaves, batch_rows)?;
            let mut right = plain_leaf(right_plan, leaves, batch_rows)?;
            if join.left_keys.len() != join.right_keys.len() {
                return None;
            }
            for (&l, &r) in join.left_keys.iter().zip(&join.right_keys) {
                let same = left.schema.fields().get(l)?.data_type()
                    == right.schema.fields().get(r)?.data_type();
                if !same {
                    return None;
                }
            }
            let left_names = key_names(&left.schema, &join.left_keys)?;
            let right_names = key_names(&right.schema, &join.right_keys)?;
            let filter = match &join.filter {
                None => None,
                Some(filter) => {
                    let joined = joined_schema(&left.schema, &right.schema)?;
                    Some(spec_of(filter, &joined).ok()?)
                }
            };
            keyed_out(&mut left, &left_names);
            keyed_out(&mut right, &right_names);
            // A small build side goes whole to every partition (the original's collected build side); the probe side
            // is not repartitioned: each fragment sends its rows to the partition on its own core, which joins them
            // with the whole build side, so they never cross the network before the join. The probe keeps its keys
            // for a fragment whose core runs no partition.
            if join.broadcast {
                let (build, probe) = match join.build {
                    BuildSide::Left => (&mut left, &mut right),
                    BuildSide::Right => (&mut right, &mut left),
                };
                broadcast_out(build);
                probe.spec.out.kind = OutKind::Local(0);
            }
            let op = StageOp::HashJoin {
                kind: join.kind,
                left_keys: join.left_keys.clone(),
                right_keys: join.right_keys.clone(),
                filter,
                null_equal: join.null_equal,
                build: join.build,
            };
            (vec![left, right], op, plan.op.clone())
        }
        _ => return None,
    };
    let partitions = {
        let scans: Vec<&ScanSpec> = inputs.iter().map(|input| &input.scan).collect();
        leaves.partitions(&scans)
    };
    if partitions.is_empty() {
        return None;
    }
    for input in &mut inputs {
        input.spec.out.destinations.clone_from(&partitions);
    }
    let stage = StageSpec {
        partition: 0,
        core: 0,
        inputs: inputs
            .iter()
            .map(|input| StageInput {
                exchange: 0,
                first_sender: 0,
                senders: 0,
                leaf: input.spec.clone(),
            })
            .collect(),
        op,
        post: Vec::new(),
        out: OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: Vec::new() },
        batch_rows,
        credit: 0,
    };
    Some(KeyedCut {
        inputs,
        stage,
        partitions,
        schema: Rc::clone(&plan.schema),
        operator,
        above: None,
    })
}

/// Whether no two columns of `schema` share a name: an expression of a fragment names its columns.
fn unique_names(schema: &Schema) -> bool {
    schema.fields().iter().map(|field| field.name()).collect::<BTreeSet<&String>>().len()
        == schema.fields().len()
}

/// A step of a keyed stage's chain over the rows of `input`: the filters `filters` (all of them, as one conjunction),
/// then the projection `project`; `None` when a step cannot carry them (names that repeat, a type that cannot travel
/// by its name, an expression a fragment cannot name, a projection without columns).
fn post_step(
    input: &Schema,
    filters: &[&Rc<dyn PhysicalExpr>],
    project: Option<&[(Rc<dyn PhysicalExpr>, String)]>,
    batch_rows: u32,
) -> Option<FragmentSpec> {
    if !unique_names(input) {
        return None;
    }
    let types = input
        .fields()
        .iter()
        .map(|field| type_name(field.data_type()))
        .collect::<Result<Vec<_>>>()
        .ok()?;
    let filter = match conjunction_opt(filters.iter().map(|filter| Rc::clone(*filter))) {
        None => None,
        Some(predicate) => Some(spec_of(&predicate, input).ok()?),
    };
    let project = match project {
        None => Vec::new(),
        Some([]) => return None,
        Some(exprs) => exprs
            .iter()
            .map(|(expr, name)| Ok((name.clone(), spec_of(expr, input)?)))
            .collect::<Result<Vec<_>>>()
            .ok()?,
    };
    Some(FragmentSpec {
        statement: StatementSpec::default(),
        scan: FragmentScan {
            collection: String::new(),
            schema_version: 0,
            start: Vec::new(),
            end: Vec::new(),
            columns: input.fields().iter().map(|field| field.name().clone()).collect(),
            types,
            limit: None,
        },
        filter,
        project,
        partial: None,
        archive: false,
        out: OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: Vec::new() },
        batch_rows,
        client_batch_rows: None,
        statistics: false,
    })
}

/// The keyed stage of the hash join under the aggregation `plan` (with only filters and projections between them),
/// whose partitions also run those filters and projections and the partial half of the aggregation, as a leaf's
/// fragments run it over their scan: they send the states of their groups, not the rows of the join, and the
/// coordinator runs only the final half. The original runs the partial half in the partitions of its join and
/// repartitions only the states. `None` when the join is no keyed stage of two leaves or a step cannot travel.
fn aggregate_over_join(
    plan: &PhysicalPlan,
    leaves: &dyn LeafFactory,
    batch_rows: u32,
) -> Option<KeyedCut> {
    let OperatorSpec::Aggregate(aggregate) = &plan.op else { return None };
    if aggregate.mode != AggregateMode::Single {
        return None;
    }
    // The operators between, from the aggregation down to the join.
    let mut between: Vec<&PhysicalPlan> = Vec::new();
    let mut below = plan.inputs.first()?;
    while matches!(below.op, OperatorSpec::Filter { .. } | OperatorSpec::Projection { .. }) {
        between.push(below);
        below = below.inputs.first()?;
    }
    if !matches!(below.op, OperatorSpec::HashJoin(_)) {
        return None;
    }
    let mut cut = plain_keyed_cut(below, leaves, batch_rows)?;
    // From the join up: each step is the filters over the rows of the step below, then at most one projection.
    let mut post = Vec::new();
    let mut input = Rc::clone(&below.schema);
    let mut filters: Vec<&Rc<dyn PhysicalExpr>> = Vec::new();
    let mut project: Option<(&[(Rc<dyn PhysicalExpr>, String)], SchemaRef)> = None;
    for step in between.into_iter().rev() {
        if let Some((exprs, out)) = project.take() {
            post.push(post_step(&input, &filters, Some(exprs), batch_rows)?);
            filters.clear();
            input = out;
        }
        match &step.op {
            OperatorSpec::Filter { predicate } => filters.push(predicate),
            OperatorSpec::Projection { exprs } => {
                project = Some((exprs.as_slice(), Rc::clone(&step.schema)));
            }
            _ => return None,
        }
    }
    let mut last = post_step(&input, &filters, project.map(|(exprs, _)| exprs), batch_rows)?;
    if !unique_names(&aggregate.input_schema) {
        return None;
    }
    let (_, final_half) = split_aggregate(aggregate).ok()?;
    last.partial = Some(partial_spec(aggregate, &aggregate.input_schema).ok()?);
    post.push(last);
    cut.stage.post = post;
    cut.schema = Rc::clone(&final_half.input_schema);
    cut.above = Some(OperatorSpec::Aggregate(final_half));
    Some(cut)
}

/// The keyed stage at `plan` with the leaves that feed it, when `plan` is an aggregation with groups over a leaf, a
/// hash join of two leaves, or an aggregation over such a join with only filters and projections between them
/// (whose partitions run the partial half); `leaves` gives it partitions, and fragments and partitions can carry all
/// of it; `None` otherwise.
pub fn keyed_cut(
    plan: &PhysicalPlan,
    leaves: &dyn LeafFactory,
    batch_rows: u32,
) -> Option<KeyedCut> {
    plain_keyed_cut(plan, leaves, batch_rows)
        .or_else(|| aggregate_over_join(plan, leaves, batch_rows))
}

/// The schema of what `input` brings: what the fragments of its leaf send.
///
/// # Errors
///
/// A leaf whose expressions do not lower here.
pub fn input_schema(
    input: &StageInput,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<SchemaRef> {
    let empty = Node::leaf(Box::new(BatchSource::new(read_schema(&input.leaf)?, Vec::new())));
    Ok(fragment_operators(&input.leaf, empty, functions, config)?.1)
}

/// The final half of the aggregation whose partial half `leaf` runs.
fn final_aggregate(
    leaf: &FragmentSpec,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<HashAggregate> {
    let Some(PartialSpec::Aggregate { group_by, aggregates, .. }) = &leaf.partial else {
        return Err(bad("input of a final aggregation"));
    };
    // The rows the partial half reads: the leaf without its partial half and its limit.
    let mut chain = leaf.clone();
    chain.partial = None;
    chain.scan.limit = None;
    let empty = Node::leaf(Box::new(BatchSource::new(read_schema(&chain)?, Vec::new())));
    let rows = fragment_operators(&chain, empty, functions, config)?.1;
    let aggregation = aggregation_of(group_by, aggregates, &rows, functions, config)?;
    let (_, last) = split_aggregate(&aggregation)?;
    HashAggregate::try_new(last.mode, last.group_by, last.aggregates, last.input_schema)
}

/// The operator of one partition of `spec` over `inputs`, the batches its exchanges bring in the order of its inputs,
/// with the schema of what it gives; the functions of its expressions from `functions`, configured by `config`.
///
/// # Errors
///
/// Inputs that are not the stage's, an expression that does not lower here, or an operator that cannot be built.
pub fn stage_operators(
    spec: &StageSpec,
    inputs: Vec<Node>,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<(Node, SchemaRef)> {
    if inputs.len() != spec.inputs.len() {
        return Err(error::internal(format!(
            "a keyed stage of {} inputs got {}",
            spec.inputs.len(),
            inputs.len()
        )));
    }
    let op: Box<dyn Operator> = match &spec.op {
        StageOp::FinalAggregate if !spec.post.is_empty() => {
            return Err(bad("chain of a keyed stage"));
        }
        StageOp::FinalAggregate => {
            let leaf = &spec.inputs.first().ok_or_else(|| bad("input"))?.leaf;
            Box::new(final_aggregate(leaf, functions, config)?)
        }
        StageOp::HashJoin { kind, left_keys, right_keys, filter, null_equal, build } => {
            let (Some(left), Some(right)) = (spec.inputs.first(), spec.inputs.get(1)) else {
                return Err(bad("inputs of a join"));
            };
            let left = input_schema(left, functions, config)?;
            let right = input_schema(right, functions, config)?;
            // The key columns come from another node: each names a column of its side, and both sides of a key have
            // one type (the join indexes the columns by these numbers and compares their rows with one converter).
            for (&l, &r) in left_keys.iter().zip(right_keys) {
                let (Some(l), Some(r)) = (left.fields().get(l), right.fields().get(r)) else {
                    return Err(bad("key column of a join"));
                };
                if l.data_type() != r.data_type() {
                    return Err(bad("pair of keys of a join of one type"));
                }
            }
            let filter = match filter {
                None => None,
                Some(filter) => {
                    let joined = joined_schema(&left, &right)
                        .ok_or_else(|| bad("condition over columns whose names repeat"))?;
                    Some(physical_of(filter, &joined, functions, config)?)
                }
            };
            Box::new(
                HashJoin::try_new(
                    *kind,
                    left,
                    right,
                    left_keys.clone(),
                    right_keys.clone(),
                    *build,
                )?
                .with_filter(filter)
                .with_null_equal(*null_equal),
            )
        }
    };
    let mut schema = op.schema();
    let mut node = Node::new(op, inputs);
    // The chain over what the join gives, each step over the columns of the one below, as their names and types say.
    for step in &spec.post {
        let named = read_schema(step)?;
        let same = named.fields().len() == schema.fields().len()
            && named
                .fields()
                .iter()
                .zip(schema.fields())
                .all(|(a, b)| a.name() == b.name() && a.data_type() == b.data_type());
        if !same {
            return Err(bad("step of a keyed stage's chain over other columns"));
        }
        (node, schema) = chain_operators(step, node, schema, functions, config)?;
    }
    Ok((node, schema))
}
