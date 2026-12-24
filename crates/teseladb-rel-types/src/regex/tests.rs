//! The tests of the reference for its regular expressions (029 FR-007), which `scripts/rel-regex-cases.py` writes in
//! `cases.tsv`.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
use teseladb_rel_core::{Oid, Session};
use teseladb_rel_testkit::Kit;

use super::{Inside, Prefix, Regex, RegexError, characters, compile, flags};
use crate::collation::locale;

const C_UTF8: Oid = Oid(811);

/// What separates the values of a row, and what is a null.
const SEPARATOR: &str = "\x01";
const NULL: &str = "\x02";

fn session<T>(body: impl FnOnce(&mut Session) -> T) -> T {
    body(&mut Kit::new(&[]).session)
}

fn unescape(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        out.push(match (c, if c == '\\' { chars.next() } else { None }) {
            (_, Some('n')) => '\n',
            (_, Some('t')) => '\t',
            (_, Some('r')) => '\r',
            (_, Some('b')) => '\x08',
            (_, Some('f')) => '\x0c',
            (_, Some('v')) => '\x0b',
            (_, Some(other)) => other,
            (c, None) => c,
        });
    }
    out
}

/// The options of a case.
struct Options {
    flags: u32,
    inside: Inside,
    is_global: bool,
    has_places: bool,
    /// The case also tells how much of the text could be the start of a match, which nothing asks for here.
    has_detail: bool,
    is_partial: bool,
}

fn options(given: &str) -> Options {
    let mut o = Options {
        flags: flags::ADVANCED,
        inside: Inside::default(),
        is_global: false,
        has_places: false,
        has_detail: false,
        is_partial: false,
    };
    for c in given.chars() {
        match c {
            '0' => o.has_places = true,
            '!' => o.is_partial = true,
            'c' => (o.is_partial, o.has_places, o.has_detail) = (true, true, true),
            't' => o.has_detail = true,
            'g' => o.is_global = true,
            '^' => o.inside.start = true,
            '$' => o.inside.end = true,
            'i' => o.flags |= flags::NO_CASE,
            'n' => o.flags |= flags::NEWLINE,
            'p' => o.flags = o.flags & !flags::NEWLINE_ANCHORS | flags::NEWLINE_STOPS,
            'w' => o.flags = o.flags & !flags::NEWLINE_STOPS | flags::NEWLINE_ANCHORS,
            'x' => o.flags |= flags::EXPANDED,
            'a' => o.flags |= flags::ADVANCED_FEATURES,
            'b' => o.flags &= !flags::ADVANCED,
            'e' => o.flags = o.flags & !flags::ADVANCED | flags::EXTENDED,
            'q' => o.flags = o.flags & !flags::ADVANCED | flags::QUOTE,
            'o' => o.flags |= flags::NO_GROUPS,
            // The first and the last one change the expression; the others are debugging or notes on it.
            's' | '-' | '*' | '%' | 'A'..='Z' | '+' => {}
            _ => panic!("option {c}"),
        }
    }
    o
}

/// The rows of a case: the number of groups and each match.
fn run(
    s: &mut Session,
    (pattern, text): (&str, &str),
    o: &Options,
    collation: Oid,
) -> Result<Vec<String>, RegexError> {
    let locale = locale(s, collation)?;
    let regex = compile(s, &characters(pattern), o.flags, locale)?;
    let text = characters(text);
    let show = |place: &Option<(usize, usize)>| match (place, o.has_places) {
        (Some((from, to)), true) => format!("{from} {}", *to as i64 - 1),
        (Some((from, to)), false) => {
            text[*from..*to].iter().copied().filter_map(char::from_u32).collect()
        }
        (None, true) => "-1 -1".to_owned(),
        (None, false) => NULL.to_owned(),
    };
    let mut rows = vec![regex.groups().to_string()];
    let mut from = 0;
    while let Some(places) = regex.find_with(s, &text, from, regex.groups() + 1, o.inside)? {
        rows.push(places.iter().map(show).collect::<Vec<_>>().join(SEPARATOR));
        let (start, end) = places[0].expect("the place of the match");
        from = end + usize::from(start == end);
        if !o.is_global || from > text.len() {
            break;
        }
    }
    Ok(rows)
}

fn first_of(text: &str) -> &str {
    text.split(SEPARATOR).next().unwrap_or("")
}

#[test]
fn the_cases_of_the_reference_give_what_it_gives() {
    let wrong = session(|s| {
        let mut wrong = vec![];
        for (n, line) in include_str!("cases.tsv").lines().enumerate() {
            let fields: Vec<String> = line.split('\t').map(unescape).collect();
            let [pattern, text, given, collation, answer, rows @ ..] = &fields[..] else {
                panic!("line {n}")
            };
            let o = options(given);
            // What two options of the tests mean: to look only at the start, and that `y` is equivalent to `x`.
            let mut pattern = pattern.clone();
            if given.contains('s') {
                pattern.insert_str(0, "\\A");
            }
            if given.contains('+') {
                pattern = pattern.replace("[=x=]", "xy");
            }
            let collation = if collation == "C" { C_COLLATION_OID } else { C_UTF8 };
            let given_rows = match run(s, (&pattern, text), &o, collation) {
                Ok(rows) => rows,
                Err(RegexError::Expression(m)) => vec![format!("!invalid regular expression: {m}")],
                Err(RegexError::Statement(e)) => panic!("{pattern}: {e:?}"),
            };
            let mut expected = vec![match answer.strip_prefix('=') {
                Some(notes) => first_of(notes).to_owned(),
                None => answer.clone(),
            }];
            if !o.is_partial {
                let of_match = |row: &String| match row.rsplit_once(SEPARATOR) {
                    Some((row, _)) if o.has_detail => row.to_owned(),
                    _ => row.clone(),
                };
                expected.extend(rows.iter().map(of_match));
            }
            if given_rows != expected {
                wrong.push(format!("{}: {line:?}\n  {given_rows:?}\n  {expected:?}", n + 1));
            }
        }
        wrong
    });
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
}

fn compiled(s: &mut Session, pattern: &str, flags: u32) -> Regex {
    let locale = locale(s, C_COLLATION_OID).expect("the collation");
    compile(s, &characters(pattern), flags, Rc::clone(&locale)).expect(pattern)
}

#[test]
fn a_prefix_is_what_every_match_starts_with() {
    let cases = [
        ("abc", Prefix::None),
        ("^abc", Prefix::Partial(characters("abc"))),
        ("^abc$", Prefix::Exact(characters("abc"))),
        ("^abc|^abd", Prefix::None),
        ("^ab(c|d)", Prefix::Partial(characters("ab"))),
        ("^abc?", Prefix::Partial(characters("ab"))),
        ("^a+b", Prefix::Partial(characters("a"))),
        ("^", Prefix::None),
        ("^[a]b", Prefix::Partial(characters("ab"))),
    ];
    session(|s| {
        for (pattern, prefix) in cases {
            let regex = compiled(s, pattern, flags::ADVANCED | flags::NO_GROUPS);
            assert_eq!(regex.prefix().expect(pattern), prefix, "{pattern}");
        }
    });
}

#[test]
fn the_automaton_of_the_search_can_be_read() {
    session(|s| {
        let regex = compiled(s, "ab", flags::ADVANCED | flags::NO_GROUPS);
        let mut seen = vec![false; regex.search_states()];
        let mut left = vec![regex.initial_state()];
        let mut taken = vec![];
        while let Some(state) = left.pop() {
            if std::mem::replace(&mut seen[state], true) {
                continue;
            }
            for (color, to) in regex.out_arcs(s, state).expect("the arcs") {
                left.push(to);
                if color >= 0 && !regex.is_start(color) && !regex.is_end(color) {
                    taken.extend(regex.color_characters(color));
                }
            }
        }
        assert!(seen[regex.final_state()]);
        assert!(taken.contains(&characters("a")) && taken.contains(&characters("b")));
        assert!(regex.colors() >= 3);
        assert!(regex.out_arcs(s, regex.search_states()).expect("no state").is_empty());
    });
}

#[test]
fn an_expression_too_complex_is_an_error_and_not_the_end() {
    session(|s| {
        let locale = locale(s, C_COLLATION_OID).expect("the collation");
        for pattern in ["(".repeat(200_000) + "a", "((((x{255}){255}){255}){255})".to_owned()] {
            let error = compile(s, &characters(&pattern), flags::ADVANCED, locale.clone());
            assert!(matches!(error, Err(RegexError::Expression(m)) if m.contains("too complex")));
        }
    });
}
