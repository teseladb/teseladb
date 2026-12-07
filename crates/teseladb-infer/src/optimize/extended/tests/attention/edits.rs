//! Edits of one value of the GPT graphs the attention fusion takes, past what the one-change copies of the mutation
//! sweep reach: a shape of the reshapes to the heads with another value at one place, a slice that ends before the
//! open end, a mask that is not square or not of bytes or single precision, and a `Shape` that starts past the
//! first axis. Each refuses the fusion (026 T374).

use super::*;

type Case = (Graph, Vec<Weight<'static>>);

fn gpt_graphs() -> [fn() -> Case; 5] {
    [
        graphs::gpt2_one_layer,
        graphs::gpt2_past_one_layer,
        graphs::gpt2_past_mask_one_layer,
        graphs::attention_past_unidir,
        graphs::attention_past_no_unidir,
    ]
}

/// Whether the attention fusion, run once, fuses the graph.
fn fuses(mut g: Graph, mut w: Vec<Weight<'static>>) -> bool {
    apply_transformers(&[&AttentionFusion], &mut g, &mut w, STEPS).expect("the fusion applies");
    count(&g, &contrib("Attention")) > 0
}

fn i64_values(w: &Weight<'_>) -> Option<Vec<i64>> {
    (w.dtype == DataType::I64)
        .then(|| w.data.as_chunks::<8>().0.iter().map(|c| i64::from_le_bytes(*c)).collect())
}

fn i64_bytes(values: &[i64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// For each graph, each weight of integers edited by `edit` into each of the values it gives refuses the fusion;
/// how many edits there were.
fn refused_weight_edits(edit: impl Fn(&[i64]) -> Vec<Vec<i64>>) -> usize {
    let mut edits = 0;
    for build in gpt_graphs() {
        let (g, w) = build();
        assert!(fuses(g.clone(), w.clone()), "{}", g.name);
        for (k, weight) in w.iter().enumerate() {
            let Some(values) = i64_values(weight) else { continue };
            for edited in edit(&values) {
                let mut w2 = w.clone();
                w2[k].dims = vec![edited.len()];
                w2[k].data = i64_bytes(&edited).into();
                let name = &weight.name;
                assert!(!fuses(g.clone(), w2), "{}: {name} {values:?} as {edited:?}", g.name);
                edits += 1;
            }
        }
    }
    edits
}

#[test]
fn a_reshape_to_other_heads_is_refused() {
    let edits = refused_weight_edits(|v| match *v {
        [0, 0, n, h] => vec![
            vec![0, 5, n, h],
            vec![0, 0, 0, h],
            vec![0, 0, 99, h],
            vec![0, 0, n + 1, h],
            vec![0, 0, n, 7],
            vec![0, 0, n],
        ],
        [0, 0, -1] => vec![vec![0, 0, 5]],
        _ => vec![],
    });
    assert!(edits >= 5 * 7, "{edits}");
}

#[test]
fn a_slice_that_ends_before_the_open_end_is_refused() {
    // The ends of the slices of the q·k shapes are not checked: only those of the matched subgraphs refuse.
    let refused = gpt_graphs()
        .into_iter()
        .map(|build| {
            let (g, w) = build();
            (0..w.len())
                .filter(|&k| i64_values(&w[k]).is_some_and(|v| v == [i64::MAX]))
                .filter(|&k| {
                    let mut w2 = w.clone();
                    w2[k].data = i64_bytes(&[5]).into();
                    !fuses(g.clone(), w2)
                })
                .count()
        })
        .sum::<usize>();
    assert!(refused >= 5, "{refused}");
}

/// The mask of the unidirectional graph, its value and its weight edited by `edit`, refuses the fusion.
fn refused_mask_edit(edit: impl Fn(&mut crate::model::Value, &mut Weight<'static>)) {
    let (mut g, mut w) = graphs::gpt2_one_layer();
    let mask = w.iter().position(|w| w.dims == [1, 1, 8, 8]).expect("the mask");
    let tensor = u32::try_from(mask).expect("an index");
    let init = g.initializers.iter().find(|i| i.tensor == tensor).expect("its initializer");
    let value = init.value as usize;
    edit(&mut g.values[value], &mut w[mask]);
    assert!(!fuses(g, w));
}

#[test]
fn a_mask_not_square_or_of_another_type_or_short_is_refused() {
    refused_mask_edit(|v, m| {
        m.dims = vec![1, 1, 4, 16];
        let ty = v.ty.as_mut().expect("a type");
        let dims = m.dims.iter().map(|&d| Dim::Value(d)).collect();
        ty.shape = Some(crate::tensor::SymbolicShape::new(dims).expect("a shape"));
    });
    refused_mask_edit(|_, m| m.dtype = DataType::I32);
    refused_mask_edit(|_, m| m.data = m.data[4..].to_vec().into());
}

#[test]
fn a_shape_of_part_of_the_input_is_refused() {
    let mut refused = 0;
    for build in gpt_graphs() {
        let (g, w) = build();
        for n in (0..g.nodes.len()).filter(|&n| g.nodes[n].op_type == "Shape") {
            let mut g2 = g.clone();
            g2.nodes[n].attributes.push(crate::model::Attribute {
                name: "start".to_string(),
                value: AttrValue::Int(1),
            });
            refused += usize::from(!fuses(g2, w.clone()));
        }
    }
    assert!(refused > 0);
}
