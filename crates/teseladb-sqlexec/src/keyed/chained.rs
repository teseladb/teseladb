//! Chained keyed stages: a stage fed by leaves or other stages, with its chain, built from its operator up, and at the
//! top the merge the coordinator runs (025 FR-043, FR-046).

use super::cut::{broadcast_out, gather_out, keyed_out, plain_leaf, post_step};
use super::spec::join_name;
use super::*;
use crate::physical_planner::TOP_K_MAX_ROWS;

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

    // A reduction (`partial_aggregate`, `top_k`) is always the last step of a chain: `aggregate_stage` and
    // `chained_cut` send or finish the stage right after it, and `stage_of` adds filters and projections only to a
    // stage it just built. No step goes after a reduction.

    /// Its partitions also run the filter `predicate`, which gives `schema`.
    fn filter(&mut self, predicate: &Rc<dyn PhysicalExpr>, schema: &SchemaRef) -> Option<()> {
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
        // The aggregation's input is what the stage gives, whose columns `names` names one by one.
        // The aggregates name their columns by their place, under the names the partitions give them: a join of
        // two tables with an `_id` each, grouped by both (TPC-H Q18's shape), names each one alone.
        let renamed = named(aggregate.input_schema.fields().iter(), &self.names);
        let partial = partial_spec(aggregate, &renamed).ok()?;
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
        // The states go under unique names too (two groups may share a name), as `stage_operators` gives them.
        self.push(step, Rc::clone(states), unique_names(states));
        Some(())
    }

    /// Its partitions also keep only the first `fetch` rows by `exprs`; the coordinator merges them.
    fn top_k(&mut self, exprs: &[PhysicalSortExpr], fetch: usize) -> Option<()> {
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
            // As `run::input_schema` names what the leaf's fragments send.
            Self::Leaf(leaf) => unique_names(&leaf.schema),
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
pub(super) fn chained_cut(
    plan: &PhysicalPlan,
    leaves: &dyn LeafFactory,
    batch_rows: u32,
) -> Option<KeyedCut> {
    match &plan.op {
        OperatorSpec::Sort { exprs, fetch: Some(fetch) } => {
            let mut stage = stage_of(plan.inputs.first()?, leaves, batch_rows)?;
            // As the fragments of a leaf ([`leaf_cut`]): a partition keeps its first rows while a heap pays for them.
            if *fetch <= TOP_K_MAX_ROWS {
                stage.top_k(exprs, *fetch)?;
            }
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
