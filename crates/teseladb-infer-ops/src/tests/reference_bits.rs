//! The kernels whose rounding a quantized graph amplifies give the original's bits (026 T306, research.md R4): each
//! case of `testdata/reference_bits.txt`, pinned from the original's CPU kernels on the MLAS path of the nodes by
//! `embed/import/pin_bits.py` of the compatibility repository, runs here and must give every output value with the
//! same 32 bits.
//!
//! A line `case <name> <domain> <operator> <opset> <attributes>` opens a case, with `-` for the standard domain and
//! `contrib` for the original's own; `input <index> <name> <seed> <dims joined by x> <offset> <span>` gives an input
//! by the values [`values`] computes, as the pinning script does; `output <index> <dims joined by x> <hex of each
//! float32>` gives an output.

use teseladb_infer::tensor::Tensor;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

const PINNED: &str = include_str!("testdata/reference_bits.txt");
/// The file's name of the standard domain.
const STANDARD: &str = "-";
/// The file's name of the original's own domain.
const CONTRIB: &str = "contrib";
/// The multiplier of the hash of an element's index.
const MULTIPLIER: u64 = 2_654_435_761;
/// The distance between the indexes of two seeds.
const SEED_STRIDE: u64 = 1_000_003;
/// The hash's modulus.
const MODULUS: u64 = 1 << 32;

/// Element `i`: `u = ((seed * SEED_STRIDE + i) * MULTIPLIER mod 2^32) / 2^32`, then `offset + (u - 0.5) * span` in
/// `f64`, rounded once to `f32`.
fn values(seed: u64, count: usize, offset: f64, span: f64) -> Vec<f32> {
    (0..count as u64)
        .map(|i| {
            let unit = (((seed * SEED_STRIDE + i) * MULTIPLIER) % MODULUS) as f64 / MODULUS as f64;
            (offset + (unit - 0.5) * span) as f32
        })
        .collect()
}

/// One tensor of a case: its dimensions and its values.
struct Pinned {
    dims: Vec<usize>,
    values: Vec<f32>,
}

/// One case of the pinned file.
struct Case {
    name: String,
    domain: &'static str,
    op: &'static str,
    opset: i64,
    attributes: Vec<(String, String)>,
    inputs: Vec<Pinned>,
    outputs: Vec<Pinned>,
}

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

fn dims(text: &str) -> Vec<usize> {
    text.split('x').map(|d| d.parse().expect("a dimension")).collect()
}

fn input(fields: &[&str]) -> Pinned {
    let dims = dims(fields[1]);
    let count = dims.iter().product();
    let number = |i: usize| fields[i].parse::<f64>().expect("a number");
    let seed = fields[0].parse().expect("a seed");
    Pinned { values: values(seed, count, number(2), number(3)), dims }
}

fn output(fields: &[&str]) -> Pinned {
    let values = fields[1..]
        .iter()
        .map(|h| f32::from_bits(u32::from_str_radix(h, 16).expect("hex bits")))
        .collect();
    Pinned { dims: dims(fields[0]), values }
}

fn cases() -> Vec<Case> {
    let mut out: Vec<Case> = Vec::new();
    for line in PINNED.lines().filter(|l| !l.is_empty()) {
        let fields: Vec<&str> = line.split(' ').collect();
        match fields[0] {
            "case" => out.push(Case {
                name: fields[1].to_owned(),
                domain: match fields[2] {
                    STANDARD => "",
                    CONTRIB => ONNX_DOMAIN_CONTRIB,
                    other => panic!("domain {other}"),
                },
                op: leak(fields[3]),
                opset: fields[4].parse().expect("an opset"),
                attributes: fields[5]
                    .split(',')
                    .filter_map(|a| a.split_once('='))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect(),
                inputs: Vec::new(),
                outputs: Vec::new(),
            }),
            "input" => out.last_mut().expect("a case").inputs.push(input(&fields[3..])),
            "output" => out.last_mut().expect("a case").outputs.push(output(&fields[2..])),
            other => panic!("line of kind {other}"),
        }
    }
    out
}

/// The outputs the executor gives for `case`.
fn run(case: &Case) -> Vec<Tensor<'static>> {
    let mut test = OpTester::with_domain(case.op, case.opset, case.domain);
    for (name, value) in &case.attributes {
        match value.parse::<i64>() {
            Ok(v) => test.add_attribute_int(name, v),
            Err(_) => test.add_attribute_float(name, value.parse().expect("a float attribute")),
        };
    }
    for t in &case.inputs {
        test.add_input::<f32>(&t.dims, &t.values);
    }
    for t in &case.outputs {
        test.add_output::<f32>(&t.dims, &t.values);
    }
    test.outputs().unwrap_or_else(|e| panic!("{}: {e}", case.name))
}

/// The cases whose name starts with `prefix` and whose outputs differ in any bit, with how many values differ.
fn differing(prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    let all = cases();
    let chosen: Vec<&Case> = all.iter().filter(|c| c.name.starts_with(prefix)).collect();
    assert!(!chosen.is_empty(), "no pinned case starts with {prefix}");
    for case in chosen {
        for (i, (got, want)) in run(case).iter().zip(&case.outputs).enumerate() {
            let got = got.as_slice::<f32>().expect("float output");
            let ndiff =
                got.iter().zip(&want.values).filter(|(a, b)| a.to_bits() != b.to_bits()).count();
            if ndiff != 0 || got.len() != want.values.len() {
                out.push(format!(
                    "{} output {i}: {ndiff} of {} values differ",
                    case.name,
                    got.len()
                ));
            }
        }
    }
    out
}

#[test]
fn layer_normalization_gives_the_original_bits() {
    assert_eq!(differing("layer_norm"), Vec::<String>::new());
}

#[test]
fn rms_normalization_gives_the_original_bits() {
    assert_eq!(differing("rms_norm"), Vec::<String>::new());
}

#[test]
fn skip_layer_normalization_gives_the_original_bits() {
    assert_eq!(differing("skip_"), Vec::<String>::new());
}
