//! Fuzzing of the scanner and the grammar (027 FR-020, 028 FR-008): no text panics, whatever the mode, and what is read is
//! written and read again as the same tree.

use teseladb_rel_nodes::{Node, from_text, to_text};
use teseladb_rel_parse::{RawParseMode, raw_parse};
use teseladb_rel_testkit::{Kit, fuzz};

const CASES: &str = include_str!("data/raw_trees.sql");
const ROUNDS: u64 = 2_000;

#[test]
fn no_text_breaks_the_parser() {
    let cases = CASES.split("\n== ").filter_map(|c| c.split_once('\n'));
    let corpus: Vec<&str> = cases.map(|(_, text)| text).collect();
    let kit = Kit::new(&[]);
    fuzz::run(&corpus, ROUNDS, |bytes| {
        let text = String::from_utf8_lossy(bytes);
        for mode in [RawParseMode::Default, RawParseMode::TypeName, RawParseMode::PlpgsqlExpr] {
            let Ok(list) = raw_parse(&kit.session, &text, mode) else { continue };
            let tree = to_text(&Node::List(list));
            match from_text::<Node>(&tree) {
                Ok(again) => assert_eq!(to_text(&again), tree, "{text}"),
                // The reader counts the lists too, so its limit comes before that of the grammar.
                Err(e) => {
                    assert!(format!("{e:?}").contains("the tree is too deep"), "{e:?}: {text}")
                }
            }
        }
    });
}
