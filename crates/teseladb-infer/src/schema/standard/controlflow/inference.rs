// Origin: e9419be1f880243de6bd6563b1e39eb39980b7709a56b2d71d126063eed86d70
// Origin: 32aa006bb7ae0e4dbfcbf546c437f3631d14096f2ccf245e0973da03bd65550f
// Origin: b043f026f42a15864db5886f9b830a9e0caa21146a87bb97477a2e033f95dfcd
// Origin: 704b13355d1afa6fbd0859a65481d5a978c05543da30334c8c63535a6a8ec5a0
//! The inference functions of the family `controlflow`, from its schemas of the format, version by version: `If`,
//! `Loop` and `Scan` infer their subgraphs with the types they give them and take the types of their outputs.

use crate::model::Graph;
use crate::shape::symbolic::{fail, fail_type, merge_dim, merge_shape};
use crate::shape::{DataPropagationFn, InferenceContext, InferenceFailure, InferenceFn, TypeInfo};
use crate::tensor::{DataType, Dim};

type Ctx<'c, 'a, 'g> = &'c mut InferenceContext<'a, 'g>;
type Res = Result<(), InferenceFailure>;

/// The inference function of a version of an operator of the family.
pub(super) fn inference(name: &str, since: i64) -> Option<InferenceFn> {
    let f: InferenceFn = match (name, since) {
        ("If", 1) => if_1,
        ("If", 11) => if_11,
        ("If", _) => if_13,
        ("Loop", _) => loop_,
        ("Scan", 8) => scan_8,
        ("Scan", _) => scan,
        _ => return None,
    };
    Some(f)
}

/// The family has no data propagation function.
pub(super) fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}

/// The subgraph of a graph attribute.
fn subgraph<'a>(ctx: &InferenceContext<'a, '_>, name: &str) -> Result<&'a Graph, InferenceFailure> {
    ctx.graph_attribute(name)
        .ok_or_else(|| fail_type(format!("Attribute {name} does not contain a graph.")))
}

/// The format's code of a type's kind: 1 for a tensor, 0 for none.
fn value_case(t: Option<&TypeInfo>) -> u8 {
    u8::from(t.is_some())
}

/// The types of the outputs of both branches of an `If`, checked against each other and the node.
fn branches(
    ctx: Ctx<'_, '_, '_>,
) -> Result<Vec<(Option<TypeInfo>, Option<TypeInfo>)>, InferenceFailure> {
    let then_graph = subgraph(ctx, "then_branch")?;
    let else_graph = subgraph(ctx, "else_branch")?;
    let then_out = ctx.infer_subgraph(then_graph, &[])?;
    let else_out = ctx.infer_subgraph(else_graph, &[])?;
    if then_out.len() != else_out.len() {
        return Err(fail_type(format!(
            "then_branch and else_branch produce different number of outputs. {} != {}",
            then_out.len(),
            else_out.len()
        )));
    }
    if then_out.len() != ctx.num_outputs() {
        return Err(fail_type(format!(
            "If node has {} but subgraphs produce {}",
            ctx.num_outputs(),
            then_out.len()
        )));
    }
    Ok(then_out.into_iter().zip(else_out).collect())
}

fn code(t: Option<DataType>) -> i32 {
    t.map_or(0, DataType::format_code)
}

fn if_1(ctx: Ctx<'_, '_, '_>) -> Res {
    for (i, (then, else_)) in branches(ctx)?.into_iter().enumerate() {
        if value_case(then.as_ref()) != value_case(else_.as_ref()) {
            return Err(fail_type(format!(
                "Mismatched type for output {i} then={} else={}",
                value_case(then.as_ref()),
                value_case(else_.as_ref())
            )));
        }
        let (Some(mut out), Some(e)) = (then, else_) else { continue };
        if out.elem != e.elem {
            return Err(fail_type(format!(
                "Mismatched tensor element type for output {i} then={} else={}",
                code(out.elem),
                code(e.elem)
            )));
        }
        if let Some(es) = &e.shape {
            match &mut out.shape {
                Some(os) => merge_shape(es, os)?,
                None => out.shape = Some(es.clone()),
            }
        }
        *ctx.output(i) = out;
    }
    Ok(())
}

/// The union of a shape into another: a different rank leaves no shape, a dimension that differs becomes unknown.
fn union_shape(source: Option<&[Dim]>, target: &mut Option<Vec<Dim>>) {
    let Some(t) = target else { return };
    let Some(s) = source else {
        *target = None;
        return;
    };
    if s.len() != t.len() {
        *target = None;
        return;
    }
    for (a, b) in s.iter().zip(t.iter_mut()) {
        if a != b {
            *b = Dim::Unknown;
        }
    }
}

fn if_11(ctx: Ctx<'_, '_, '_>) -> Res {
    for (i, (then, else_)) in branches(ctx)?.into_iter().enumerate() {
        if value_case(then.as_ref()) != value_case(else_.as_ref()) {
            return Err(fail_type(format!(
                "Mismatched type for output {i} then={} else={}",
                value_case(then.as_ref()),
                value_case(else_.as_ref())
            )));
        }
        let (Some(mut out), Some(e)) = (then, else_) else { continue };
        if out.elem != e.elem {
            return Err(fail_type(format!(
                "Mismatched tensor element type for output {i} then={} else={}",
                code(out.elem),
                code(e.elem)
            )));
        }
        union_shape(Some(e.shape.as_deref().unwrap_or_default()), &mut out.shape);
        *ctx.output(i) = out;
    }
    Ok(())
}

fn if_13(ctx: Ctx<'_, '_, '_>) -> Res {
    let type_name = |t: Option<DataType>| {
        t.map_or_else(|| "tensor(undefined)".to_string(), DataType::type_string)
    };
    for (i, (then, else_)) in branches(ctx)?.into_iter().enumerate() {
        if value_case(then.as_ref()) != value_case(else_.as_ref()) {
            return Err(fail_type(format!(
                "Mismatched type: inferred={} declared={}",
                value_case(else_.as_ref()),
                value_case(then.as_ref())
            )));
        }
        let (Some(mut out), Some(e)) = (then, else_) else { continue };
        if out.elem != e.elem {
            return Err(fail_type(format!(
                "Mismatched tensor element type: inferred={} declared={}",
                type_name(e.elem),
                type_name(out.elem)
            )));
        }
        union_shape(e.shape.as_deref(), &mut out.shape);
        *ctx.output(i) = out;
    }
    Ok(())
}

/// Sets the element type of an output from a subgraph's, checking it against the one it has.
fn elem_with_validation(ctx: Ctx<'_, '_, '_>, from: Option<&TypeInfo>, o: usize) -> Res {
    let from = from.ok_or_else(|| fail_type("Input type was null"))?;
    let elem = from
        .elem
        .ok_or_else(|| fail_type("Element type of tensor or sparse tensor input was unknown"))?;
    match ctx.output(o).elem {
        Some(e) if e != elem => Err(fail_type(format!(
            "Input element type of {} does not match existing output type of {}",
            elem.format_code(),
            e.format_code()
        ))),
        _ => ctx.set_elem(o, elem),
    }
}

/// Merges a shape into output `o` as the format's `mergeInShapeInfo` does.
fn merge_into_output(ctx: Ctx<'_, '_, '_>, shape: &[Dim], o: usize) -> Res {
    match &mut ctx.output(o).shape {
        Some(target) => merge_shape(shape, target),
        target @ None => {
            *target = Some(shape.to_vec());
            Ok(())
        }
    }
}

fn loop_(ctx: Ctx<'_, '_, '_>) -> Res {
    let n = ctx.num_inputs();
    let state_vars = n.saturating_sub(2);
    let mut sub_inputs = vec![Some(TypeInfo { elem: Some(DataType::I64), shape: None })];
    sub_inputs.push(ctx.input_type(1).cloned());
    for i in 2..n {
        ctx.propagate_elem(i, i - 2)?;
        sub_inputs.push(ctx.input_type(i).map(|t| TypeInfo { elem: t.elem, shape: None }));
    }
    let body = subgraph(ctx, "body")?;
    let outputs = ctx.infer_subgraph(body, &sub_inputs)?;
    if outputs.is_empty() {
        return Ok(());
    }
    let num_outputs = ctx.num_outputs();
    if outputs.len() != num_outputs + 1 {
        return Err(fail_type(format!(
            "Graph attribute inferencing returned type information for {} outputs. Expected {}",
            outputs.len(),
            num_outputs + 1
        )));
    }
    for i in 0..num_outputs {
        let out = outputs[i + 1].as_ref();
        if out.is_none() {
            return Err(fail_type(format!(
                "Loop 'body' subgraph outputs should all be tensors or sequences or optionals, but output {i} was 0"
            )));
        }
        elem_with_validation(ctx, out, i)?;
        if i >= state_vars
            && let Some(shape) = out.and_then(|t| t.shape.as_ref())
        {
            let mut with_iterations = vec![Dim::Unknown];
            with_iterations.extend(shape.iter().cloned());
            merge_into_output(ctx, &with_iterations, i)?;
        }
    }
    Ok(())
}

/// A count of an attribute as a size, as the format's `narrow` takes it.
fn narrow(v: i64) -> Result<usize, InferenceFailure> {
    usize::try_from(v)
        .map_err(|_| fail(format!("narrow: value {v} cannot be represented in target type")))
}

fn negative_axis(attribute: &str, axis: i64, rank: usize) -> Result<usize, InferenceFailure> {
    let r = i64::try_from(rank).unwrap_or(i64::MAX);
    if -r > axis || axis >= r {
        return Err(fail(format!(
            "{attribute} axis value {axis} is invalid for a tensor of rank {rank}"
        )));
    }
    Ok(usize::try_from(if axis >= 0 { axis } else { axis + r }).unwrap_or(0))
}

fn axes_attribute(
    ctx: &InferenceContext<'_, '_>,
    name: &str,
    count: usize,
    what: &str,
) -> Result<Vec<i64>, InferenceFailure> {
    match ctx.attr_ints(name) {
        Some(a) if a.len() != count => Err(fail(format!(
            "Number of {what} axes specified ({}) is not equal to number of {what}s ({count}).",
            a.len()
        ))),
        Some(a) => Ok(a),
        None => Ok(vec![0; count]),
    }
}

fn scan(ctx: Ctx<'_, '_, '_>) -> Res {
    let n = ctx.num_inputs();
    let scan_inputs = narrow(ctx.required_int("num_scan_inputs")?)?;
    let state_vars = n.saturating_sub(scan_inputs);
    let num_outputs = ctx.num_outputs();
    let scan_outputs = num_outputs.saturating_sub(state_vars);
    let axes = axes_attribute(ctx, "scan_input_axes", scan_inputs, "scan input")?;
    let output_axes = axes_attribute(ctx, "scan_output_axes", scan_outputs, "scan output")?;
    let mut sub_inputs = Vec::with_capacity(n);
    let mut sequence_len = Dim::Unknown;
    for i in 0..n {
        let Some(t) = ctx.input_type(i).cloned() else {
            return Err(fail_type(format!("Scan input {i} was not a tensor.")));
        };
        if i < state_vars {
            ctx.propagate_elem(i, i)?;
            if t.shape.is_some() {
                ctx.propagate_shape(i, i);
            }
            sub_inputs.push(Some(t));
        } else if let Some(shape) = &t.shape {
            let axis = negative_axis("scan_input_axes", axes[i - state_vars], shape.len())?;
            merge_dim(&shape[axis], &mut sequence_len, 1)?;
            let mut s = shape.clone();
            s.remove(axis);
            sub_inputs.push(Some(TypeInfo { elem: t.elem, shape: Some(s) }));
        } else {
            sub_inputs.push(Some(t));
        }
    }
    let body = subgraph(ctx, "body")?;
    let outputs = ctx.infer_subgraph(body, &sub_inputs)?;
    if outputs.is_empty() {
        return Ok(());
    }
    if outputs.len() != num_outputs {
        return Err(fail_type(format!(
            "Graph attribute inferencing returned type information for {} outputs. Expected {num_outputs}",
            outputs.len()
        )));
    }
    for (i, out) in outputs.iter().enumerate() {
        let Some(out) = out else {
            return Err(fail_type(format!(
                "Scan 'body' subgraph outputs should all be tensors but output {i} was not"
            )));
        };
        if i < state_vars {
            if let Some(shape) = &out.shape {
                merge_into_output(ctx, shape, i)?;
            }
        } else {
            if let Some(e) = out.elem {
                ctx.set_elem(i, e)?;
            }
            if let Some(shape) = &out.shape {
                let axis = negative_axis(
                    "scan_output_axes",
                    output_axes[i - state_vars],
                    shape.len() + 1,
                )?;
                let mut s = shape[..axis].to_vec();
                s.push(sequence_len.clone());
                s.extend(shape[axis..].iter().cloned());
                merge_into_output(ctx, &s, i)?;
            }
        }
    }
    Ok(())
}

fn scan_8(ctx: Ctx<'_, '_, '_>) -> Res {
    let n = ctx.num_inputs();
    let scan_inputs = narrow(ctx.required_int("num_scan_inputs")?)?;
    let state_vars = n.saturating_sub(1 + scan_inputs);
    let mut sub_inputs = Vec::with_capacity(n);
    let (mut batch, mut sequence_len) = (Dim::Unknown, Dim::Unknown);
    for i in 1..n {
        let Some(t) = ctx.input_type(i).cloned() else {
            return Err(fail_type(format!("Scan input {i} was not a tensor.")));
        };
        if i - 1 < state_vars {
            ctx.propagate_elem(i, i - 1)?;
            match &t.shape {
                Some(shape) => {
                    ctx.propagate_shape(i, i - 1);
                    let s = shape.get(1..).unwrap_or_default().to_vec();
                    sub_inputs.push(Some(TypeInfo { elem: t.elem, shape: Some(s) }));
                }
                None => sub_inputs.push(Some(t)),
            }
        } else if let Some(shape) = &t.shape {
            let s = shape.get(2..).unwrap_or_default().to_vec();
            sub_inputs.push(Some(TypeInfo { elem: t.elem, shape: Some(s) }));
            if shape.len() > 2 {
                merge_dim(&shape[0], &mut batch, 0)?;
                merge_dim(&shape[1], &mut sequence_len, 1)?;
            }
        } else {
            sub_inputs.push(Some(t));
        }
    }
    let body = subgraph(ctx, "body")?;
    let outputs = ctx.infer_subgraph(body, &sub_inputs)?;
    if outputs.is_empty() {
        return Ok(());
    }
    let num_outputs = ctx.num_outputs();
    if outputs.len() != num_outputs {
        return Err(fail_type(format!(
            "Graph attribute inferencing returned type information for {} outputs. Expected {num_outputs}",
            outputs.len()
        )));
    }
    for (i, out) in outputs.iter().enumerate() {
        let Some(out) = out else {
            return Err(fail_type(format!(
                "Scan 'body' subgraph outputs should all be tensors but output {i} was not"
            )));
        };
        let is_state = i < state_vars;
        if !is_state && let Some(e) = out.elem {
            ctx.set_elem(i, e)?;
        }
        if let Some(shape) = &out.shape {
            let mut s = vec![batch.clone()];
            if !is_state {
                s.push(sequence_len.clone());
            }
            s.extend(shape.iter().cloned());
            merge_into_output(ctx, &s, i)?;
        }
    }
    Ok(())
}
