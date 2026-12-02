//! A keyed stage where it runs: the schema of what each input brings, and the operators of one partition with its
//! chain ([`stage_operators`]).

use super::cut::joined_named;
use super::*;

/// The schema of what `input` brings: what the senders of what feeds it send, under unique names
/// ([`unique_names`]), as the sending stage gives them and the cut names them.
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
    let schema = fragment_operators(spec, empty, functions, config)?.1;
    let names = unique_names(&schema);
    if names.iter().zip(schema.fields()).all(|(name, field)| name == field.name()) {
        return Ok(schema);
    }
    Ok(named(schema.fields().iter(), &names))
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
    // Faulty variant (lane STG), only in the build of that variant: partition 0 of a stage fed by another stage drops
    // what that stage sent it; the simulator's `sql-exchange` workload catches the rows its chained statements miss.
    #[cfg(teseladb_bug = "sql_chained_stage_loses_partition")]
    let inputs: Vec<Node> = if spec.partition == 0 {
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
    let schema = op.schema();
    let (mut node, mut schema) = with_unique_names(Node::new(op, inputs), schema);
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
            let columns = |schema: &SchemaRef| -> String {
                let each =
                    schema.fields().iter().map(|f| format!("{}: {}", f.name(), f.data_type()));
                each.collect::<Vec<_>>().join(", ")
            };
            return Err(bad(&format!(
                "step of a keyed stage's chain over other columns (it reads {}; it is given {})",
                columns(&named),
                columns(&schema)
            )));
        }
        (node, schema) = chain_operators(step, node, schema, functions, config)?;
    }
    // What the chain gives goes under unique names too: two groups of a partial aggregation may share a name, and the
    // next stage's hash keys name its columns.
    Ok(with_unique_names(node, schema))
}

/// `node`, which gives batches of `schema`, under unique names ([`unique_names`]): as it is when they are already.
fn with_unique_names(node: Node, schema: SchemaRef) -> (Node, SchemaRef) {
    let names = unique_names(&schema);
    if names.iter().zip(schema.fields()).all(|(name, field)| name == field.name()) {
        return (node, schema);
    }
    let renamed = named(schema.fields().iter(), &names);
    (Node::new(Box::new(Renamed { schema: Rc::clone(&renamed) }), vec![node]), renamed)
}
