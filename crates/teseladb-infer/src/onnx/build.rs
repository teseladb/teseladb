//! Builders of files of the format for the tests: each function writes one message with the wire writer.

use super::wire::Writer;

/// Codes of the format's element types used by the tests.
pub(crate) const FLOAT: i32 = 1;
pub(crate) const UINT8: i32 = 2;
pub(crate) const INT8: i32 = 3;
pub(crate) const INT32: i32 = 6;
pub(crate) const INT64: i32 = 7;
pub(crate) const STRING: i32 = 8;
pub(crate) const BOOL: i32 = 9;
pub(crate) const FLOAT16: i32 = 10;
pub(crate) const DOUBLE: i32 = 11;
pub(crate) const UINT64: i32 = 13;
pub(crate) const BFLOAT16: i32 = 16;

/// Location of a tensor's data outside the file.
pub(crate) const EXTERNAL: i64 = 1;

pub(crate) fn opset(domain: &str, version: i64) -> Writer {
    let mut w = Writer::new();
    w.string(1, domain).int(2, version);
    w
}

/// A type of a dense tensor with a fixed shape.
pub(crate) fn tensor_type(elem: i32, dims: &[i64]) -> Writer {
    let mut shape = Writer::new();
    for &d in dims {
        let mut dim = Writer::new();
        dim.int(1, d);
        shape.message(1, &dim);
    }
    let mut t = Writer::new();
    t.int(1, i64::from(elem)).message(2, &shape);
    let mut ty = Writer::new();
    ty.message(1, &t);
    ty
}

/// A type of a dense tensor with named dimensions (`Some`) and fixed ones (`None` takes the size).
pub(crate) fn tensor_type_symbolic(elem: i32, dims: &[(Option<&str>, i64)]) -> Writer {
    let mut shape = Writer::new();
    for &(param, d) in dims {
        let mut dim = Writer::new();
        match param {
            Some(p) => dim.string(2, p),
            None => dim.int(1, d),
        };
        shape.message(1, &dim);
    }
    let mut t = Writer::new();
    t.int(1, i64::from(elem)).message(2, &shape);
    let mut ty = Writer::new();
    ty.message(1, &t);
    ty
}

pub(crate) fn value_info(name: &str, elem: i32, dims: &[i64]) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).message(2, &tensor_type(elem, dims));
    w
}

pub(crate) fn node(op: &str, inputs: &[&str], outputs: &[&str]) -> Writer {
    let mut w = Writer::new();
    for i in inputs {
        w.string(1, i);
    }
    for o in outputs {
        w.string(2, o);
    }
    w.string(4, op);
    w
}

/// A tensor with its elements in `raw_data`.
pub(crate) fn tensor_raw(name: &str, elem: i32, dims: &[i64], raw: &[u8]) -> Writer {
    let mut w = Writer::new();
    w.packed_ints(1, dims).int(2, i64::from(elem)).string(8, name).bytes(9, raw);
    w
}

/// A float tensor with its elements in `float_data`.
pub(crate) fn tensor_floats(name: &str, dims: &[i64], values: &[f32]) -> Writer {
    let mut w = Writer::new();
    w.packed_ints(1, dims).int(2, i64::from(FLOAT)).packed_floats(4, values).string(8, name);
    w
}

/// A tensor with its elements outside the file.
pub(crate) fn tensor_external(
    name: &str,
    elem: i32,
    dims: &[i64],
    entries: &[(&str, &str)],
) -> Writer {
    let mut w = Writer::new();
    w.packed_ints(1, dims).int(2, i64::from(elem)).string(8, name);
    for (k, v) in entries {
        let mut e = Writer::new();
        e.string(1, k).string(2, v);
        w.message(13, &e);
    }
    w.int(14, EXTERNAL);
    w
}

pub(crate) fn attr_float(name: &str, v: f32) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 1).float(2, v);
    w
}

pub(crate) fn attr_int(name: &str, v: i64) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 2).int(3, v);
    w
}

pub(crate) fn attr_string(name: &str, v: &str) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 3).string(4, v);
    w
}

pub(crate) fn attr_tensor(name: &str, t: &Writer) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 4).message(5, t);
    w
}

pub(crate) fn attr_graph(name: &str, g: &Writer) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 5).message(6, g);
    w
}

pub(crate) fn attr_floats(name: &str, v: &[f32]) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 6).packed_floats(7, v);
    w
}

pub(crate) fn attr_ints(name: &str, v: &[i64]) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 7).packed_ints(8, v);
    w
}

pub(crate) fn attr_strings(name: &str, v: &[&str]) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 8);
    for s in v {
        w.string(9, s);
    }
    w
}

pub(crate) fn attr_tensors(name: &str, v: &[Writer]) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 9);
    for t in v {
        w.message(10, t);
    }
    w
}

pub(crate) fn attr_graphs(name: &str, v: &[Writer]) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 10);
    for g in v {
        w.message(11, g);
    }
    w
}

pub(crate) fn attr_type(name: &str, t: &Writer) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 13).message(14, t);
    w
}

pub(crate) fn attr_types(name: &str, v: &[Writer]) -> Writer {
    let mut w = Writer::new();
    w.string(1, name).int(20, 14);
    for t in v {
        w.message(15, t);
    }
    w
}

/// A graph from its nodes, weights, inputs and outputs.
pub(crate) fn graph(
    name: &str,
    nodes: &[Writer],
    initializers: &[Writer],
    inputs: &[Writer],
    outputs: &[Writer],
) -> Writer {
    let mut w = Writer::new();
    for n in nodes {
        w.message(1, n);
    }
    w.string(2, name);
    for t in initializers {
        w.message(5, t);
    }
    for i in inputs {
        w.message(11, i);
    }
    for o in outputs {
        w.message(12, o);
    }
    w
}

/// A model of an IR version with its opsets and its graph.
pub(crate) fn model(ir_version: i64, opsets: &[Writer], graph: &Writer) -> Writer {
    let mut w = Writer::new();
    w.int(1, ir_version).string(2, "teseladb-tests");
    for o in opsets {
        w.message(8, o);
    }
    w.message(7, graph);
    w
}

/// The graph `sum = Add(x, y)` over float tensors of shape 3x4x5, in `domain` (`None` writes no domain).
pub(crate) fn simple_add_graph(domain: Option<&str>) -> Writer {
    let mut add = node("Add", &["x", "y"], &["sum"]);
    if let Some(d) = domain {
        add.string(7, d);
    }
    graph(
        "add",
        &[add],
        &[],
        &[value_info("x", FLOAT, &[3, 4, 5]), value_info("y", FLOAT, &[3, 4, 5])],
        &[value_info("sum", FLOAT, &[3, 4, 5])],
    )
}

/// A function of the model.
pub(crate) fn function(
    domain: &str,
    name: &str,
    inputs: &[&str],
    outputs: &[&str],
    nodes: &[Writer],
    opsets: &[Writer],
) -> Writer {
    let mut w = Writer::new();
    w.string(1, name);
    for i in inputs {
        w.string(4, i);
    }
    for o in outputs {
        w.string(5, o);
    }
    for n in nodes {
        w.message(7, n);
    }
    for o in opsets {
        w.message(9, o);
    }
    w.string(10, domain);
    w
}

/// Little-endian bytes of floats.
pub(crate) fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
