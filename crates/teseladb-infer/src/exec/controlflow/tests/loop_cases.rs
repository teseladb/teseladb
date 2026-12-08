//! The Loop kernel on bodies and inputs past the original's tests (026 T374): a body of the wrong number of inputs or
//! outputs, an iteration number of unknown rank, a condition the body leaves empty, a Loop without `M`, and scan
//! outputs whose shape changes between iterations.

use super::{Body, Run, fixed, graph_attr, input_bool, input_f32, input_i64, out_f32, run_with};
use crate::model::{Graph, Model};
use crate::tensor::{DataType, Dim, Tensor};

const OPSET: i64 = 13;

/// The main graph: `inputs` (`M` of `i64`, `cond` and names starting with `c` of `bool`, the rest `f32`), the Loop
/// over `loop_inputs` (an empty name for a missing one) giving `loop_outputs`, all of them graph outputs.
fn loop_main(body: Graph, inputs: &[&str], loop_inputs: &[&str], loop_outputs: &[&str]) -> Model {
    let mut b = Body::new("main", OPSET);
    for name in inputs {
        let dtype = match *name {
            "M" => DataType::I64,
            n if n.starts_with('c') => DataType::Bool,
            _ => DataType::F32,
        };
        b.val(name, dtype, None);
    }
    for name in loop_outputs {
        b.val(name, DataType::F32, None);
    }
    b.inputs(inputs).outputs(loop_outputs).node(
        "loop",
        "Loop",
        loop_inputs,
        loop_outputs,
        vec![graph_attr("body", body)],
    );
    b.model()
}

fn failure(model: Model, inputs: &[Tensor<'_>]) -> String {
    run_with(model, &[], inputs, &Run::default()).expect_err("it fails").message()
}

/// A body that forwards its condition and passes `x` through, with `extra` inputs or outputs added.
fn pass_body(extra_input: bool, extra_output: bool) -> Graph {
    let mut b = Body::new("body", OPSET);
    b.val("iter_num_in", DataType::I64, fixed(&[]))
        .val("cond_in", DataType::Bool, fixed(&[]))
        .val("x_in", DataType::F32, fixed(&[1]))
        .val("extra_in", DataType::F32, fixed(&[1]))
        .val("cond_out", DataType::Bool, fixed(&[]))
        .val("x_out", DataType::F32, fixed(&[1]))
        .val("extra_out", DataType::F32, fixed(&[1]))
        .node("cond", "Identity", &["cond_in"], &["cond_out"], Vec::new())
        .node("x", "Identity", &["x_in"], &["x_out"], Vec::new())
        .node("extra", "Identity", &["x_in"], &["extra_out"], Vec::new());
    let mut inputs = vec!["iter_num_in", "cond_in", "x_in"];
    if extra_input {
        inputs.push("extra_in");
    }
    let mut outputs = vec!["cond_out", "x_out"];
    if extra_output {
        outputs.push("extra_out");
    }
    b.inputs(&inputs).outputs(&outputs);
    b.graph()
}

fn pass_inputs() -> [Tensor<'static>; 3] {
    [input_i64(&[], &[2]), input_bool(&[], &[true]), input_f32(&[1], &[4.0])]
}

#[test]
fn a_body_of_another_number_of_inputs_or_outputs_is_refused() {
    let names = ["M", "cond", "x"];
    let message =
        failure(loop_main(pass_body(true, false), &names, &names, &["y"]), &pass_inputs());
    assert!(message.contains("inputs"), "{message}");
    let message =
        failure(loop_main(pass_body(false, true), &names, &names, &["y"]), &pass_inputs());
    assert!(message.contains("outputs"), "{message}");
    // Both well matched, the Loop runs.
    let ok = run_with(
        loop_main(pass_body(false, false), &names, &names, &["y"]),
        &[],
        &pass_inputs(),
        &Run::default(),
    );
    assert_eq!(ok.expect("runs"), vec![out_f32(&[1], &[4.0])]);
}

#[test]
fn an_iteration_number_of_unknown_rank_is_refused() {
    let mut body = pass_body(false, false);
    body.values[0].ty.as_mut().expect("typed").shape = None;
    let names = ["M", "cond", "x"];
    let message = failure(loop_main(body, &names, &names, &["y"]), &pass_inputs());
    assert!(message.contains("Loop subgraph input 0 has unknown shape: iter_num_in"), "{message}");
}

#[test]
fn a_condition_the_body_leaves_empty_is_refused() {
    let mut b = Body::new("body", OPSET);
    b.val("iter_num_in", DataType::I64, fixed(&[]))
        .val("cond_in", DataType::Bool, fixed(&[]))
        .val("c_empty", DataType::Bool, Some(vec![Dim::Unknown]))
        .val("cond_out", DataType::Bool, Some(vec![Dim::Unknown]))
        .inputs(&["iter_num_in", "cond_in"])
        .outputs(&["cond_out"])
        .node("cond", "Identity", &["c_empty"], &["cond_out"], Vec::new());
    let model = loop_main(b.graph(), &["M", "cond", "c_empty"], &["M", "cond"], &[]);
    let inputs = [input_i64(&[], &[2]), input_bool(&[], &[true]), input_bool(&[0], &[])];
    let message = failure(model, &inputs);
    assert!(message.contains("an empty loop condition"), "{message}");
}

/// Without `M` the Loop runs until its body's condition is false: `x` grows by 3 from 0 while under 8.
#[test]
fn a_loop_without_a_trip_count_runs_until_its_condition_is_false() {
    let mut b = Body::new("body", OPSET);
    b.val("iter_num_in", DataType::I64, fixed(&[]))
        .val("cond_in", DataType::Bool, fixed(&[]))
        .val("x_in", DataType::F32, fixed(&[1]))
        .val("step", DataType::F32, fixed(&[1]))
        .val("limit", DataType::F32, fixed(&[1]))
        .val("x_out", DataType::F32, fixed(&[1]))
        .val("cond_out", DataType::Bool, fixed(&[1]))
        .inputs(&["iter_num_in", "cond_in", "x_in"])
        .outputs(&["cond_out", "x_out"])
        .node("add", "Add", &["x_in", "step"], &["x_out"], Vec::new())
        .node("less", "Less", &["x_out", "limit"], &["cond_out"], Vec::new());
    let model = loop_main(b.graph(), &["cond", "x", "step", "limit"], &["", "cond", "x"], &["y"]);
    let inputs = [
        input_bool(&[], &[true]),
        input_f32(&[1], &[0.0]),
        input_f32(&[1], &[3.0]),
        input_f32(&[1], &[8.0]),
    ];
    let out = run_with(model, &[], &inputs, &Run::default()).expect("runs");
    assert_eq!(out, vec![out_f32(&[1], &[9.0])]);
}

/// A carried value that doubles each iteration, given as the first scan output: its shape changes from one iteration
/// to the next and the Loop fails; the second scan output is not assembled after that.
#[test]
fn a_scan_output_whose_shape_changes_between_iterations_is_refused() {
    let mut b = Body::new("body", OPSET);
    b.val("iter_num_in", DataType::I64, fixed(&[]))
        .val("cond_in", DataType::Bool, fixed(&[]))
        .val("a_in", DataType::F32, Some(vec![Dim::Unknown]))
        .val("cond_out", DataType::Bool, fixed(&[]))
        .val("a_out", DataType::F32, Some(vec![Dim::Unknown]))
        .val("grown", DataType::F32, Some(vec![Dim::Unknown]))
        .val("before", DataType::F32, Some(vec![Dim::Unknown]))
        .inputs(&["iter_num_in", "cond_in", "a_in"])
        .outputs(&["cond_out", "a_out", "grown", "before"])
        .node("cond", "Identity", &["cond_in"], &["cond_out"], Vec::new())
        .node("double", "Concat", &["a_in", "a_in"], &["a_out"], vec![super::int("axis", 0)])
        .node("grown", "Identity", &["a_out"], &["grown"], Vec::new())
        .node("before", "Identity", &["a_in"], &["before"], Vec::new());
    let model = loop_main(
        b.graph(),
        &["M", "cond", "a"],
        &["M", "cond", "a"],
        &["a_final", "grown_all", "before_all"],
    );
    let inputs = [input_i64(&[], &[2]), input_bool(&[], &[true]), input_f32(&[1], &[1.0])];
    let message = failure(model, &inputs);
    assert!(message.contains("Inconsistent shape in loop output"), "{message}");
}
