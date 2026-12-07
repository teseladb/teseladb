//! The checks of LinearAttention (026 T374): every shape, gate and head-count refusal of the kernel and of its
//! creation with its message, a node that leaves out a single input, and two equivalences without a reference: a β
//! of one value per token is the β repeated over the heads, and the output is linear in the scale (on the path of
//! the matrix product too, where a scale of 1 is skipped).

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, uniform};

/// A node of LinearAttention: its attributes and the shapes of its inputs, `None` for one left out.
#[derive(Clone)]
struct Node {
    rule: &'static str,
    q_heads: i64,
    kv_heads: i64,
    scale: f32,
    state_window: Option<i64>,
    query: Vec<usize>,
    key: Option<Vec<usize>>,
    value: Vec<usize>,
    past: Option<Vec<usize>>,
    decay: Option<Vec<usize>>,
    beta: Option<Vec<usize>>,
    /// The values of β, random when `None`.
    beta_values: Option<Vec<f32>>,
}

/// One batch of 2 tokens, 2 heads of 2 for the query, key and value, the linear rule.
fn base() -> Node {
    Node {
        rule: "linear",
        q_heads: 2,
        kv_heads: 2,
        scale: 0.5,
        state_window: None,
        query: vec![1, 2, 4],
        key: Some(vec![1, 2, 4]),
        value: vec![1, 2, 4],
        past: None,
        decay: None,
        beta: None,
        beta_values: None,
    }
}

fn input(t: &mut OpTester, dims: Option<&[usize]>, seed: u64) {
    match dims {
        Some(dims) => {
            let n = dims.iter().product();
            t.add_input::<f32>(dims, &uniform(seed, n, 0.0, 0.5));
        }
        None => {
            t.add_optional_input_edge::<f32>();
        }
    }
}

fn tester(n: &Node) -> OpTester {
    let mut t = OpTester::with_domain("LinearAttention", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_string("update_rule", n.rule);
    t.add_attribute_float("scale", n.scale);
    t.add_attribute_int("q_num_heads", n.q_heads);
    t.add_attribute_int("kv_num_heads", n.kv_heads);
    if let Some(window) = n.state_window {
        t.add_attribute_int("state_window", window);
    }
    input(&mut t, Some(&n.query), 1);
    input(&mut t, n.key.as_deref(), 2);
    input(&mut t, Some(&n.value), 3);
    input(&mut t, n.past.as_deref(), 4);
    input(&mut t, n.decay.as_deref(), 5);
    match (&n.beta, &n.beta_values) {
        (Some(dims), Some(values)) => {
            t.add_input::<f32>(dims, values);
        }
        (beta, _) => input(&mut t, beta.as_deref(), 6),
    }
    t.add_output::<f32>(&[1], &[0.0]);
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

fn outputs(n: &Node) -> Vec<Vec<f32>> {
    let result = tester(n).outputs();
    let outputs = result.unwrap_or_else(|e| panic!("{e}"));
    outputs.iter().map(|o| o.as_slice::<f32>().unwrap().to_vec()).collect()
}

fn refused(n: &Node, message: &str) {
    match tester(n).outputs() {
        Err(e) => assert!(e.contains(message), "expected {message:?}, got {e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

#[test]
fn the_kernel_refuses_shapes_that_do_not_fit() {
    let cases: Vec<(Node, &str)> = vec![
        (Node { query: vec![2, 4], ..base() }, "query must be 3D [B, T, H*D], got 2D"),
        (Node { key: Some(vec![2, 4]), ..base() }, "key and value must be 3D"),
        (Node { value: vec![2, 4], ..base() }, "key and value must be 3D"),
        (Node { key: Some(vec![2, 2, 4]), ..base() }, "batch size mismatch"),
        (Node { value: vec![2, 2, 4], ..base() }, "batch size mismatch"),
        (Node { key: Some(vec![1, 3, 4]), ..base() }, "sequence length mismatch"),
        (Node { value: vec![1, 3, 4], ..base() }, "sequence length mismatch"),
        (
            Node { query: vec![1, 2, 5], ..base() },
            "query hidden size must be divisible by q_num_heads",
        ),
        (Node { query: vec![1, 2, 0], ..base() }, "key hidden size must be divisible by d_k"),
        (Node { key: Some(vec![1, 2, 3]), ..base() }, "key hidden size must be divisible by d_k"),
        (
            Node { value: vec![1, 2, 3], ..base() },
            "value hidden size must be divisible by kv_num_heads",
        ),
        (
            Node { past: Some(vec![1, 2, 2, 3]), ..base() },
            "Input 'past_state' is expected to have shape [1, 2, 2, 2], got [1, 2, 2, 3]",
        ),
    ];
    for (node, message) in &cases {
        refused(node, message);
    }
}

#[test]
fn the_kernel_refuses_head_counts_that_do_not_group() {
    let cases: Vec<(Node, &str)> = vec![
        (
            Node { q_heads: 3, query: vec![1, 2, 6], ..base() },
            "q_num_heads must be divisible by kv_num_heads",
        ),
        (
            Node { kv_heads: 3, value: vec![1, 2, 6], key: Some(vec![1, 2, 6]), ..base() },
            "kv_num_heads must be divisible by q_num_heads (inverse GQA)",
        ),
        (
            Node { key: Some(vec![1, 2, 6]), ..base() },
            "kv_num_heads must be divisible by n_k_heads",
        ),
        (
            Node { key: Some(vec![1, 2, 0]), ..base() },
            "kv_num_heads must be divisible by n_k_heads",
        ),
    ];
    for (node, message) in &cases {
        refused(node, message);
    }
}

#[test]
fn the_kernel_refuses_gates_that_are_missing_or_do_not_fit() {
    let gated = || Node { rule: "gated", decay: Some(vec![1, 2, 2]), ..base() };
    let delta = || Node { rule: "delta", beta: Some(vec![1, 2, 2]), ..base() };
    let cases: Vec<(Node, &str)> = vec![
        (Node { decay: None, ..gated() }, "decay input is required for update_rule=gated"),
        (Node { beta: None, ..delta() }, "beta input is required for update_rule=delta"),
        (
            Node { decay: Some(vec![2, 2]), ..gated() },
            "decay must be rank 3 (B, T, ...), got rank 2",
        ),
        (
            Node { decay: Some(vec![2, 2, 2]), ..gated() },
            "decay dims 0/1 must match (B=1, T=2), got (2, 2)",
        ),
        (
            Node { decay: Some(vec![1, 3, 2]), ..gated() },
            "decay dims 0/1 must match (B=1, T=2), got (1, 3)",
        ),
        (Node { decay: Some(vec![1, 2, 3]), ..gated() }, "decay last dim must be H_kv or H_kv*d_k"),
        (Node { beta: Some(vec![2, 2]), ..delta() }, "beta must be rank 3 (B, T, ...), got rank 2"),
        (
            Node { beta: Some(vec![2, 2, 2]), ..delta() },
            "beta dims 0/1 must match (B=1, T=2), got (2, 2)",
        ),
        (
            Node { beta: Some(vec![1, 3, 2]), ..delta() },
            "beta dims 0/1 must match (B=1, T=2), got (1, 3)",
        ),
        (Node { beta: Some(vec![1, 2, 3]), ..delta() }, "beta last dim must be H_kv or 1"),
    ];
    for (node, message) in &cases {
        refused(node, message);
    }
}

#[test]
fn its_creation_refuses_an_unknown_rule_and_a_window_of_states() {
    refused(
        &Node { rule: "bogus", ..base() },
        "update_rule must be one of: linear, gated, delta, gated_delta",
    );
    refused(
        &Node { state_window: Some(1), ..base() },
        "CPU LinearAttention does not support state_window > 0 (CUDA EP only)",
    );
    refused(&Node { state_window: Some(-1), ..base() }, "state_window must be in [0, 8], got -1");
}

/// The schema marks the key single, so a session refuses the node before the kernel; the kernel on its own
/// refuses it too.
#[test]
fn a_node_without_its_key_is_refused() {
    refused(&Node { key: None, ..base() }, "required input 1 is missing");
}

/// A β of `(B, T, 1)` is the β of each token for every head of the values.
#[test]
fn a_beta_per_token_is_the_beta_repeated_over_the_heads() {
    let delta = |dims: Vec<usize>, values: Vec<f32>| Node {
        rule: "delta",
        beta: Some(dims),
        beta_values: Some(values),
        ..base()
    };
    let per_head = outputs(&delta(vec![1, 2, 2], vec![0.25, 0.25, 0.75, 0.75]));
    let per_token = outputs(&delta(vec![1, 2, 1], vec![0.25, 0.75]));
    assert_eq!(per_head, per_token);
}

/// The output is the scale times `q_tᵀ S` and the state does not depend on the scale, on the loops (`d_k · d_v`
/// under 4096) and on the matrix product (64 × 64).
#[test]
fn the_output_is_linear_in_the_scale_on_both_paths() {
    for (dk, rule) in [(2usize, "gated_delta"), (64, "gated_delta"), (64, "linear")] {
        let hidden = dk;
        let node = Node {
            rule,
            q_heads: 1,
            kv_heads: 1,
            query: vec![1, 2, hidden],
            key: Some(vec![1, 2, hidden]),
            value: vec![1, 2, hidden],
            decay: Some(vec![1, 2, 1]),
            beta: Some(vec![1, 2, 1]),
            ..base()
        };
        let one = outputs(&Node { scale: 1.0, ..node.clone() });
        let half = outputs(&Node { scale: 0.5, ..node });
        for (i, (&o, &h)) in one[0].iter().zip(&half[0]).enumerate() {
            assert!((0.5 * o - h).abs() <= 1e-6 * o.abs().max(1.0), "dk {dk} {rule} output {i}");
        }
        assert_eq!(one[1], half[1], "dk {dk} {rule}: the state");
    }
}
