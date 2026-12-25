//! `vector` against what the reference answers (`vectors/vector.sql`).

use teseladb_rel_core::ids::pg_type::{
    BITOID, BOOLOID, BYTEAOID, CSTRINGARRAYOID, FLOAT4ARRAYOID, FLOAT8ARRAYOID, FLOAT8OID,
    INT4ARRAYOID, INT4OID, INT8ARRAYOID, NUMERICARRAYOID, OIDOID, VARBITOID,
};
use teseladb_rel_core::{Datum, Oid, SqlError, SqlResult, states};
use teseladb_rel_ext::vector::EXTENSION;

use crate::common::{Library, int, text};

const VECTORS: &str = include_str!("vectors/vector.tsv");

/// The types of the extension.
const OWN: [&str; 3] = ["vector", "halfvec", "sparsevec"];

/// How far a distance can be from that of the reference, which adds up in another order.
const TOLERANCE: f64 = 1e-6;

/// The length of a vector without numbers is written `0`.
#[test]
fn a_vector_of_zeros_has_a_length_without_sign() {
    let l = &mut Library::new(&EXTENSION);
    let empty = read(l, "sparsevec", "{}/2");
    let norm = l.call("sparsevec_l2_norm", &[Some(empty)], &[]);
    assert_eq!(shown(l, "float8", norm), "0");
}

/// A type of the server that the vectors name.
fn server_type(name: &str) -> Oid {
    match name {
        "bool" => BOOLOID,
        "int4" => INT4OID,
        "oid" => OIDOID,
        "float8" => FLOAT8OID,
        "bytea" => BYTEAOID,
        "varbit" => VARBITOID,
        "cstring[]" => CSTRINGARRAYOID,
        "int4[]" => INT4ARRAYOID,
        "float4[]" => FLOAT4ARRAYOID,
        "float8[]" => FLOAT8ARRAYOID,
        "numeric[]" => NUMERICARRAYOID,
        _ => panic!("the type {name}"),
    }
}

fn read(l: &mut Library, kind: &str, value: &str) -> Datum {
    if kind == "cstring" {
        return Datum::text(value);
    }
    if OWN.contains(&kind) {
        let args = [text(value), int(0), int(-1)];
        return l.call(&format!("{kind}_in"), &args, &[]).unwrap().unwrap();
    }
    l.read(server_type(kind), value)
}

fn shown(l: &mut Library, kind: &str, result: SqlResult<Option<Datum>>) -> String {
    match result {
        Ok(None) => "-".to_owned(),
        Ok(value) if OWN.contains(&kind) => {
            let written = l.call(&format!("{kind}_out"), &[value], &[]).unwrap().unwrap();
            written.as_str().unwrap().to_owned()
        }
        Ok(Some(value)) if kind == "bool" => value.as_bool().unwrap().to_string(),
        Ok(Some(value)) => l.write(server_type(kind), &value),
        Err(SqlError { code, message, fields, .. }) => {
            let code = code.as_str();
            let detail = fields.detail.map(|d| format!(" {d}")).unwrap_or_default();
            format!("ERROR {code} {message}{detail}")
        }
    }
}

/// Whether two results are the same but for how the numbers of a distance were rounded.
fn is_near(kind: &str, given: &str, expected: &str) -> bool {
    let [given, expected] = [given, expected].map(str::parse::<f64>);
    let (Ok(given), Ok(expected), "float8") = (given, expected, kind) else { return false };
    // The reference adds a product before it is rounded, so one that is too big can be lost next to an infinite sum.
    if given.is_nan() && expected.is_infinite() {
        return true;
    }
    (given - expected).abs() <= TOLERANCE * expected.abs().max(1.0)
}

#[test]
fn every_function_gives_what_the_reference_answers() {
    let l = &mut Library::new(&EXTENSION);
    let mut wrong = Vec::new();
    let mut count = 0;
    for line in VECTORS.lines() {
        let (call, expected) = line.split_once("\t=> ").unwrap_or_else(|| panic!("{line}"));
        let mut fields = call.split('\t');
        let (function, kind) = (fields.next().unwrap(), fields.next().unwrap());
        let args: Vec<Option<Datum>> = fields
            .map(|field| {
                let (kind, value) = field.split_once('=').unwrap();
                Some(read(l, kind, value))
            })
            .collect();
        let result = l.call(function, &args, &[]);
        let given = shown(l, kind, result);
        if given != expected && !is_near(kind, &given, expected) {
            wrong.push(format!("{line}\n    {given}"));
        }
        count += 1;
    }
    assert!(wrong.is_empty(), "{} of {count}:\n{}", wrong.len(), wrong.join("\n"));
    assert!(count > 2400, "{count}");
}

/// What a function that receives a message says of it.
fn received(l: &mut Library, kind: &str, message: &[u8], type_mod: i32) -> String {
    let args = [Some(Datum::bytes(message)), int(0), int(type_mod)];
    let result = l.call(&format!("{kind}_recv"), &args, &[]);
    shown(l, kind, result)
}

#[test]
fn the_messages_are_read_and_checked() {
    let l = &mut Library::new(&EXTENSION);
    for (kind, value) in [
        ("vector", "[1,-2.5,3e-40]"),
        ("halfvec", "[1,-2.5,6e-08]"),
        ("sparsevec", "{2:1.5,7:-3}/9"),
        ("sparsevec", "{}/4"),
    ] {
        let vector = read(l, kind, value);
        let sent = l.call(&format!("{kind}_send"), &[Some(vector)], &[]).unwrap().unwrap();
        let sent = sent.as_bytes().unwrap();
        let written = received(l, kind, sent, -1);
        let again = read(l, kind, value);
        assert_eq!(written, shown(l, kind, Ok(Some(again))));
        assert!(received(l, kind, sent, 1).contains("expected 1 dimensions, not"));
        for length in 0..sent.len() {
            assert!(received(l, kind, &sent[..length], -1).starts_with("ERROR"));
        }
        let longer = [sent, &[0]].concat();
        assert!(received(l, kind, &longer, -1).starts_with("ERROR"));
    }
    let words = |all: &[i32]| all.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
    let one = 1f32.to_bits() as i32;
    let infinity = f32::INFINITY.to_bits() as i32;
    for (kind, message, expected) in [
        ("vector", words(&[0]), "vector must have at least 1 dimension"),
        ("vector", words(&[0x1_0001, one]), "expected unused to be 0, not 1"),
        ("vector", words(&[0x7fff_0000]), "vector cannot have more than 16000 dimensions"),
        ("vector", words(&[0x1_0000, infinity]), "infinite value not allowed in vector"),
        ("halfvec", vec![0, 1, 0, 0, 0x7e, 0], "NaN not allowed in halfvec"),
        ("sparsevec", words(&[3, -1, 0]), "sparsevec cannot have negative number of elements"),
        ("sparsevec", words(&[1, 2, 0]), "sparsevec cannot have more elements than dimensions"),
        ("sparsevec", words(&[3, 0, 9]), "expected unused to be 0, not 9"),
        ("sparsevec", words(&[3, 1, 0, 3, one]), "sparsevec index out of bounds"),
        ("sparsevec", words(&[3, 1, 0, -1, one]), "sparsevec index out of bounds"),
        (
            "sparsevec",
            words(&[3, 2, 0, 1, 0, one, one]),
            "sparsevec indices must be in ascending order",
        ),
        (
            "sparsevec",
            words(&[3, 2, 0, 1, 1, one, one]),
            "sparsevec indices must not contain duplicates",
        ),
        (
            "sparsevec",
            words(&[3, 1, 0, 1, 0]),
            "binary representation of sparsevec cannot contain zero values",
        ),
        (
            "sparsevec",
            words(&[20_000, 16_001, 0]),
            "sparsevec cannot have more than 16000 non-zero elements",
        ),
    ] {
        let given = received(l, kind, &message, -1);
        assert!(given.ends_with(expected), "{given} instead of {expected}");
    }
}

#[test]
fn a_vector_has_no_more_dimensions_than_its_type() {
    let l = &mut Library::new(&EXTENSION);
    let zeros = |n: usize| vec!["0"; n].join(",");
    for kind in ["vector", "halfvec"] {
        let longest = read(l, kind, &format!("[{}]", zeros(16_000)));
        let one = read(l, kind, "[1]");
        let args = [text(&format!("[{}]", zeros(16_001))), int(0), int(-1)];
        let message = format!("{kind} cannot have more than 16000 dimensions");
        for (name, args) in [("concat", vec![Some(longest), Some(one)]), ("in", args.to_vec())] {
            let error = l.call(&format!("{kind}_{name}"), &args, &[]).unwrap_err();
            assert_eq!((error.code, &error.message), (states::PROGRAM_LIMIT_EXCEEDED, &message));
        }
        let long = read(l, "sparsevec", "{}/16001");
        let args = [Some(long), int(-1), Some(false.into())];
        let error = l.call(&format!("sparsevec_to_{kind}"), &args, &[]).unwrap_err();
        assert_eq!(error.message, message);
    }
    let elements = |value: &str| {
        let elements: Vec<String> = (1..=16_001).map(|i| format!("{i}:{value}")).collect();
        [text(&format!("{{{}}}/16001", elements.join(","))), int(0), int(-1)]
    };
    let error = l.call("sparsevec_in", &elements("1"), &[]).unwrap_err();
    assert_eq!(error.message, "sparsevec cannot have more than 16000 non-zero elements");
    let empty = l.call("sparsevec_in", &elements("0"), &[]);
    assert_eq!(shown(l, "sparsevec", empty), "{}/16001");
}

#[test]
fn only_an_array_of_numbers_becomes_a_vector() {
    let l = &mut Library::new(&EXTENSION);
    let array = l.read(INT8ARRAYOID, "{1,2}");
    for kind in OWN {
        let args = [Some(array.clone()), int(-1), Some(false.into())];
        let error = l.call(&format!("array_to_{kind}"), &args, &[]).unwrap_err();
        assert_eq!(error.message, "unsupported array type");
    }
    let bits = l.read(BITOID, "1");
    assert!(l.call("hamming_distance", &[Some(bits.clone()), Some(bits)], &[]).is_ok());
}
