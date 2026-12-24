//! `fuzzystrmatch` against what the reference answers (`vectors/fuzzystrmatch.sql`).

use crate::common::{Library, int, text};
use teseladb_rel_core::ids::pg_type::{INT4OID, TEXTOID};
use teseladb_rel_ext::fuzzystrmatch::EXTENSION;

const VECTORS: &str = include_str!("vectors/fuzzystrmatch.tsv");

#[test]
fn every_word_gives_what_the_reference_answers() {
    let mut library = Library::new(&EXTENSION);
    let mut seen = 0;
    for line in VECTORS.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [w, soundex, metaphone, primary, secondary, daitch, other, difference, rest @ ..] =
            fields.as_slice()
        else {
            panic!("{line}");
        };
        let [plain, weighed, within, weighed_within, n] = rest else { panic!("{line}") };
        let n: i32 = n.parse().unwrap();
        // The other word of the line is the one of this number.
        let m = 1 + (n * 7) % 2500;
        let costs = [int(n % 4), int(m % 3), int(n % 7)];
        let mut same = |name: &str, args: &[_], types: &[_], expected: &str| {
            assert_eq!(library.text(name, args, types), expected, "{name}: {line}");
        };
        same("soundex", &[text(w)], &[TEXTOID], soundex);
        same("metaphone", &[text(w), int(1 + n % 12)], &[TEXTOID, INT4OID], metaphone);
        same("dmetaphone", &[text(w)], &[TEXTOID], primary);
        same("dmetaphone_alt", &[text(w)], &[TEXTOID], secondary);
        same("daitch_mokotoff", &[text(w)], &[TEXTOID], daitch);
        let words = [text(w), text(other)];
        let with = |more: &[_]| [&words, more].concat();
        same("difference", &words, &[], difference);
        same("levenshtein", &words, &[], plain);
        same("levenshtein_with_costs", &with(&costs), &[], weighed);
        let max = int(n % 9 - 1);
        same("levenshtein_less_equal", &with(std::slice::from_ref(&max)), &[], within);
        let all = with(&[&costs[..], &[max]].concat());
        same("levenshtein_less_equal_with_costs", &all, &[], weighed_within);
        seen += 1;
    }
    assert_eq!(seen, 2500);
}

#[test]
fn the_arguments_out_of_range_are_errors() {
    let mut library = Library::new(&EXTENSION);
    let mut fails = |args: &[_]| library.call("metaphone", args, &[]).unwrap_err();
    let long = "a".repeat(256);
    let e = fails(&[text(&long), int(4)]);
    assert_eq!(e.message, "argument exceeds the maximum length of 255 bytes");
    let e = fails(&[text("a"), int(256)]);
    assert_eq!(e.message, "output exceeds the maximum length of 255 bytes");
    for none in [0, -1] {
        let e = fails(&[text("a"), int(none)]);
        assert_eq!((e.code.as_str(), &*e.message), ("2200F", "output cannot be empty string"));
    }
    assert_eq!(library.text("metaphone", &[text(""), int(0)], &[]), "");
}
