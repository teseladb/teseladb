//! Keyed stages on the cores and nodes of the cluster (025 FR-039, FR-043, FR-046, FR-048, FR-049, T225): the final
//! half of an aggregation by its groups and the hash join, each spread over the partitions the cut gives it, so
//! neither runs whole at the coordinator.
//!
//! [`keyed_cut`] finds, at a node of a physical plan, a keyed stage and what feeds it. A stage's input is a leaf the
//! fragments of ranges read, or another keyed stage: an aggregation with groups over a leaf (its fragments run the
//! partial half, as [`crate::leaf`] cuts it, and send each group's states by the hash of its keys) or over a stage
//! (whose partitions run the partial half at the end of their chain), and a hash join of two inputs, each a leaf or
//! a stage. Each partition of the stage receives, from every sender of its inputs, the rows whose key hashes to it,
//! runs the stage's operator over them, then its chain (filters, projections, and at the end a partial aggregation
//! or a top-k), and sends what that gives on: by the hash of the keys the next stage needs, to the partition on its
//! own core when the next stage needs the keys its rows are already spread by (the original's reuse of a
//! partitioning that satisfies the next requirement), to every partition (a small build side), or to the
//! coordinator, which gathers and runs only the final merge: the final half of an aggregation without groups, the
//! top-k over the partitions' top-k, the final sort.
//!
//! Every stage of one cut runs on the same partitions (the cores that hold the ranges of all its leaves), so a stage
//! whose rows are already spread by the keys the next one needs sends them to the same place, which is its own core.
//!
//! A stage travels as a [`StageSpec`], as a leaf travels as a [`FragmentSpec`]: its operator by kind, its join keys
//! by column, its join condition as an expression, the specification of what feeds each input (the leaf's, or what
//! the sending stage's partitions give, as a fragment's step over their columns), from which the node that runs the
//! stage rebuilds the schema of what it receives and the aggregates of the final half (the same functions, arguments
//! and names the partial half was built with), and its chain. The spec rides in the `spec` bytes of an `SqlFragment`
//! frame; a document with the key `stage` is a stage, any other a leaf. A stage fed by another, with a chain, or
//! sending elsewhere than to the coordinator is of version [`CHAINED_SPEC_VERSION`], which a node of the build before
//! refuses: the coordinator cuts such stages only once every node of the cluster reads them
//! ([`LeafFactory::stage_chains`]).
//!
//! Columns travel by name: where the names of what a stage gives repeat (a join of two tables with an `_id` each),
//! each name met again takes `#` and its place ([`unique_names`]), on the node that cuts and on the node that runs
//! alike.
//!
//! The anti join of `NOT IN` (null aware) is spread too in a chained cut: its build side goes by the hash of its keys,
//! and its rows with a null key and the first row of every batch also to every partition
//! ([`OutKind::HashNullAware`]). Every partition then agrees with the others on whether the whole build side holds a
//! null key (then no row) and whether it holds a row at all (else every probe row, a null key included), without a
//! round trip through the coordinator; a build row copied to a partition other than its key's meets no probe row of
//! that key there, so the copies change no row.
//!
//! What stays at the coordinator (the cut does not match): an aggregation without groups over a leaf (one group:
//! nothing to spread), a null-aware anti join with a condition beside its keys or without chained stages, a cross
//! join, a join whose keys differ in type on its two sides (their hashes would differ), and any input a fragment or a
//! partition cannot carry whole.

use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_bson::{Document, Limits, RawDoc, Value};
use teseladb_columns::datatypes::{Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

use crate::aggregate::{AggregateMode, HashAggregate};
use crate::budget::Budget;
use crate::driver::Node;
use crate::error;
use crate::fragment::{
    ExprSpec, FragmentSpec, MAX_BATCH_ROWS, OrderSpec, OutKind, OutSpec, PartialSpec, SPEC_VERSION,
    ScanSpec as FragmentScan, StatementSpec, array, bad, boolean, document, get, int, string,
};
use crate::fragment_expr::{NodeFunctions, physical_of, spec_of};
use crate::fragment_plan::{
    aggregation_of, chain_operators, fragment_operators, read_schema, type_name,
};
use crate::join::{BoundsSink, BuildSide, HashJoin, JoinType};
use crate::leaf::{LeafCut, LeafFactory, leaf_cut, partial_spec};
use crate::operator::{InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::{Column, with_new_schema};
use crate::physical_planner::{AggregateSpec, HashJoinSpec, OperatorSpec, PhysicalPlan, ScanSpec};
use crate::source::BatchSource;
use crate::stage::split_aggregate;

/// The key of the document of a keyed stage.
const STAGE: &str = "stage";

/// The version of the specification of a stage fed by another stage, with a chain, or sending elsewhere than to the
/// coordinator. Every other stage keeps [`SPEC_VERSION`], byte for byte as before.
pub const CHAINED_SPEC_VERSION: i32 = 2;

/// What a keyed stage runs over what it receives.
#[derive(Debug, Clone, PartialEq)]
pub enum StageOp {
    /// The final half of the aggregation whose partial half its one input's sender runs.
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
        /// Whether it is the anti join of `NOT IN`: no row when the build side has a null key, no probe row with a
        /// null key unless the build side is empty. Its build side (the right) comes by
        /// [`OutKind::HashNullAware`], so every partition knows both facts of the whole build side.
        null_aware: bool,
    },
}

/// What feeds an input of a keyed stage.
#[derive(Debug, Clone, PartialEq)]
pub enum StageSource {
    /// The fragments of a leaf: their specification (the scan's stretch is any range's).
    Leaf(FragmentSpec),
    /// The partitions of another keyed stage: what they give, as a fragment's step over their columns (its `scan`
    /// names the columns and types below the step): the last step of their chain, or, without a chain, a step that
    /// passes the columns their operator gives.
    Stage(FragmentSpec),
}

impl StageSource {
    /// The specification whose operators, over the columns it names, give what the input brings.
    pub fn spec(&self) -> &FragmentSpec {
        match self {
            Self::Leaf(spec) | Self::Stage(spec) => spec,
        }
    }

    /// The specification, to fill what the statement gives it.
    pub fn spec_mut(&mut self) -> &mut FragmentSpec {
        match self {
            Self::Leaf(spec) | Self::Stage(spec) => spec,
        }
    }

    /// The leaf's specification, when a leaf feeds the input.
    pub fn leaf(&self) -> Option<&FragmentSpec> {
        match self {
            Self::Leaf(spec) => Some(spec),
            Self::Stage(_) => None,
        }
    }
}

/// An input of a keyed stage: the exchange that brings it and what its senders send.
#[derive(Debug, Clone, PartialEq)]
pub struct StageInput {
    /// The exchange.
    pub exchange: u32,
    /// The number of its first sender: its senders are `first_sender..first_sender + senders`.
    pub first_sender: u32,
    /// Its senders: the fragments of the leaf, or the partitions of the stage, that feed it.
    pub senders: u32,
    /// What feeds it.
    pub source: StageSource,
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
    /// What it runs over what its operator gives before it sends, step by step: each step a fragment's filter and
    /// projection over the columns of the step below (its `scan` names their columns and types), the last one
    /// possibly with the partial half of an aggregation (whose final half the next stage or the coordinator runs) or
    /// a top-k (whose merge the coordinator runs). Empty when it sends what its operator gives.
    pub post: Vec<FragmentSpec>,
    /// Where it sends what it gives: the exchange that gathers to the coordinator, or the exchange of an input of
    /// the next stage (by the hash of its keys, to the partition on its own core, or to every partition).
    pub out: OutSpec,
    /// The rows of a batch.
    pub batch_rows: u32,
    /// The bytes of credit each sender of its inputs starts with (`sqlExchangeCreditBytes` of the coordinator, which
    /// grants that first credit when it opens each sender).
    pub credit: u64,
}

/// What feeds an input of a keyed stage, as the coordinator opens it.
#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "a cut is built once per statement and most inputs are leaves; boxing the leaf adds an allocation to the common case"
)]
pub enum KeyedInput {
    /// The fragments of a leaf.
    Leaf(LeafCut),
    /// The partitions of another keyed stage, with what feeds them.
    Stage(Box<KeyedCut>),
}

/// A keyed stage of a plan with what feeds it.
#[derive(Debug, Clone)]
pub struct KeyedCut {
    /// What feeds it, each sending to the stage's partitions as its specification says: one input for a final
    /// aggregation, the left side then the right side for a join.
    pub inputs: Vec<KeyedInput>,
    /// What each partition runs; the opener fills each input's exchange and senders, the partition, its core, where
    /// it sends and the statement of its inputs.
    pub stage: StageSpec,
    /// The partitions, as (node, core): every stage of a cut runs on the same ones.
    pub partitions: Vec<(u32, u32)>,
    /// The schema of what each partition sends.
    pub schema: SchemaRef,
    /// What each partition runs, as the plan's operator: the final half of the aggregation, or the join. `EXPLAIN`
    /// shows it as the stage's one operator, and a partition's counters are its (FR-039).
    pub operator: OperatorSpec,
    /// What the coordinator runs over what the partitions send, if anything: the final half of the aggregation whose
    /// partial half ends their chain, or the sort with a limit whose top-k ends it ([`StageSpec::post`]).
    pub above: Option<OperatorSpec>,
}

impl KeyedCut {
    /// The scans of every leaf that feeds it, directly or through the stages that feed it, depth first.
    pub fn scans(&self) -> Vec<&ScanSpec> {
        let mut out = Vec::new();
        for input in &self.inputs {
            match input {
                KeyedInput::Leaf(leaf) => out.push(&leaf.scan),
                KeyedInput::Stage(stage) => out.extend(stage.scans()),
            }
        }
        out
    }

    /// The same stages on `partitions`: every stage of the cut runs on them and every sender sends to them (the
    /// coordinator opens a cut again on other partitions when a node that ran some fell, FR-055). The number of
    /// partitions may change: every sender hashes over the destinations it is given.
    pub fn on_partitions(&self, partitions: &[(u32, u32)]) -> KeyedCut {
        let mut cut = self.clone();
        cut.partitions = partitions.to_vec();
        for (index, input) in cut.inputs.iter_mut().enumerate() {
            match input {
                KeyedInput::Leaf(leaf) => {
                    leaf.spec.out.destinations = partitions.to_vec();
                    if let Some(item) = cut.stage.inputs.get_mut(index) {
                        item.source = StageSource::Leaf(leaf.spec.clone());
                    }
                }
                KeyedInput::Stage(stage) => {
                    let mut moved = stage.on_partitions(partitions);
                    moved.stage.out.destinations = partitions.to_vec();
                    **stage = moved;
                }
            }
        }
        cut
    }

    /// Every stage of the cut, those that feed it first (depth first, in the order of their inputs), itself last.
    pub fn stages(&self) -> Vec<&KeyedCut> {
        let mut out = Vec::new();
        for input in &self.inputs {
            if let KeyedInput::Stage(stage) = input {
                out.extend(stage.stages());
            }
        }
        out.push(self);
        out
    }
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

/// Whether a chain is one: no step with a limit, and only the last one reduces.
fn chain_is_one(post: &[FragmentSpec]) -> bool {
    let last = post.len().saturating_sub(1);
    post.iter()
        .enumerate()
        .all(|(index, step)| step.scan.limit.is_none() && (step.partial.is_none() || index == last))
}

impl StageSpec {
    /// What the functions of the stage see of the statement: its first input's.
    pub fn statement(&self) -> StatementSpec {
        self.inputs.first().map(|input| input.source.spec().statement.clone()).unwrap_or_default()
    }

    /// Gives every input what the functions see of the statement (FR-040) and the client's rows per batch (FR-029).
    pub fn set_statement(&mut self, statement: &StatementSpec, client_batch_rows: Option<u32>) {
        for input in &mut self.inputs {
            let spec = input.source.spec_mut();
            spec.statement = statement.clone();
            spec.client_batch_rows = client_batch_rows;
        }
    }

    /// Whether it is fed by another stage, has a chain, or sends elsewhere than to the coordinator: a stage of
    /// [`CHAINED_SPEC_VERSION`].
    pub fn chained(&self) -> bool {
        !self.post.is_empty()
            || self.out.kind != OutKind::Gather
            || self.inputs.iter().any(|input| matches!(input.source, StageSource::Stage(_)))
            || matches!(self.op, StageOp::HashJoin { null_aware: true, .. })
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
                match &input.source {
                    StageSource::Leaf(leaf) => {
                        item.push("leaf", Value::Document(leaf.to_document()))
                    }
                    StageSource::Stage(step) => {
                        item.push("stage", Value::Document(step.to_document()));
                    }
                }
                Value::Document(item)
            })
            .collect();
        stage.push("inputs", Value::Array(inputs));
        let mut op = Document::new();
        match &self.op {
            StageOp::FinalAggregate => op.push("kind", "finalAggregate"),
            StageOp::HashJoin {
                kind,
                left_keys,
                right_keys,
                filter,
                null_equal,
                build,
                null_aware,
            } => {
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
                // Only for `NOT IN`: every other join's specification is unchanged.
                if *null_aware {
                    op.push("nullAware", true);
                }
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
        let version = if self.chained() { CHAINED_SPEC_VERSION } else { SPEC_VERSION };
        doc.push("v", Value::Int32(version));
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
    /// Bytes that are not BSON, or a document that is not a keyed stage of a version this node reads.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let raw = RawDoc::from_bytes_with(bytes, Limits::default())
            .map_err(|e| SqlError::Plan(format!("a keyed stage specification is not BSON: {e}")))?;
        let doc = Document::from(raw);
        let version = int(&doc, "v")?;
        if version != i64::from(SPEC_VERSION) && version != i64::from(CHAINED_SPEC_VERSION) {
            return Err(SqlError::Plan("a keyed stage specification of another version".into()));
        }
        let stage = document(get(&doc, STAGE)?, STAGE)?;
        let inputs = array(stage, "inputs")?
            .iter()
            .map(|value| {
                let item = document(value, "input")?;
                let source = match item.get("stage") {
                    Some(step) => {
                        StageSource::Stage(FragmentSpec::from_document(document(step, "stage")?)?)
                    }
                    None => StageSource::Leaf(FragmentSpec::from_document(document(
                        get(item, "leaf")?,
                        "leaf",
                    )?)?),
                };
                Ok(StageInput {
                    exchange: u32_of(item, "exchange")?,
                    first_sender: u32_of(item, "firstSender")?,
                    senders: u32_of(item, "senders")?,
                    source,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let op_doc = document(get(stage, "op")?, "op")?;
        let op = match string(op_doc, "kind")?.as_str() {
            "finalAggregate" => {
                let partial = inputs.first().and_then(|input| input.source.spec().partial.as_ref());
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
                let kind = join_of(&string(op_doc, "join")?)?;
                let build = match string(op_doc, "build")?.as_str() {
                    "left" => BuildSide::Left,
                    "right" => BuildSide::Right,
                    _ => return Err(bad("build side")),
                };
                let null_aware = match op_doc.get("nullAware") {
                    None => false,
                    Some(_) => boolean(op_doc, "nullAware")?,
                };
                // `NOT IN` is an anti join that builds its right side, as the coordinator plans it.
                if null_aware
                    && !(matches!(kind, JoinType::Anti) && matches!(build, BuildSide::Right))
                {
                    return Err(bad("a null-aware join that is not an anti join building right"));
                }
                StageOp::HashJoin {
                    kind,
                    left_keys,
                    right_keys,
                    filter: op_doc
                        .get("filter")
                        .map(|value| ExprSpec::from_value(value, "filter"))
                        .transpose()?,
                    null_equal: boolean(op_doc, "nullEqual")?,
                    build,
                    null_aware,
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
        if !chain_is_one(&post) {
            return Err(bad("chain of a keyed stage"));
        }
        let batch_rows = u32_of(stage, "batchRows")?;
        if batch_rows == 0 || batch_rows > MAX_BATCH_ROWS {
            return Err(bad("batchRows"));
        }
        let spec = Self {
            partition: u32_of(stage, "partition")?,
            core: u32_of(stage, "core")?,
            inputs,
            op,
            post,
            out: OutSpec::from_value(get(stage, "out")?)?,
            batch_rows,
            credit: u64::try_from(int(stage, "credit")?).map_err(|_| bad("credit"))?,
        };
        // What only the chained version carries never comes under the first one.
        if version == i64::from(SPEC_VERSION) && spec.chained() {
            return Err(bad("a keyed stage of version 1 with a chain"));
        }
        Ok(spec)
    }

    /// Every function the stage names: those of what feeds its inputs, of its join condition and of its chain.
    pub fn functions(&self) -> Vec<&str> {
        let mut out: Vec<&str> =
            self.inputs.iter().flat_map(|input| input.source.spec().functions()).collect();
        if let StageOp::HashJoin { filter: Some(filter), .. } = &self.op {
            filter.functions(&mut out);
        }
        out.extend(self.post.iter().flat_map(FragmentSpec::functions));
        for key in &self.out.keys {
            key.functions(&mut out);
        }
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

/// `names`, each unique: a name met again takes `#` and its place (`a`, `a#3`), and `#` again while it is taken.
fn unique(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    names
        .enumerate()
        .map(|(place, name)| {
            if seen.insert(name.clone()) {
                return name;
            }
            let mut other = format!("{name}#{place}");
            while !seen.insert(other.clone()) {
                other.push('#');
            }
            other
        })
        .collect()
}

/// The names of the columns of `schema`, each unique: those a stage's partitions give them by, on the node that cuts
/// and on the node that runs alike.
pub fn unique_names(schema: &Schema) -> Vec<String> {
    unique(schema.fields().iter().map(|field| field.name().clone()))
}

/// Whether no two columns of `schema` share a name.
fn names_unique(schema: &Schema) -> bool {
    schema.fields().iter().map(|field| field.name()).collect::<BTreeSet<&String>>().len()
        == schema.fields().len()
}

/// `fields` with `names`, their types and nullability kept.
fn named<'a>(fields: impl Iterator<Item = &'a FieldRef>, names: &[String]) -> SchemaRef {
    Rc::new(Schema::new(
        fields
            .zip(names)
            .map(|(field, name)| Field::new(name, field.data_type().clone(), field.is_nullable()))
            .collect::<Vec<_>>(),
    ))
}

/// The column `expr` is, when it is a column alone.
fn column_index(expr: &Rc<dyn PhysicalExpr>) -> Option<usize> {
    expr.downcast_ref::<Column>().map(Column::index)
}

/// `expr` as it travels over the columns of `schema` named `names` (by their place, whatever names they had).
fn travelling(expr: &Rc<dyn PhysicalExpr>, schema: &SchemaRef) -> Option<ExprSpec> {
    let renamed = with_new_schema(Rc::clone(expr), schema).ok()?;
    spec_of(&renamed, schema).ok()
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

/// The kind of exchange partition `partition` of a stage sending with `out` sends with: a local exchange goes to the
/// partition of the same place of the next stage, which runs on the same core (every stage of a cut runs on the same
/// partitions). Any other kind stays.
pub fn resolve_stage_local(out: &OutSpec, partition: u32) -> OutKind {
    match out.kind {
        OutKind::Local(_) => OutKind::Local(partition),
        ref other => other.clone(),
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
/// names of its columns): the strict form a stage of the first version takes.
fn joined_schema(left: &Schema, right: &Schema) -> Option<Schema> {
    let fields: Vec<FieldRef> =
        left.fields().iter().chain(right.fields().iter()).cloned().collect();
    let unique = fields.iter().map(|field| field.name()).collect::<BTreeSet<&String>>().len()
        == fields.len();
    unique.then(|| Schema::new(fields))
}

/// The columns of a join's left side followed by its right side, each name unique ([`unique`]): what a join
/// condition is named over.
fn joined_named(left: &Schema, right: &Schema) -> SchemaRef {
    let names =
        unique(left.fields().iter().chain(right.fields().iter()).map(|field| field.name().clone()));
    named(left.fields().iter().chain(right.fields().iter()), &names)
}

/// An empty spec of the stage's out: to the coordinator.
fn gather_out() -> OutSpec {
    OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: Vec::new() }
}

/// The keyed stage at `plan` with the leaves that feed it, when `plan` is an aggregation with groups over a leaf or a
/// hash join of two leaves, `leaves` gives it partitions, and fragments can carry all of it; `None` otherwise. The
/// only stages a cluster whose nodes do not all read chained stages runs.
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
                // The cut of the build before never spreads `NOT IN`.
                null_aware: false,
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
                source: StageSource::Leaf(input.spec.clone()),
            })
            .collect(),
        op,
        post: Vec::new(),
        out: gather_out(),
        batch_rows,
        credit: 0,
    };
    Some(KeyedCut {
        inputs: inputs.into_iter().map(KeyedInput::Leaf).collect(),
        stage,
        partitions,
        schema: Rc::clone(&plan.schema),
        operator,
        above: None,
    })
}

/// A projection of a stage's chain: its expressions with their names, and the names of its columns.
type PostProjection<'a> = (&'a [(Rc<dyn PhysicalExpr>, String)], &'a [String]);

/// A step of a keyed stage's chain over the rows of `input`, whose columns travel as `names`: the filter `filter`,
/// the projection `project` with the names of its columns, the reduction `partial`; `None` when a step cannot carry
/// them (a type that cannot travel by its name, an expression a fragment cannot name, a projection without columns).
fn post_step(
    input: &Schema,
    names: &[String],
    filter: Option<&Rc<dyn PhysicalExpr>>,
    project: Option<PostProjection<'_>>,
    partial: Option<PartialSpec>,
    batch_rows: u32,
) -> Option<FragmentSpec> {
    let types = input
        .fields()
        .iter()
        .map(|field| type_name(field.data_type()))
        .collect::<Result<Vec<_>>>()
        .ok()?;
    let renamed = named(input.fields().iter(), names);
    let filter = match filter {
        None => None,
        Some(predicate) => Some(travelling(predicate, &renamed)?),
    };
    let project = match project {
        None => Vec::new(),
        Some(([], _)) => return None,
        Some((exprs, out)) => exprs
            .iter()
            .zip(out)
            .map(|((expr, _), name)| Some((name.clone(), travelling(expr, &renamed)?)))
            .collect::<Option<Vec<_>>>()?,
    };
    Some(FragmentSpec {
        statement: StatementSpec::default(),
        scan: FragmentScan {
            collection: String::new(),
            schema_version: 0,
            start: Vec::new(),
            end: Vec::new(),
            columns: names.to_vec(),
            types,
            limit: None,
        },
        filter,
        project,
        partial,
        archive: false,
        out: gather_out(),
        batch_rows,
        client_batch_rows: None,
        statistics: false,
    })
}

/// A keyed stage while the cut builds it, from its operator up its chain.
struct Building {
    cut: KeyedCut,
    /// The names its partitions give the columns of `cut.schema` (what they send now), each unique.
    names: Vec<String>,
    /// The columns of `cut.schema` by whose hash its rows are spread over the partitions, when they are.
    keys: Option<Vec<usize>>,
    batch_rows: u32,
}

impl Building {
    /// The stage of `op` over `inputs`, fed as `sources` say, in the place of `plan`, its rows spread by `keys`.
    fn new(
        (inputs, sources): (Vec<KeyedInput>, Vec<StageSource>),
        (op, operator): (StageOp, OperatorSpec),
        plan: &PhysicalPlan,
        keys: Option<Vec<usize>>,
        batch_rows: u32,
    ) -> Self {
        let stage = StageSpec {
            partition: 0,
            core: 0,
            inputs: sources
                .into_iter()
                .map(|source| StageInput { exchange: 0, first_sender: 0, senders: 0, source })
                .collect(),
            op,
            post: Vec::new(),
            out: gather_out(),
            batch_rows,
            credit: 0,
        };
        Self {
            cut: KeyedCut {
                inputs,
                stage,
                partitions: Vec::new(),
                schema: Rc::clone(&plan.schema),
                operator,
                above: None,
            },
            names: unique_names(&plan.schema),
            keys,
            batch_rows,
        }
    }

    fn push(&mut self, step: FragmentSpec, schema: SchemaRef, names: Vec<String>) {
        self.cut.stage.post.push(step);
        self.cut.schema = schema;
        self.names = names;
    }

    /// Whether its chain ends with a reduction: nothing more goes after it.
    fn reduced(&self) -> bool {
        self.cut.stage.post.last().is_some_and(|step| step.partial.is_some())
    }

    /// Its partitions also run the filter `predicate`, which gives `schema`.
    fn filter(&mut self, predicate: &Rc<dyn PhysicalExpr>, schema: &SchemaRef) -> Option<()> {
        if self.reduced() {
            return None;
        }
        let step =
            post_step(&self.cut.schema, &self.names, Some(predicate), None, None, self.batch_rows)?;
        // A filter keeps the columns, their names and how its rows are spread.
        let names = self.names.clone();
        self.push(step, Rc::clone(schema), names);
        Some(())
    }

    /// Its partitions also run the projection `exprs`, which gives `schema`.
    fn project(
        &mut self,
        exprs: &[(Rc<dyn PhysicalExpr>, String)],
        schema: &SchemaRef,
    ) -> Option<()> {
        if self.reduced() {
            return None;
        }
        let out = unique_names(schema);
        let step = post_step(
            &self.cut.schema,
            &self.names,
            None,
            Some((exprs, out.as_slice())),
            None,
            self.batch_rows,
        )?;
        // The rows stay spread by a key the projection passes as it is, under its new place.
        self.keys = self.keys.take().and_then(|keys| {
            keys.iter()
                .map(|&key| exprs.iter().position(|(expr, _)| column_index(expr) == Some(key)))
                .collect()
        });
        self.push(step, Rc::clone(schema), out);
        Some(())
    }

    /// Its partitions also run the partial half of `aggregate`, whose states are `states`.
    fn partial_aggregate(&mut self, aggregate: &AggregateSpec, states: &SchemaRef) -> Option<()> {
        // The aggregates name their columns as the plan does: those names must name them alone.
        if self.reduced() || !names_unique(&aggregate.input_schema) || !names_unique(states) {
            return None;
        }
        let same = aggregate.input_schema.fields().len() == self.names.len()
            && aggregate.input_schema.fields().iter().zip(&self.names).all(|(f, n)| f.name() == n);
        if !same {
            return None;
        }
        let partial = partial_spec(aggregate, &aggregate.input_schema).ok()?;
        let step =
            post_step(&self.cut.schema, &self.names, None, None, Some(partial), self.batch_rows)?;
        // The rows stay spread by a key that is a group: the groups come first in the states.
        self.keys = self.keys.take().and_then(|keys| {
            keys.iter()
                .map(|&key| {
                    aggregate.group_by.iter().position(|(expr, _)| column_index(expr) == Some(key))
                })
                .collect()
        });
        let names = states.fields().iter().map(|field| field.name().clone()).collect();
        self.push(step, Rc::clone(states), names);
        Some(())
    }

    /// Its partitions also keep only the first `fetch` rows by `exprs`; the coordinator merges them.
    fn top_k(&mut self, exprs: &[PhysicalSortExpr], fetch: usize) -> Option<()> {
        if self.reduced() {
            return None;
        }
        let renamed = named(self.cut.schema.fields().iter(), &self.names);
        let order = exprs
            .iter()
            .map(|sort| {
                Some(OrderSpec {
                    expr: travelling(&sort.expr, &renamed)?,
                    descending: sort.options.descending,
                    nulls_first: sort.options.nulls_first,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let limit = i64::try_from(fetch).ok()?;
        let partial = PartialSpec::TopK { order, limit };
        let step =
            post_step(&self.cut.schema, &self.names, None, None, Some(partial), self.batch_rows)?;
        // A top-k keeps the columns and their names.
        let (schema, names) = (Rc::clone(&self.cut.schema), self.names.clone());
        self.push(step, schema, names);
        Some(())
    }

    /// Its partitions send with `kind`, by the hash of `columns` when it is a hash.
    fn send(&mut self, kind: OutKind, columns: &[usize]) -> Option<()> {
        let keys = match kind {
            OutKind::Hash | OutKind::HashNullAware => columns
                .iter()
                .map(|&column| Some(ExprSpec::Column(self.names.get(column)?.clone())))
                .collect::<Option<Vec<_>>>()?,
            _ => Vec::new(),
        };
        self.cut.stage.out.kind = kind;
        self.cut.stage.out.keys = keys;
        Some(())
    }

    /// What the next stage's input reads of what its partitions give.
    fn source(&self) -> Option<FragmentSpec> {
        match self.cut.stage.post.last() {
            Some(step) => Some(step.clone()),
            None => post_step(&self.cut.schema, &self.names, None, None, None, self.batch_rows),
        }
    }
}

/// A part of a plan whose rows are spread: the fragments of a leaf, or the partitions of a keyed stage.
enum Part {
    Leaf(LeafCut),
    Stage(Building),
}

impl Part {
    /// The columns its rows are spread by over the partitions, when they are.
    fn keys(&self) -> Option<&[usize]> {
        match self {
            Self::Leaf(_) => None,
            Self::Stage(stage) => stage.keys.as_deref().filter(|keys| !keys.is_empty()),
        }
    }

    /// It sends by the hash of `columns`.
    fn hash(&mut self, columns: &[usize]) -> Option<()> {
        match self {
            Self::Leaf(leaf) => {
                let names = key_names(&leaf.schema, columns)?;
                keyed_out(leaf, &names);
                Some(())
            }
            Self::Stage(stage) => stage.send(OutKind::Hash, columns),
        }
    }

    /// It sends by the hash of `columns`, its rows with a null key and the first row of each batch to every
    /// partition: the build side of `NOT IN` spread by key.
    fn hash_null_aware(&mut self, columns: &[usize]) -> Option<()> {
        match self {
            Self::Leaf(leaf) => {
                let names = key_names(&leaf.schema, columns)?;
                keyed_out(leaf, &names);
                leaf.spec.out.kind = OutKind::HashNullAware;
                Some(())
            }
            Self::Stage(stage) => stage.send(OutKind::HashNullAware, columns),
        }
    }

    /// It sends every row to every partition.
    fn broadcast(&mut self) -> Option<()> {
        match self {
            Self::Leaf(leaf) => {
                broadcast_out(leaf);
                Some(())
            }
            Self::Stage(stage) => stage.send(OutKind::Broadcast, &[]),
        }
    }

    /// It sends each row to the partition on its own core: a leaf's fragment whose core runs no partition by the hash
    /// of `columns`. The columns its rows stay spread by, when they are.
    fn local(&mut self, columns: &[usize]) -> Option<Option<Vec<usize>>> {
        match self {
            Self::Leaf(leaf) => {
                let names = key_names(&leaf.schema, columns)?;
                keyed_out(leaf, &names);
                leaf.spec.out.kind = OutKind::Local(0);
                Some(None)
            }
            Self::Stage(stage) => {
                stage.send(OutKind::Local(0), &[])?;
                Some(stage.keys.clone())
            }
        }
    }

    /// The names of the columns the receiving stage reads.
    fn names(&self) -> Vec<String> {
        match self {
            Self::Leaf(leaf) => leaf.schema.fields().iter().map(|f| f.name().clone()).collect(),
            Self::Stage(stage) => stage.names.clone(),
        }
    }

    /// What the receiving stage's input reads, and what the opener opens.
    fn into_input(self) -> Option<(KeyedInput, StageSource)> {
        Some(match self {
            Self::Leaf(leaf) => {
                let source = StageSource::Leaf(leaf.spec.clone());
                (KeyedInput::Leaf(leaf), source)
            }
            Self::Stage(stage) => {
                let source = StageSource::Stage(stage.source()?);
                (KeyedInput::Stage(Box::new(stage.cut)), source)
            }
        })
    }
}

/// `plan` spread: a leaf, or a keyed stage.
fn part(plan: &PhysicalPlan, leaves: &dyn LeafFactory, batch_rows: u32) -> Option<Part> {
    if let Some(leaf) = plain_leaf(plan, leaves, batch_rows) {
        return Some(Part::Leaf(leaf));
    }
    stage_of(plan, leaves, batch_rows).map(Part::Stage)
}

/// The keyed stage that gives the rows of `plan`, with its chain: an aggregation with groups, a hash join, or a filter
/// or projection over one.
fn stage_of(plan: &PhysicalPlan, leaves: &dyn LeafFactory, batch_rows: u32) -> Option<Building> {
    match &plan.op {
        OperatorSpec::Filter { predicate } => {
            let mut below = stage_of(plan.inputs.first()?, leaves, batch_rows)?;
            below.filter(predicate, &plan.schema)?;
            Some(below)
        }
        OperatorSpec::Projection { exprs } => {
            let mut below = stage_of(plan.inputs.first()?, leaves, batch_rows)?;
            below.project(exprs, &plan.schema)?;
            Some(below)
        }
        OperatorSpec::Aggregate(aggregate)
            if aggregate.mode == AggregateMode::Single && !aggregate.group_by.is_empty() =>
        {
            aggregate_stage(plan, aggregate, leaves, batch_rows)
        }
        OperatorSpec::HashJoin(join) if spreads_join(join) => {
            join_stage(plan, join, leaves, batch_rows)
        }
        _ => None,
    }
}

/// Whether a chained cut spreads the hash join `join` by key: one with keys, and, for `NOT IN` (a null-aware anti
/// join), one that builds its right side without a condition beside the keys and without a broadcast build side.
fn spreads_join(join: &HashJoinSpec) -> bool {
    !join.left_keys.is_empty()
        && (!join.null_aware
            || (matches!(join.kind, JoinType::Anti)
                && matches!(join.build, BuildSide::Right)
                && join.filter.is_none()
                && !join.broadcast))
}

/// The final half of the aggregation with groups `plan`: over a leaf whose fragments run the partial half, or over a
/// stage whose partitions run it at the end of their chain and send the states by the hash of the groups, or to the
/// partition on their own core when their rows are already spread by groups.
fn aggregate_stage(
    plan: &PhysicalPlan,
    aggregate: &AggregateSpec,
    leaves: &dyn LeafFactory,
    batch_rows: u32,
) -> Option<Building> {
    let groups: Vec<usize> = (0..aggregate.group_by.len()).collect();
    if let Some(mut leaf) = leaf_cut(plan, leaves, batch_rows) {
        if !matches!(leaf.spec.partial, Some(PartialSpec::Aggregate { .. })) {
            return None;
        }
        let names = key_names(&leaf.schema, &groups)?;
        keyed_out(&mut leaf, &names);
        let last = leaf.above.take()?;
        let source = StageSource::Leaf(leaf.spec.clone());
        return Some(Building::new(
            (vec![KeyedInput::Leaf(leaf)], vec![source]),
            (StageOp::FinalAggregate, last),
            plan,
            Some(groups),
            batch_rows,
        ));
    }
    let mut below = stage_of(plan.inputs.first()?, leaves, batch_rows)?;
    let (_, last) = split_aggregate(aggregate).ok()?;
    below.partial_aggregate(aggregate, &last.input_schema)?;
    // The groups of rows already spread by some of their keys are whole in one partition: no exchange by hash.
    let keys = match below.keys.clone().filter(|keys| !keys.is_empty()) {
        Some(keys) => {
            below.send(OutKind::Local(0), &[])?;
            keys
        }
        None => {
            below.send(OutKind::Hash, &groups)?;
            groups
        }
    };
    let (input, source) = Part::Stage(below).into_input()?;
    Some(Building::new(
        (vec![input], vec![source]),
        (StageOp::FinalAggregate, OperatorSpec::Aggregate(last)),
        plan,
        Some(keys),
        batch_rows,
    ))
}

/// The places among `keys` of the columns `spread` (each a key), when every one is.
fn places(spread: &[usize], keys: &[usize]) -> Option<Vec<usize>> {
    spread.iter().map(|column| keys.iter().position(|key| key == column)).collect()
}

/// The hash join `plan` over two inputs, each a leaf or a stage: a small build side goes whole to every partition and
/// the probe side stays where it is; else each side goes by the hash of its keys, except a stage whose rows are
/// already spread by some of them, which sends to the partition on its own core while the other side hashes the
/// keys in the same places.
fn join_stage(
    plan: &PhysicalPlan,
    join: &HashJoinSpec,
    leaves: &dyn LeafFactory,
    batch_rows: u32,
) -> Option<Building> {
    join_name(join.kind)?;
    let (left_plan, right_plan) = (plan.inputs.first()?, plan.inputs.get(1)?);
    if join.left_keys.len() != join.right_keys.len() {
        return None;
    }
    for (&l, &r) in join.left_keys.iter().zip(&join.right_keys) {
        let same = left_plan.schema.fields().get(l)?.data_type()
            == right_plan.schema.fields().get(r)?.data_type();
        if !same {
            return None;
        }
    }
    let mut left = part(left_plan, leaves, batch_rows)?;
    let mut right = part(right_plan, leaves, batch_rows)?;
    let left_width = left_plan.schema.fields().len();
    let keys = if join.broadcast {
        let (build, probe, probe_keys, offset) = match join.build {
            BuildSide::Left => (&mut left, &mut right, &join.right_keys, left_width),
            BuildSide::Right => (&mut right, &mut left, &join.left_keys, 0),
        };
        build.broadcast()?;
        // The join's rows stay where the probe's are.
        probe
            .local(probe_keys)?
            .map(|keys| keys.iter().map(|key| key + offset).collect::<Vec<usize>>())
    } else {
        let left_reuse = left.keys().and_then(|keys| places(keys, &join.left_keys));
        let right_reuse = right.keys().and_then(|keys| places(keys, &join.right_keys));
        let pick = |places: &[usize], keys: &[usize]| -> Vec<usize> {
            places.iter().map(|&place| keys[place]).collect()
        };
        let spread = match (left_reuse, right_reuse) {
            // `NOT IN`: the build side goes by the keys, its null keys and a row of each batch to every partition,
            // so each partition knows whether the whole build side has a null key and whether it has a row; the
            // probe side keeps a spreading by its keys, or goes by them.
            (Some(l), _) if join.null_aware => {
                left.local(&[])?;
                right.hash_null_aware(&pick(&l, &join.right_keys))?;
                l
            }
            _ if join.null_aware => {
                left.hash(&join.left_keys)?;
                right.hash_null_aware(&join.right_keys)?;
                (0..join.left_keys.len()).collect()
            }
            (Some(l), Some(r)) if l == r => {
                left.local(&[])?;
                right.local(&[])?;
                l
            }
            (Some(l), _) => {
                left.local(&[])?;
                right.hash(&pick(&l, &join.right_keys))?;
                l
            }
            (None, Some(r)) => {
                right.local(&[])?;
                left.hash(&pick(&r, &join.left_keys))?;
                r
            }
            (None, None) => {
                left.hash(&join.left_keys)?;
                right.hash(&join.right_keys)?;
                (0..join.left_keys.len()).collect()
            }
        };
        match join.kind {
            JoinType::Inner | JoinType::Left | JoinType::Semi | JoinType::Anti => {
                Some(pick(&spread, &join.left_keys))
            }
            JoinType::Right => Some(
                pick(&spread, &join.right_keys).into_iter().map(|key| key + left_width).collect(),
            ),
            JoinType::Full | JoinType::Cross => None,
        }
    };
    // The names the partitions give the columns of both sides, as the node that runs the join names them from what
    // its inputs bring.
    let (left_names, right_names) = (left.names(), right.names());
    let joined_names = unique(left_names.iter().chain(&right_names).cloned());
    let filter = match &join.filter {
        None => None,
        Some(filter) => {
            let joined = named(
                left_plan.schema.fields().iter().chain(right_plan.schema.fields().iter()),
                &joined_names,
            );
            Some(travelling(filter, &joined)?)
        }
    };
    let out_names = match join.kind {
        JoinType::Semi | JoinType::Anti => unique(left_names.into_iter()),
        _ => joined_names,
    };
    if out_names.len() != plan.schema.fields().len() {
        return None;
    }
    let (left_input, left_source) = left.into_input()?;
    let (right_input, right_source) = right.into_input()?;
    let op = StageOp::HashJoin {
        kind: join.kind,
        left_keys: join.left_keys.clone(),
        right_keys: join.right_keys.clone(),
        filter,
        null_equal: join.null_equal,
        build: join.build,
        null_aware: join.null_aware,
    };
    let mut stage = Building::new(
        (vec![left_input, right_input], vec![left_source, right_source]),
        (op, plan.op.clone()),
        plan,
        keys,
        batch_rows,
    );
    stage.names = out_names;
    Some(stage)
}

/// `stage` on the partitions `leaves` gives the scans of all its leaves, sending to the coordinator, which runs
/// `above` over what it sends.
fn finish(
    stage: Building,
    leaves: &dyn LeafFactory,
    above: Option<OperatorSpec>,
) -> Option<KeyedCut> {
    let partitions = leaves.partitions(&stage.cut.scans());
    if partitions.is_empty() {
        return None;
    }
    let mut cut = stage.cut.on_partitions(&partitions);
    cut.stage.out = gather_out();
    cut.above = above;
    Some(cut)
}

/// The keyed stages at `plan`, chained: a stage fed by stages, with chains, and at the top a top-k or the partial half
/// of an aggregation without groups whose merge the coordinator runs.
fn chained_cut(plan: &PhysicalPlan, leaves: &dyn LeafFactory, batch_rows: u32) -> Option<KeyedCut> {
    match &plan.op {
        OperatorSpec::Sort { exprs, fetch: Some(fetch) } => {
            let mut stage = stage_of(plan.inputs.first()?, leaves, batch_rows)?;
            stage.top_k(exprs, *fetch)?;
            finish(stage, leaves, Some(plan.op.clone()))
        }
        OperatorSpec::Aggregate(aggregate)
            if aggregate.mode == AggregateMode::Single && aggregate.group_by.is_empty() =>
        {
            let mut stage = stage_of(plan.inputs.first()?, leaves, batch_rows)?;
            let (_, last) = split_aggregate(aggregate).ok()?;
            stage.partial_aggregate(aggregate, &last.input_schema)?;
            finish(stage, leaves, Some(OperatorSpec::Aggregate(last)))
        }
        _ => finish(stage_of(plan, leaves, batch_rows)?, leaves, None),
    }
}

/// The keyed stage at `plan` with what feeds it, when `leaves` gives it partitions and fragments and partitions can
/// carry all of it; `None` otherwise. When every node reads chained stages ([`LeafFactory::stage_chains`]): an
/// aggregation with groups or a hash join over leaves or other stages, with the filters and projections above it,
/// and at the top a top-k or an aggregation without groups whose partial half the partitions run. Else only an
/// aggregation with groups over a leaf or a hash join of two leaves.
pub fn keyed_cut(
    plan: &PhysicalPlan,
    leaves: &dyn LeafFactory,
    batch_rows: u32,
) -> Option<KeyedCut> {
    if leaves.stage_chains() {
        chained_cut(plan, leaves, batch_rows)
    } else {
        plain_keyed_cut(plan, leaves, batch_rows)
    }
}

/// The schema of what `input` brings: what the senders of what feeds it send.
///
/// # Errors
///
/// A specification whose expressions do not lower here.
pub fn input_schema(
    input: &StageInput,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<SchemaRef> {
    let spec = input.source.spec();
    let empty = Node::leaf(Box::new(BatchSource::new(read_schema(spec)?, Vec::new())));
    Ok(fragment_operators(spec, empty, functions, config)?.1)
}

/// The final half of the aggregation whose partial half `source` runs.
fn final_aggregate(
    source: &FragmentSpec,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<HashAggregate> {
    let Some(PartialSpec::Aggregate { group_by, aggregates, .. }) = &source.partial else {
        return Err(bad("input of a final aggregation"));
    };
    // The rows the partial half reads: the specification without its partial half and its limit.
    let mut chain = source.clone();
    chain.partial = None;
    chain.scan.limit = None;
    let empty = Node::leaf(Box::new(BatchSource::new(read_schema(&chain)?, Vec::new())));
    let rows = fragment_operators(&chain, empty, functions, config)?.1;
    let aggregation = aggregation_of(group_by, aggregates, &rows, functions, config)?;
    let (_, last) = split_aggregate(&aggregation)?;
    HashAggregate::try_new(last.mode, last.group_by, last.aggregates, last.input_schema)
}

/// Gives the batches of its input under other names of their columns: the same columns, no copy.
#[derive(Debug)]
struct Renamed {
    schema: SchemaRef,
}

impl Operator for Renamed {
    fn step(&mut self, _budget: &mut Budget, input: &mut Inputs, _env: &StatementEnv) -> Step {
        const INPUT: InputId = InputId(0);
        match input.take(INPUT) {
            Some(batch) => {
                let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
                match RecordBatch::try_new_with_options(
                    Rc::clone(&self.schema),
                    batch.columns().to_vec(),
                    &options,
                ) {
                    Ok(renamed) => Step::Output(renamed),
                    Err(error) => Step::Failed(error.into()),
                }
            }
            None if input.is_finished(INPUT) => Step::Done,
            None => Step::NeedInput(INPUT),
        }
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "Rename"
    }
}

/// The operator of one partition of `spec` over `inputs`, the batches its exchanges bring in the order of its inputs,
/// then its chain, with the schema of what it gives; the functions of its expressions from `functions`, configured by
/// `config`. What its operator gives goes under unique names ([`unique_names`]).
///
/// # Errors
///
/// Inputs that are not the stage's, an expression that does not lower here, a chain over other columns than its
/// operator gives, or an operator that cannot be built.
pub fn stage_operators(
    spec: &StageSpec,
    inputs: Vec<Node>,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<(Node, SchemaRef)> {
    stage_operators_with(spec, inputs, functions, config, None)
}

/// [`stage_operators`], whose hash join sends the bounds of the keys of its partition's build side to `sink` once
/// that side is whole (025 FR-052), when the join never gives a probe row without a match.
///
/// # Errors
///
/// As [`stage_operators`].
pub fn stage_operators_with(
    spec: &StageSpec,
    inputs: Vec<Node>,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
    sink: Option<BoundsSink>,
) -> Result<(Node, SchemaRef)> {
    if inputs.len() != spec.inputs.len() {
        return Err(error::internal(format!(
            "a keyed stage of {} inputs got {}",
            spec.inputs.len(),
            inputs.len()
        )));
    }
    let inputs = if cfg!(teseladb_bug = "sql_chained_stage_loses_partition") && spec.partition == 0
    {
        // Faulty variant (lane STG): partition 0 of a stage fed by another stage drops what that stage sent it; the
        // simulator's `sql-exchange` workload catches the rows its chained statements miss.
        inputs
            .into_iter()
            .zip(&spec.inputs)
            .map(|(node, input)| match input.source {
                StageSource::Stage(_) => {
                    Node::leaf(Box::new(BatchSource::new(node.op().schema(), Vec::new())))
                }
                StageSource::Leaf(_) => node,
            })
            .collect()
    } else {
        inputs
    };
    let op: Box<dyn Operator> = match &spec.op {
        StageOp::FinalAggregate => {
            let source = spec.inputs.first().ok_or_else(|| bad("input"))?.source.spec();
            Box::new(final_aggregate(source, functions, config)?)
        }
        StageOp::HashJoin {
            kind,
            left_keys,
            right_keys,
            filter,
            null_equal,
            build,
            null_aware,
        } => {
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
                    let joined = joined_named(&left, &right);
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
                .with_null_equal(*null_equal)
                .with_null_aware(*null_aware)
                .with_build_bounds(sink)?,
            )
        }
    };
    let mut schema = op.schema();
    let mut node = Node::new(op, inputs);
    let names = unique_names(&schema);
    if names.iter().zip(schema.fields()).any(|(name, field)| name != field.name()) {
        let renamed = named(schema.fields().iter(), &names);
        node = Node::new(Box::new(Renamed { schema: Rc::clone(&renamed) }), vec![node]);
        schema = renamed;
    }
    // The chain over what the operator gives, each step over the columns of the one below, as their names and types
    // say.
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
