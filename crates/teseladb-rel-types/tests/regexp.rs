//! What the vectors do not say of the regular expressions: the functions that return a set, their hints, what a session
//! keeps and what other crates ask of them (029 FR-007).

use std::rc::Rc;

use teseladb_rel_core::fmgr::{FnInfo, FnState};
use teseladb_rel_core::ids::pg_collation::{C_COLLATION_OID, DEFAULT_COLLATION_OID};
use teseladb_rel_core::ids::pg_type::{TEXTARRAYOID, TEXTOID};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, SqlError};
use teseladb_rel_testkit::Kit;
use teseladb_rel_types::regex::flags;
use teseladb_rel_types::regexp_fns::{compile, fixed_prefix};
use teseladb_rel_types::vector;

fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    Kit::with_table(table)
}

/// The rows of a function that returns a set, with the values of each one.
fn rows(source: &str, args: &[&str], collation: Oid) -> Result<Vec<Vec<String>>, SqlError> {
    let mut kit = kit();
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    let is_array = source.starts_with("regexp_matches");
    let info = FnInfo {
        oid: Oid(1),
        name: Rc::from(source),
        source: Rc::from(source),
        language: Oid(12),
        strict: true,
        returns_set: true,
        arg_types: vec![TEXTOID; args.len()],
        result_type: if is_array { TEXTARRAYOID } else { TEXTOID },
        variadic: false,
        function: table.get(source),
    };
    let args: Vec<Option<Datum>> = args.iter().map(|a| Some((*a).into())).collect();
    let (mut state, mut rows) = (FnState::default(), vec![]);
    loop {
        let call = &mut FnCall { args: &args, collation, info: &info, state: &mut state };
        let row = kit.session.invoke(call)?;
        if state.set.done {
            return Ok(rows);
        }
        let row = row.expect("no row is null");
        rows.push(if is_array {
            let values = vector::open(&mut kit.session, &row)?.values;
            let text =
                |v: Option<Datum>| v.map_or(Ok("NULL".into()), |v| v.as_str().map(Into::into));
            values.into_iter().map(text).collect::<Result<_, _>>()?
        } else {
            vec![row.as_str()?.to_owned()]
        });
    }
}

fn split(args: &[&str]) -> Vec<String> {
    let source =
        if args.len() > 2 { "regexp_split_to_table" } else { "regexp_split_to_table_no_flags" };
    rows(source, args, DEFAULT_COLLATION_OID).unwrap().concat()
}

fn matches(args: &[&str]) -> Vec<Vec<String>> {
    let source = if args.len() > 2 { "regexp_matches" } else { "regexp_matches_no_flags" };
    rows(source, args, DEFAULT_COLLATION_OID).unwrap()
}

#[test]
fn every_match_is_a_row() {
    let long = "foobarbequebazilbarfbonk";
    assert_eq!(matches(&["foobarbequebaz", "(bar)(beque)"]), [["bar", "beque"]]);
    assert_eq!(matches(&[long, "(b[^b]+)(b[^b]+)", "g"]), [["bar", "beque"], ["bazil", "barf"]]);
    assert!(matches(&[long, "(b[^B]+)(b[^B]+)", "g"]).len() == 1);
    assert_eq!(matches(&["foobarbequebaz", "(bar)(.*)(beque)"]), [["bar", "", "beque"]]);
    assert_eq!(matches(&["foobarbequebaz", "(bar)(.+)?(beque)"]), [["bar", "NULL", "beque"]]);
    assert_eq!(matches(&["foobarbequebaz", "barbeque"]), [["barbeque"]]);
    assert!(matches(&["foobarbequebaz", "(bar)(.+)(beque)"]).is_empty());
    // An empty match moves the search one character.
    assert_eq!(matches(&["foo\nbar\nbequq\nbaz", "^", "mg"]), [[""], [""], [""], [""]]);
    assert_eq!(matches(&["1\n2\n3\n4\n", "^.?", "mg"]), [["1"], ["2"], ["3"], ["4"], [""]]);
    assert_eq!(matches(&["Programmer", r"(\w)(.*?\1)", "g"]), [["r", "ogr"], ["m", "m"]]);
}

#[test]
fn what_is_between_the_matches_is_a_row() {
    assert_eq!(split(&["the quick brown fox", r"\s+"]), ["the", "quick", "brown", "fox"]);
    assert_eq!(split(&["ab c", r"\s*"]), ["a", "b", "c"]);
    assert_eq!(split(&["abc", ""]), ["a", "b", "c"]);
    assert_eq!(split(&["thE QUick", "e", "i"]), ["th", " QUick"]);
    assert_eq!(split(&["abc", "nomatch"]), ["abc"]);
    assert_eq!(split(&["123456", "1"]), ["", "23456"]);
    assert_eq!(split(&["123456", "6"]), ["12345", ""]);
    assert_eq!(split(&["123456", "."]), ["", "", "", "", "", "", ""]);
    assert_eq!(split(&["", "x"]), [""]);
    assert_eq!(
        split(&["1\n2\n3\n4\n", "$", "mg"].map(|a| if a == "mg" { "m" } else { a })).len(),
        5
    );
}

#[test]
fn an_error_says_what_to_do() {
    let error = |source: &str, args: &[&str], collation| {
        let error = rows(source, args, collation).unwrap_err();
        (error.code.as_str().to_owned(), error.message.to_string(), error.fields.hint.clone())
    };
    let told = |code: &str, message: &str, hint: Option<&str>| {
        (code.to_owned(), message.to_owned(), hint.map(str::to_owned))
    };
    assert_eq!(
        error("regexp_split_to_table", &["a", "e", "zippy"], DEFAULT_COLLATION_OID),
        told("22023", "invalid regular expression option: \"z\"", None)
    );
    assert_eq!(
        error("regexp_split_to_table", &["a", "e", "g"], DEFAULT_COLLATION_OID),
        told("22023", "regexp_split_to_table() does not support the \"global\" option", None)
    );
    assert_eq!(
        error("regexp_matches_no_flags", &["a", "e"], Oid::INVALID),
        told(
            "42P22",
            "could not determine which collation to use for regular expression",
            Some("Use the COLLATE clause to set the collation explicitly.")
        )
    );
    assert_eq!(
        error("regexp_match", &["a", "e", "ig"], DEFAULT_COLLATION_OID).2.as_deref(),
        Some("Use the regexp_matches function instead.")
    );
    assert_eq!(
        error("textregexreplace", &["a", "e", "x", "1"], DEFAULT_COLLATION_OID).2.as_deref(),
        Some(
            "If you meant to use regexp_replace() with a start parameter, cast the fourth argument to integer explicitly."
        )
    );
}

#[test]
fn a_session_keeps_the_last_expressions() {
    let s = &mut kit().session;
    let mut get = |pattern: &str, flags, collation| compile(s, pattern, flags, collation).unwrap();
    let first = get("a+", flags::ADVANCED, C_COLLATION_OID);
    assert!(Rc::ptr_eq(&first, &get("a+", flags::ADVANCED, C_COLLATION_OID)));
    assert!(!Rc::ptr_eq(&first, &get("a+", flags::ADVANCED | flags::NO_CASE, C_COLLATION_OID)));
    assert!(!Rc::ptr_eq(&first, &get("a+", flags::ADVANCED, DEFAULT_COLLATION_OID)));
    for n in 0..29 {
        get(&format!("b{n}"), flags::ADVANCED, C_COLLATION_OID);
    }
    // It is the last of the thirty-two, and being used it is the first again.
    assert!(Rc::ptr_eq(&first, &get("a+", flags::ADVANCED, C_COLLATION_OID)));
    for n in 0..32 {
        get(&format!("c{n}"), flags::ADVANCED, C_COLLATION_OID);
    }
    assert!(!Rc::ptr_eq(&first, &get("a+", flags::ADVANCED, C_COLLATION_OID)));
}

#[test]
fn an_index_reads_the_prefix_of_an_expression() {
    let s = &mut kit().session;
    let mut prefix = |pattern: &str, ignores_case| {
        fixed_prefix(s, pattern, ignores_case, C_COLLATION_OID).unwrap()
    };
    let cases = [
        ("abc", None),
        ("^abc", Some(("abc", false))),
        ("^abc$", Some(("abc", true))),
        ("^abcd*e", Some(("abc", false))),
        ("^abc+d", Some(("abc", false))),
        ("^(abc)(def)", Some(("abcdef", false))),
        ("^(abc)$", Some(("abc", true))),
        ("^(abc)?d", None),
        (r"^abcd(x|(?=\w\w)q)", Some(("abcd", false))),
        ("^ñ1", Some(("ñ1", false))),
    ];
    for (pattern, expected) in cases {
        let expected = expected.map(|(text, is_exact)| (text.to_owned(), is_exact));
        assert_eq!(prefix(pattern, false), expected, "{pattern}");
    }
    // A letter with two cases is not a prefix when the case does not matter.
    assert_eq!(prefix("^12ab", true), Some(("12".to_owned(), false)));
}
