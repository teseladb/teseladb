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

mod chained;
mod cut;
pub mod opening;
mod run;
mod spec;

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

pub use cut::keyed_cut;
pub use run::{input_schema, stage_operators, stage_operators_with};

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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::datatypes::DataType;

    use super::*;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn a_name_met_again_takes_its_place_and_a_hash_while_it_is_taken() {
        assert_eq!(unique(names(&["a", "b", "a"]).into_iter()), names(&["a", "b", "a#2"]));
        // The second `a` would be `a#2`, which the column before it already is.
        assert_eq!(unique(names(&["a", "a#2", "a"]).into_iter()), names(&["a", "a#2", "a#2#"]));
    }

    #[test]
    fn a_key_travels_by_its_name_only_when_the_name_is_its_own() {
        let schema = Schema::new(vec![
            Field::new("k", DataType::Int64, true),
            Field::new("v", DataType::Int64, true),
            Field::new("k", DataType::Int64, true),
        ]);
        assert_eq!(key_names(&schema, &[0, 1]), Some(names(&["k", "v"])));
        // The second `k` is found at the first's place.
        assert_eq!(key_names(&schema, &[2]), None);
        assert_eq!(key_names(&schema, &[3]), None);
    }

    #[test]
    fn a_local_exchange_of_a_fragment_off_the_partitions_hashes_its_keys_or_goes_to_the_first() {
        let mut spec = FragmentSpec {
            statement: StatementSpec::default(),
            scan: FragmentScan {
                collection: "db.t".to_owned(),
                schema_version: 0,
                start: Vec::new(),
                end: Vec::new(),
                columns: vec!["k".to_owned()],
                types: Vec::new(),
                limit: None,
            },
            filter: None,
            project: Vec::new(),
            partial: None,
            archive: false,
            out: OutSpec { kind: OutKind::Local(0), keys: Vec::new(), destinations: Vec::new() },
            batch_rows: 8192,
            client_batch_rows: None,
            statistics: false,
            vector: None,
        };
        let partitions = [(0, 0), (0, 1)];
        assert_eq!(resolve_local(&spec, &partitions, (0, 1)), OutKind::Local(1));
        assert_eq!(resolve_local(&spec, &partitions, (5, 5)), OutKind::Local(0));
        spec.out.keys = vec![ExprSpec::Column("k".to_owned())];
        assert_eq!(resolve_local(&spec, &partitions, (5, 5)), OutKind::Hash);
        spec.out.kind = OutKind::Broadcast;
        assert_eq!(resolve_local(&spec, &partitions, (0, 1)), OutKind::Broadcast);
        assert_eq!(resolve_stage_local(&spec.out, 3), OutKind::Broadcast);
    }
}
