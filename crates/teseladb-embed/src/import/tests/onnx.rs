//! A writer of the graph format for the tests: the messages of the format's schema with the field numbers of the
//! pinned version, enough to build the graphs the importer reads.

/// Element type codes of the format.
pub const FLOAT: i64 = 1;
pub const INT32: i64 = 6;
pub const INT64: i64 = 7;
pub const FLOAT16: i64 = 10;
pub const BFLOAT16: i64 = 16;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn key(out: &mut Vec<u8>, field: u32, wire: u8) {
    varint(out, (u64::from(field) << 3) | u64::from(wire));
}

fn int(out: &mut Vec<u8>, field: u32, v: i64) {
    key(out, field, 0);
    varint(out, v as u64);
}

fn bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    key(out, field, 2);
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// A dimension of a declared shape.
#[derive(Clone, Copy)]
pub enum D {
    /// A fixed size.
    V(i64),
    /// A named size.
    P(&'static str),
}

/// A value with a tensor type of `elem` and shape `dims`.
pub fn value(name: &str, elem: i64, dims: &[D]) -> Vec<u8> {
    let mut shape = Vec::new();
    for d in dims {
        let mut dim = Vec::new();
        match d {
            D::V(v) => int(&mut dim, 1, *v),
            D::P(p) => bytes(&mut dim, 2, p.as_bytes()),
        }
        bytes(&mut shape, 1, &dim);
    }
    let mut tensor = Vec::new();
    int(&mut tensor, 1, elem);
    bytes(&mut tensor, 2, &shape);
    let mut ty = Vec::new();
    bytes(&mut ty, 1, &tensor);
    let mut out = Vec::new();
    bytes(&mut out, 1, name.as_bytes());
    bytes(&mut out, 2, &ty);
    out
}

/// A tensor with its elements little-endian in `raw_data`.
pub fn tensor(name: &str, elem: i64, dims: &[i64], raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for d in dims {
        int(&mut out, 1, *d);
    }
    int(&mut out, 2, elem);
    bytes(&mut out, 8, name.as_bytes());
    bytes(&mut out, 9, raw);
    out
}

/// A tensor whose elements are in a file of external data.
pub fn external_tensor(name: &str, elem: i64, dims: &[i64], entries: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for d in dims {
        int(&mut out, 1, *d);
    }
    int(&mut out, 2, elem);
    bytes(&mut out, 8, name.as_bytes());
    for (k, v) in entries {
        let mut entry = Vec::new();
        bytes(&mut entry, 1, k.as_bytes());
        bytes(&mut entry, 2, v.as_bytes());
        bytes(&mut out, 13, &entry);
    }
    int(&mut out, 14, 1);
    out
}

/// A float32 tensor.
pub fn floats(name: &str, dims: &[i64], values: &[f32]) -> Vec<u8> {
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    tensor(name, FLOAT, dims, &raw)
}

/// An int64 tensor.
pub fn ints(name: &str, dims: &[i64], values: &[i64]) -> Vec<u8> {
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    tensor(name, INT64, dims, &raw)
}

/// An attribute of one integer.
pub fn attr_int(name: &str, v: i64) -> Vec<u8> {
    let mut out = Vec::new();
    bytes(&mut out, 1, name.as_bytes());
    int(&mut out, 20, 2);
    int(&mut out, 3, v);
    out
}

/// An attribute of integers.
pub fn attr_ints(name: &str, v: &[i64]) -> Vec<u8> {
    let mut out = Vec::new();
    bytes(&mut out, 1, name.as_bytes());
    int(&mut out, 20, 7);
    for x in v {
        int(&mut out, 8, *x);
    }
    out
}

/// A node.
pub fn node(
    op: &str,
    domain: &str,
    name: &str,
    inputs: &[&str],
    outputs: &[&str],
    attributes: &[Vec<u8>],
) -> Vec<u8> {
    let mut out = Vec::new();
    for i in inputs {
        bytes(&mut out, 1, i.as_bytes());
    }
    for o in outputs {
        bytes(&mut out, 2, o.as_bytes());
    }
    bytes(&mut out, 3, name.as_bytes());
    bytes(&mut out, 4, op.as_bytes());
    for a in attributes {
        bytes(&mut out, 5, a);
    }
    if !domain.is_empty() {
        bytes(&mut out, 7, domain.as_bytes());
    }
    out
}

/// The parts of a graph.
#[derive(Clone, Default)]
pub struct Graph {
    pub nodes: Vec<Vec<u8>>,
    pub initializers: Vec<Vec<u8>>,
    pub inputs: Vec<Vec<u8>>,
    pub outputs: Vec<Vec<u8>>,
}

impl Graph {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for n in &self.nodes {
            bytes(&mut out, 1, n);
        }
        bytes(&mut out, 2, b"test_graph");
        for t in &self.initializers {
            bytes(&mut out, 5, t);
        }
        for v in &self.inputs {
            bytes(&mut out, 11, v);
        }
        for v in &self.outputs {
            bytes(&mut out, 12, v);
        }
        out
    }
}

/// A function of the model.
pub fn function(
    name: &str,
    domain: &str,
    inputs: &[&str],
    outputs: &[&str],
    nodes: &[Vec<u8>],
    opsets: &[(&str, i64)],
) -> Vec<u8> {
    let mut out = Vec::new();
    bytes(&mut out, 1, name.as_bytes());
    for i in inputs {
        bytes(&mut out, 4, i.as_bytes());
    }
    for o in outputs {
        bytes(&mut out, 5, o.as_bytes());
    }
    for n in nodes {
        bytes(&mut out, 7, n);
    }
    for (d, v) in opsets {
        let mut o = Vec::new();
        bytes(&mut o, 1, d.as_bytes());
        int(&mut o, 2, *v);
        bytes(&mut out, 9, &o);
    }
    bytes(&mut out, 10, domain.as_bytes());
    out
}

/// A model of IR version 8 with its opsets, its graph and its functions.
pub fn model(opsets: &[(&str, i64)], graph: &Graph, functions: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    int(&mut out, 1, 8);
    for (d, v) in opsets {
        let mut o = Vec::new();
        bytes(&mut o, 1, d.as_bytes());
        int(&mut o, 2, *v);
        bytes(&mut out, 8, &o);
    }
    bytes(&mut out, 7, &graph.encode());
    for f in functions {
        bytes(&mut out, 25, f);
    }
    out
}
