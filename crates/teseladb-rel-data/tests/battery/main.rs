//! The files of the battery of the reference that are of the composite types, statement by statement, against what the
//! reference answered (030 SC-001). `scripts/rel-battery-cases.py` writes the cases. The whole files, with the tables that
//! need others of the server, are those of `scripts/rel-regress.sh`.

#[path = "../../../teseladb-rel-types/tests/battery/client.rs"]
mod client;

use std::collections::HashSet;

use teseladb_names::rel::{PRODUCT, PRODUCT_LOWER, PRODUCT_SHORT};

use client::{Client, Outcome};

/// What the stack of a thread has to have for the planner and the executor.
const STACK: usize = 64 << 20;
/// What the battery uses and this session does not have: tables, one that the client fills, children of others, schemas
/// and the configuration of text search of a whole cluster.
const NOT_HERE: [&str; 19] = [
    "tenk1",
    "tenk2",
    "onek",
    "onek2",
    "person",
    "emp",
    "student",
    "stud_emp",
    "bitwise_test",
    "bool_test",
    "test_tsquery",
    "english",
    "gstest2",
    "minmaxtest",
    "minmaxtest1",
    "minmaxtest2",
    "minmaxtest3",
    "information_schema",
    "testxmlschema",
];
/// What is of the scalar types: a matrix without dimensions is not refused as a vector.
const OF_OTHERS: [&str; 2] = ["array[]::oidvector", "array[]::int2vector"];
/// The tables of the scalar types, which every file has.
const SETUP: &str = include_str!("../../../teseladb-rel-types/tests/battery/cases/test_setup.txt");
/// How an answer starts when it lacks what a whole cluster has: its text search and the functions written in SQL.
const OF_A_CLUSTER: [&str; 4] = [
    "!42704 text search ",
    "!42601 syntax error at or near \"see\"",
    "!55000 text search configuration isn't set",
    "!22023 text search configuration isn't set",
];

/// The statement of a case, and the answer.
fn cases(file: &str) -> impl Iterator<Item = (&str, &str)> {
    file.split("\n%%\n").filter_map(|case| {
        let case = case.strip_suffix("\n%%").unwrap_or(case);
        case.split_once("\n%=\n").or_else(|| case.strip_suffix("\n%=").map(|text| (text, "")))
    })
}

/// A file with the names of the product that the generator took out.
fn named(file: &str) -> String {
    let capital = |(i, c): (usize, char)| if i % 2 == 0 { c.to_ascii_uppercase() } else { c };
    let mixed: String = PRODUCT_LOWER.chars().enumerate().map(capital).collect();
    file.replace("{PRODUCT}", PRODUCT)
        .replace("{PRODUCT_SHORT}", PRODUCT_SHORT)
        .replace("{PRODUCT_LOWER}", PRODUCT_LOWER)
        .replace("{PRODUCT_MIXED}", &mixed)
}

/// The names in a statement, in lower case and without its comments.
fn words(text: &str) -> impl Iterator<Item = String> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let lines = text.lines().filter_map(|line| line.split("--").next());
    let words = lines.flat_map(move |line| line.split(move |c| !is_word(c)));
    words.filter(|w| w.len() > 1).map(str::to_lowercase)
}

/// The names that a statement makes or changes: those after its kind of object. A query only makes the table of its INTO.
fn objects(text: &str) -> Vec<String> {
    const KINDS: [&str; 24] = [
        "into",
        "table",
        "view",
        "type",
        "domain",
        "function",
        "aggregate",
        "operator",
        "class",
        "rule",
        "index",
        "cast",
        "sequence",
        "schema",
        "dictionary",
        "configuration",
        "update",
        "from",
        "only",
        "trigger",
        "role",
        "exists",
        "copy",
        "declare",
    ];
    let words: Vec<String> = words(text).collect();
    let is_query = words
        .first()
        .is_some_and(|w| ["select", "with", "explain", "values"].contains(&w.as_str()));
    let kinds = if is_query { &KINDS[..1] } else { &KINDS[..] };
    let after = words.windows(2).filter(|pair| kinds.contains(&pair[0].as_str()));
    let symbol = text.split_once("OPERATOR ").and_then(|(_, rest)| rest.split_whitespace().next());
    let symbol = symbol.filter(|s| !s.starts_with(|c: char| c.is_alphanumeric()));
    symbol
        .map(str::to_owned)
        .into_iter()
        .chain(after.map(|pair| pair[1].clone()).filter(|name| !KINDS.contains(&name.as_str())))
        .collect()
}

/// Whether a name is the one of an operator.
fn is_symbol(name: &str) -> bool {
    !name.contains(|c: char| c.is_alphanumeric())
}

/// Whether two answers are the same. The order of the rows is of the plan when the statement does not ask for one.
fn is_same(text: &str, shown: &str, answer: &str) -> bool {
    let (shown, answer) = (shown.trim_end_matches('\n'), answer.trim_end_matches('\n'));
    let sorted = |text: &str| {
        let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
        lines.sort_unstable();
        lines
    };
    shown == answer || !words(text).any(|w| w == "order") && sorted(shown) == sorted(answer)
}

/// Runs a file, and compares its answers. `absent` is how many of its statements need what the session does not have yet:
/// when it is less, the number of the test has to go down.
fn check(name: &str, file: &'static str, absent: usize) {
    let run = move || {
        let mut client = Client::new();
        for (text, _) in cases(SETUP) {
            client.run(text);
        }
        client.reconnect();
        let (mut missing, mut wrong) = (Vec::new(), Vec::new());
        let mut left: HashSet<String> = NOT_HERE.map(str::to_owned).into();
        for (text, answer) in cases(&named(file)) {
            let (why, shown) = match client.run(text) {
                Outcome::Shown(shown) if is_same(text, &shown, answer) => continue,
                Outcome::Shown(shown) => ("left by others".to_owned(), shown),
                Outcome::Absent(why) => (why, String::new()),
            };
            let explained = shown.is_empty() && why != "left by others"
                || words(text).any(|w| left.contains(&w))
                || text
                    .split_whitespace()
                    .any(|w| left.iter().any(|s| is_symbol(s) && w.contains(s)))
                || OF_OTHERS.iter().any(|part| text.contains(part))
                // Where the reference failed for a table that is not here, this session goes on.
                || answer.starts_with("!25P02 ")
                || OF_A_CLUSTER.iter().any(|start| shown.starts_with(start));
            let told = format!("{why}\t{text}\n- {answer}\n+ {shown}");
            if explained {
                client.forgive();
                left.extend(objects(text));
                missing.push(told);
            } else {
                wrong.push(told);
            }
        }
        if std::env::var_os("SHOW_ABSENT").is_some() {
            eprintln!("{}", missing.join("\n"));
        }
        assert!(
            wrong.is_empty(),
            "{} wrong, {} absent\n{}",
            wrong.len(),
            missing.len(),
            wrong.join("\n")
        );
        assert!(missing.len() <= absent, "{} absent:\n{}", missing.len(), missing.join("\n"));
    };
    let thread = std::thread::Builder::new()
        .name(name.to_owned())
        .stack_size(STACK)
        .spawn(run)
        .expect("a thread");
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

macro_rules! battery {
    ($($name:ident $absent:literal: $file:literal;)+) => {
        $(#[test]
        fn $name() {
            check(stringify!($name), include_str!(concat!("cases/", $file, ".txt")), $absent);
        })+
    };
}

battery! {
    aggregates 206: "aggregates";
    arrays 62: "arrays";
    domain 473: "domain";
    enums 155: "enum";
    groupingsets 157: "groupingsets";
    json 170: "json";
    json_encoding 0: "json_encoding";
    jsonb 215: "jsonb";
    jsonb_jsonpath 737: "jsonb_jsonpath";
    jsonpath 1: "jsonpath";
    jsonpath_encoding 0: "jsonpath_encoding";
    multirangetypes 117: "multirangetypes";
    rangetypes 114: "rangetypes";
    sqljson 88: "sqljson";
    sqljson_jsontable 110: "sqljson_jsontable";
    sqljson_queryfuncs 149: "sqljson_queryfuncs";
    tsdicts 131: "tsdicts";
    tsearch 215: "tsearch";
    tsrf 56: "tsrf";
    tstypes 3: "tstypes";
    window 120: "window";
    xml 81: "xml";
    xmlmap 38: "xmlmap";
}
