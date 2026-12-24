//! `citext` against what the reference answers (`vectors/citext.sql`).

use crate::common::{Library, text};
use teseladb_rel_ext::citext::EXTENSION;

#[test]
fn every_pair_gives_what_the_reference_answers() {
    let mut library = Library::new(&EXTENSION);
    let lines: Vec<&str> = include_str!("vectors/citext.tsv").lines().collect();
    assert_eq!(lines.len(), 800);
    for line in lines {
        let fields: Vec<&str> = line.split('\t').collect();
        let [a, b, order, pattern, eq, lt, ge, pattern_le, smaller, larger] = fields[..] else {
            panic!("{line}");
        };
        let args = [text(a), text(b)];
        // The orders are those of the sign: how far apart the texts are is of the C library.
        for (name, expected) in [("citext_cmp", order), ("citext_pattern_cmp", pattern)] {
            let expected = expected.parse::<i32>().unwrap().signum().to_string();
            assert_eq!(library.text(name, &args, &[]), expected, "{name}: {line}");
        }
        for (name, expected, opposite) in [
            ("citext_eq", eq, "citext_ne"),
            ("citext_lt", lt, "citext_ge"),
            ("citext_ge", ge, "citext_lt"),
            ("citext_pattern_le", pattern_le, "citext_pattern_gt"),
        ] {
            let mut is = |name| library.call(name, &args, &[]).unwrap().unwrap().as_bool().unwrap();
            assert_eq!(is(name), expected == "1", "{name}: {line}");
            assert_eq!(is(opposite), expected == "0", "{opposite}: {line}");
        }
        assert_eq!(library.text("citext_smaller", &args, &[]), smaller, "{line}");
        assert_eq!(library.text("citext_larger", &args, &[]), larger, "{line}");
    }
}
