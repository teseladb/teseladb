//! The texts of the floating point numbers against those of the reference: `vectors/shortest.tsv` has numbers whose digits end
//! soon in binary, which are often half way between two texts, and others of any size, as the bytes that `float4send` and
//! `float8send` give.

use teseladb_rel_types::float::{format_f32, format_f64};

#[test]
fn a_number_has_the_text_that_the_reference_gives_it() {
    let mut wrong = Vec::new();
    for line in include_str!("vectors/shortest.tsv").lines() {
        let [kind, bits, expected] = line.split('\t').collect::<Vec<_>>()[..] else {
            panic!("{line}")
        };
        let bits = u64::from_str_radix(bits, 16).unwrap();
        let given = match kind {
            "float4" => format_f32(f32::from_bits(bits as u32), 1),
            _ => format_f64(f64::from_bits(bits), 1),
        };
        if given != expected {
            wrong.push(format!("{line} {given}"));
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}
