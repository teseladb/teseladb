//! The plan of execution and of memory of a graph (026 FR-123, T273): the order of its nodes, the life of each value,
//! the buffers of values that do not live at the same time shared between them, outputs that never share theirs,
//! values whose shape depends on the data left out of the plan, the memory a batch takes worked out from the shapes of
//! its inputs and equal to what its values take when they are laid out, and the cache of 64 plans per model and per
//! thread.

use super::memory_plan::{
    FramePlan, MemPatternPlanner, MemoryBlock, PLAN_CACHE_ENTRIES, PlanCache, plan_memory,
};
use super::sequence::{AllocKind, ExecutionPlan};
use crate::model::{AttrValue, Attribute, Graph, Initializer, Node, Value, ValueType};
use crate::tensor::{DataType, Dim, SymbolicShape, TensorShape};

/// The named dimension of the batch.
const BATCH: &str = "batch";
/// Bytes of an `f32`.
const F32: usize = 4;

fn fixed(dims: &[usize]) -> Option<SymbolicShape> {
    SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).ok()
}

fn batched(width: usize) -> Option<SymbolicShape> {
    SymbolicShape::new(vec![Dim::Param(BATCH.into()), Dim::Value(width)]).ok()
}

fn unknown(width: usize) -> Option<SymbolicShape> {
    SymbolicShape::new(vec![Dim::Unknown, Dim::Value(width)]).ok()
}

fn value(name: &str, shape: Option<SymbolicShape>) -> Value {
    Value { name: name.into(), ty: Some(ValueType { dtype: DataType::F32, shape }) }
}

fn node(op_type: &str, inputs: &[u32], outputs: &[u32]) -> Node {
    Node {
        name: String::new(),
        domain: String::new(),
        op_type: op_type.into(),
        overload: String::new(),
        version: 17,
        inputs: inputs.iter().map(|&v| Some(v)).collect(),
        outputs: outputs.iter().map(|&v| Some(v)).collect(),
        attributes: Vec::new(),
    }
}

fn graph(values: Vec<Value>, inputs: &[u32], outputs: &[u32], nodes: Vec<Node>) -> Graph {
    Graph {
        name: "g".into(),
        values,
        inputs: inputs.to_vec(),
        outputs: outputs.to_vec(),
        initializers: Vec::new(),
        nodes,
    }
}

/// `a → b → c → e → d`, `c` twice as wide as the others, `d` the output: `e` takes the buffer of `b`.
fn chain(shape: fn(usize) -> Option<SymbolicShape>) -> Graph {
    graph(
        vec![
            value("a", shape(4)),
            value("b", shape(4)),
            value("c", shape(8)),
            value("e", shape(4)),
            value("d", shape(4)),
        ],
        &[0],
        &[4],
        vec![
            node("Relu", &[0], &[1]),
            node("Concat", &[1], &[2]),
            node("Slice", &[2], &[3]),
            node("Relu", &[3], &[4]),
        ],
    )
}

// -------------------------------------------------------------------------------------------------------------------
// The order of the nodes.

#[test]
fn the_nodes_run_in_the_order_of_the_reverse_walk_from_the_last_nodes() {
    // n0: a → b, n1: a → c, n2: b, c → d, n3: a → e. The walk starts from the nodes nothing reads (n2, n3), the last
    // one first, and goes up to the producers of each, the lowest index last on the stack.
    let g = graph(
        (0..5).map(|i| value(&format!("v{i}"), fixed(&[2]))).collect(),
        &[0],
        &[3, 4],
        vec![
            node("Relu", &[0], &[1]),
            node("Relu", &[0], &[2]),
            node("Add", &[1, 2], &[3]),
            node("Relu", &[0], &[4]),
        ],
    );
    assert_eq!(ExecutionPlan::new(&g).order(), &[3, 1, 0, 2]);
}

#[test]
fn a_producer_runs_before_its_consumer_whatever_the_order_of_the_list() {
    // The consumer is listed first.
    let g = graph(
        (0..3).map(|i| value(&format!("v{i}"), fixed(&[2]))).collect(),
        &[0],
        &[2],
        vec![node("Relu", &[1], &[2]), node("Relu", &[0], &[1])],
    );
    assert_eq!(ExecutionPlan::new(&g).order(), &[1, 0]);
}

// -------------------------------------------------------------------------------------------------------------------
// The life of each value.

#[test]
fn each_value_lives_from_the_step_that_computes_it_to_the_last_step_that_reads_it() {
    let plan = ExecutionPlan::new(&chain(batched));
    let life = |v: u32| (plan.value(v).produced_at, plan.value(v).last_read);
    assert_eq!(life(0), (None, Some(0)));
    assert_eq!(life(1), (Some(0), Some(1)));
    assert_eq!(life(2), (Some(1), Some(2)));
    assert_eq!(life(3), (Some(2), Some(3)));
    assert_eq!(life(4), (Some(3), None));
    assert_eq!(plan.value(0).kind, AllocKind::PreExisting);
}

#[test]
fn a_value_a_subgraph_reads_lives_until_the_node_that_holds_the_subgraph() {
    // n0: a → x; n1: a → y, with a subgraph that reads x by name; n2: y → z.
    let body = graph(
        vec![value("x", fixed(&[2])), value("w", fixed(&[2]))],
        &[],
        &[1],
        vec![node("Relu", &[0], &[1])],
    );
    let mut holder = node("If", &[0], &[2]);
    holder.attributes.push(Attribute { name: "then_branch".into(), value: AttrValue::Graph(body) });
    let g = graph(
        vec![
            value("a", fixed(&[2])),
            value("x", fixed(&[2])),
            value("y", fixed(&[2])),
            value("z", fixed(&[2])),
        ],
        &[0],
        &[3],
        vec![node("Relu", &[0], &[1]), holder, node("Relu", &[2], &[3])],
    );
    let plan = ExecutionPlan::new(&g);
    assert_eq!(plan.order(), &[0, 1, 2]);
    assert_eq!(plan.value(1).last_read, Some(1));
    assert_eq!(plan.released_after(1), &[1]);
}

#[test]
fn a_buffer_is_released_after_the_last_step_that_reads_it() {
    let plan = ExecutionPlan::new(&chain(batched));
    // b's buffer serves e too: it goes after the step that reads e. c goes after the step that reads it.
    assert_eq!(plan.released_after(0), &[] as &[u32]);
    assert_eq!(plan.released_after(1), &[] as &[u32]);
    assert_eq!(plan.released_after(2), &[2]);
    assert_eq!(plan.released_after(3), &[1]);
}

// -------------------------------------------------------------------------------------------------------------------
// Buffers shared between values that do not live at the same time.

#[test]
fn a_value_takes_the_buffer_of_a_dead_value_of_the_same_shape_and_element_size() {
    let plan = ExecutionPlan::new(&chain(batched));
    assert_eq!(plan.value(1).kind, AllocKind::Allocate);
    assert_eq!(plan.value(2).kind, AllocKind::Allocate);
    assert_eq!(plan.value(3).kind, AllocKind::Reuse);
    assert_eq!(plan.buffer(3), 1);
}

#[test]
fn a_value_does_not_take_a_buffer_still_read_by_its_own_node() {
    // b dies at the step that computes c: c cannot take it.
    let plan = ExecutionPlan::new(&chain(batched));
    assert_eq!(plan.buffer(2), 2);
}

#[test]
fn values_of_other_shapes_or_of_unknown_shapes_or_of_no_dimension_share_nothing() {
    let other = graph(
        vec![
            value("a", fixed(&[4])),
            value("b", fixed(&[4])),
            value("c", fixed(&[8])),
            value("d", fixed(&[3])),
            value("o", fixed(&[4])),
        ],
        &[0],
        &[4],
        vec![
            node("Relu", &[0], &[1]),
            node("Concat", &[1], &[2]),
            node("Slice", &[2], &[3]),
            node("Pad", &[3], &[4]),
        ],
    );
    let plan = ExecutionPlan::new(&other);
    assert_eq!(plan.value(3).kind, AllocKind::Allocate);
    let unknown_shape = ExecutionPlan::new(&chain(unknown));
    assert_eq!(unknown_shape.value(3).kind, AllocKind::Allocate);
    let scalar = |_: usize| fixed(&[]);
    let scalars = ExecutionPlan::new(&chain(scalar));
    assert_eq!(scalars.value(3).kind, AllocKind::Allocate);
}

// -------------------------------------------------------------------------------------------------------------------
// Outputs.

#[test]
fn an_output_of_the_graph_never_takes_a_buffer_nor_gives_its_own() {
    // o is an output read by the next node; x comes after o's last read with o's shape and still gets its own buffer.
    let g = graph(
        vec![
            value("a", fixed(&[4])),
            value("o", fixed(&[4])),
            value("x", fixed(&[4])),
            value("y", fixed(&[4])),
        ],
        &[0],
        &[1, 3],
        vec![node("Relu", &[0], &[1]), node("Relu", &[1], &[2]), node("Relu", &[2], &[3])],
    );
    let plan = ExecutionPlan::new(&g);
    assert_eq!(plan.value(1).kind, AllocKind::AllocateOutput);
    assert_eq!(plan.value(3).kind, AllocKind::AllocateOutput);
    assert_eq!(plan.value(2).kind, AllocKind::Allocate);
    assert!((0..3).all(|step| !plan.released_after(step).contains(&1)));
    // The input a dies at step 0 and is not the graph's to give.
    assert_eq!(plan.buffer(2), 2);
}

#[test]
fn a_weight_is_never_given_to_another_value() {
    let mut g = chain(batched);
    g.values.push(value("w", batched(4)));
    g.initializers.push(Initializer { value: 5, tensor: 0 });
    g.nodes[0].inputs.push(Some(5));
    let plan = ExecutionPlan::new(&g);
    assert_eq!(plan.value(5).kind, AllocKind::PreExisting);
    assert!(plan.value(3).kind != AllocKind::Reuse || plan.buffer(3) != 5);
}

// -------------------------------------------------------------------------------------------------------------------
// Shapes that depend on the data.

#[test]
fn a_value_whose_shape_depends_on_the_data_is_reserved_when_it_is_computed() {
    let g = chain(unknown);
    let plan = ExecutionPlan::new(&g);
    let input = TensorShape::new(&[3, 4]).expect("shape");
    let frame = plan_memory(&g, &plan, &[input]).expect("the plan of the frame");
    assert_eq!(frame.dynamic(), &[1, 2, 3, 4]);
    assert_eq!(frame.pattern().peak_size(), 0);
}

// -------------------------------------------------------------------------------------------------------------------
// Memory worked out from the shapes of the batch.

/// Lays the values of `frame` out step by step and checks that no two values alive at the same time overlap; gives the
/// highest byte any of them takes.
fn laid_out(g: &Graph, plan: &ExecutionPlan, frame: &FramePlan) -> usize {
    let mut alive: Vec<(u32, MemoryBlock)> = Vec::new();
    let mut highest = 0;
    for (step, &n) in plan.order().iter().enumerate() {
        for v in g.nodes[n].outputs.iter().flatten() {
            let block = frame.block(plan, *v).expect("a placed value");
            let buffer = plan.buffer(*v);
            for (other, b) in &alive {
                let apart =
                    block.offset + block.size <= b.offset || b.offset + b.size <= block.offset;
                assert!(
                    *other == buffer || apart,
                    "value {v} overlaps value {other} at step {step}"
                );
            }
            if !alive.iter().any(|(o, _)| *o == buffer) {
                alive.push((buffer, block));
            }
            highest = highest.max(block.offset + block.size);
        }
        alive.retain(|(o, _)| !plan.released_after(step).contains(o));
    }
    highest
}

#[test]
fn the_memory_worked_out_for_each_batch_is_the_memory_its_values_take() {
    let g = chain(batched);
    let plan = ExecutionPlan::new(&g);
    for batch in [1, 2, 7, 64] {
        let frame = plan_memory(&g, &plan, &[TensorShape::new(&[batch, 4]).expect("shape")])
            .expect("frame");
        // b (4 wide) at 0, c (8 wide) after it, e on b, d on c's place once c is gone.
        let row = batch * F32;
        assert_eq!(frame.pattern().peak_size(), 12 * row, "batch {batch}");
        assert_eq!(frame.block(&plan, 4), Some(MemoryBlock { offset: 4 * row, size: 4 * row }));
        assert_eq!(laid_out(&g, &plan, &frame), frame.pattern().peak_size());
        assert!(frame.dynamic().is_empty());
    }
}

#[test]
fn a_batch_whose_shape_does_not_match_the_inputs_is_refused() {
    let g = chain(batched);
    let plan = ExecutionPlan::new(&g);
    assert!(plan_memory(&g, &plan, &[TensorShape::new(&[2, 5]).expect("shape")]).is_err());
    assert!(plan_memory(&g, &plan, &[TensorShape::new(&[2]).expect("shape")]).is_err());
    assert!(plan_memory(&g, &plan, &[]).is_err());
}

#[test]
fn the_pattern_planner_fills_the_best_gap_and_grows_the_buffer_only_when_none_fits() {
    let mut p = MemPatternPlanner::new();
    p.trace_allocation(0, 100);
    p.trace_allocation(1, 50);
    p.trace_allocation(2, 30);
    p.trace_free(0);
    p.trace_allocation(3, 40); // the gap of 100 at 0
    p.trace_allocation(4, 70); // no gap of 70 left: past the end
    p.trace_allocation(5, 0);
    let pattern = p.generate();
    assert_eq!(pattern.block(3), Some(MemoryBlock { offset: 0, size: 40 }));
    assert_eq!(pattern.block(4), Some(MemoryBlock { offset: 180, size: 70 }));
    assert_eq!(pattern.block(5), Some(MemoryBlock { offset: 0, size: 0 }));
    assert_eq!(pattern.peak_size(), 250);
}

/// Of two gaps that fit with the same waste the first is taken; the end of the buffer is taken when it is tighter
/// than any gap, and left when it is too small or a gap is as tight.
#[test]
fn the_pattern_planner_prefers_the_first_tightest_gap_and_the_end_only_when_tighter() {
    let mut p = MemPatternPlanner::new();
    for (value, size) in [(0, 10), (1, 30), (2, 10), (3, 20), (4, 5)] {
        p.trace_allocation(value, size);
    }
    p.trace_free(0);
    p.trace_free(2);
    p.trace_free(4);
    p.trace_allocation(5, 8); // gaps of 10 at 0 and at 40 waste 2 each, the end of 5 is too small
    p.trace_allocation(6, 4); // the gap of 10 at 40 wastes 6, the end of 5 at 70 wastes 1
    let pattern = p.generate();
    assert_eq!(pattern.block(5), Some(MemoryBlock { offset: 0, size: 8 }));
    assert_eq!(pattern.block(6), Some(MemoryBlock { offset: 70, size: 4 }));
    assert_eq!(pattern.peak_size(), 75);

    let mut p = MemPatternPlanner::new();
    for (value, size) in [(0, 4), (1, 10), (2, 10)] {
        p.trace_allocation(value, size);
    }
    p.trace_free(0);
    p.trace_free(2);
    p.trace_allocation(3, 4); // the gap of 4 at 0 wastes nothing, the end of 10 at 14 wastes 6
    assert_eq!(p.generate().block(3), Some(MemoryBlock { offset: 0, size: 4 }));
}

/// A value read twice before it is computed, once directly and once through another reader, is ordered once and
/// before both.
#[test]
fn a_value_reached_by_two_paths_is_ordered_once() {
    let g = graph(
        vec![
            value("x", fixed(&[2])),
            value("a", fixed(&[2])),
            value("b", fixed(&[2])),
            value("c", fixed(&[2])),
        ],
        &[0],
        &[3],
        vec![node("Relu", &[0], &[1]), node("Relu", &[1], &[2]), node("Add", &[1, 2], &[3])],
    );
    assert_eq!(ExecutionPlan::new(&g).order(), [0, 1, 2]);
}

// -------------------------------------------------------------------------------------------------------------------
// The cache of plans.

#[test]
fn the_cache_keeps_the_64_plans_used_last_per_model_and_per_thread() {
    let g = chain(batched);
    let plan = ExecutionPlan::new(&g);
    let shapes = |b: usize| vec![TensorShape::new(&[b, 4]).expect("shape")];
    let mut cache = PlanCache::new();
    let mut computed = 0;
    for b in 1..=PLAN_CACHE_ENTRIES {
        cache
            .get_or_plan(&shapes(b), || {
                computed += 1;
                plan_memory(&g, &plan, &shapes(b))
            })
            .expect("plan");
    }
    assert_eq!((cache.len(), computed), (PLAN_CACHE_ENTRIES, PLAN_CACHE_ENTRIES));
    // A hit computes nothing and moves the plan to the front; the 65th evicts the one used longest ago (batch 2).
    let peak = cache.get_or_plan(&shapes(1), unreachable_plan).expect("hit").pattern().peak_size();
    assert_eq!(peak, 12 * F32);
    cache
        .get_or_plan(&shapes(PLAN_CACHE_ENTRIES + 1), || plan_memory(&g, &plan, &shapes(65)))
        .expect("plan");
    assert_eq!(cache.len(), PLAN_CACHE_ENTRIES);
    assert!(cache.contains(&shapes(1)));
    assert!(!cache.contains(&shapes(2)));
    // Another model's, or another thread's, cache is another value.
    let other = PlanCache::new();
    assert!(!other.contains(&shapes(1)));
}

/// A plan the test expects not to compute.
fn unreachable_plan() -> Result<FramePlan, super::memory_plan::PlanError> {
    Err(super::memory_plan::PlanError::Inputs { expected: 0, given: 0 })
}
