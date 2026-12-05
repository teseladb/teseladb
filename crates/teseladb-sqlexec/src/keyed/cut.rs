//! Finding a keyed stage at a node of a physical plan ([`keyed_cut`]): the single stage over leaves that every
//! cluster runs, the steps of a stage's chain, and how a leaf sends to the stage it feeds.

use super::chained::chained_cut;
use super::spec::join_name;
use super::*;

/// `leaf` sends by the hash of its columns `names` instead of gathering.
pub(super) fn keyed_out(leaf: &mut LeafCut, names: &[String]) {
    leaf.spec.out.kind = OutKind::Hash;
    leaf.spec.out.keys = names.iter().map(|name| ExprSpec::Column(name.clone())).collect();
}

/// `leaf` sends all its rows to every partition instead of by a hash.
pub(super) fn broadcast_out(leaf: &mut LeafCut) {
    leaf.spec.out.kind = OutKind::Broadcast;
    leaf.spec.out.keys = Vec::new();
}

/// A leaf that carries a chain over its scan and nothing above it.
pub(super) fn plain_leaf(
    plan: &PhysicalPlan,
    leaves: &dyn LeafFactory,
    batch_rows: u32,
) -> Option<LeafCut> {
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
pub(super) fn joined_named(left: &Schema, right: &Schema) -> SchemaRef {
    let names =
        unique(left.fields().iter().chain(right.fields().iter()).map(|field| field.name().clone()));
    named(left.fields().iter().chain(right.fields().iter()), &names)
}

/// An empty spec of the stage's out: to the coordinator.
pub(super) fn gather_out() -> OutSpec {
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
pub(super) fn post_step(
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
        vector: None,
    })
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
