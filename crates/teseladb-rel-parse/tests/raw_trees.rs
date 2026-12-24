//! The trees and the errors of 028 SC-001. `data/raw_trees.sql` has the statements that cover every pair of words of the
//! battery and one for each error, each after the hash of what this crate gives. The example `raw_trees` wrote it once
//! its trees, with their places, and its errors were those of the reference for the whole battery.

use teseladb_rel_nodes::{Node, to_text_with_locations};
use teseladb_rel_parse::{RawParseMode, raw_parse};
use teseladb_rel_testkit::Kit;

const CASES: &str = include_str!("data/raw_trees.sql");

/// FNV-1a of 64 bits.
fn hash(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3))
}

fn result(kit: &Kit, text: &str) -> String {
    match raw_parse(&kit.session, text, RawParseMode::Default) {
        Ok(list) => to_text_with_locations(&Node::List(list)),
        Err(e) => {
            let position = e.fields.position.map(|p| p.to_string()).unwrap_or_default();
            let hint = e.fields.hint.unwrap_or_default();
            let detail = e.fields.detail.unwrap_or_default();
            format!("{}\0{}\0{detail}\0{hint}\0{position}", e.code.as_str(), e.message)
        }
    }
}

#[test]
fn the_statements_of_the_battery_give_the_trees_of_the_reference() {
    let kit = Kit::new(&[]);
    let mut count = 0;
    for case in CASES.split("\n== ").map(|c| c.strip_prefix("== ").unwrap_or(c)) {
        let (expected, text) = case.split_once('\n').unwrap();
        let text = text.strip_suffix('\n').unwrap_or(text);
        let got = result(&kit, text);
        assert_eq!(u64::from_str_radix(expected, 16), Ok(hash(got.as_bytes())), "{text}\n{got}");
        count += 1;
    }
    assert!(count > 1_000, "{count}");
}
