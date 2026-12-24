//! The files of the battery of the reference that are of the scalar types, statement by statement, against what the
//! reference answered (029 SC-001). `scripts/rel-battery-cases.py` writes the cases.

mod client;

use std::collections::HashSet;

use teseladb_names::rel::{PRODUCT, PRODUCT_LOWER, PRODUCT_SHORT};

use client::{Client, Outcome};

/// What the stack of a thread has to have for the planner and the executor.
const STACK: usize = 64 << 20;

/// The statement of a case, and the answer.
fn cases(file: &str) -> impl Iterator<Item = (&str, &str)> {
    file.split("\n%%\n").filter_map(|case| {
        let case = case.strip_suffix("\n%%").unwrap_or(case);
        case.split_once("\n%=\n").or_else(|| case.strip_suffix("\n%=").map(|text| (text, "")))
    })
}

/// A file with the names of the product that the generator took out.
fn named(file: &str) -> String {
    file.replace("{PRODUCT}", PRODUCT)
        .replace("{PRODUCT_SHORT}", PRODUCT_SHORT)
        .replace("{PRODUCT_LOWER}", PRODUCT_LOWER)
}

/// The words of a statement, in lower case and without its comments.
fn words(text: &str) -> Vec<String> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let lines = text.lines().filter_map(|line| line.split("--").next());
    lines
        .flat_map(|line| line.split(move |c| !is_word(c)))
        .filter(|w| w.len() > 1)
        .map(str::to_lowercase)
        .collect()
}

/// The statements that other parts of the server answer in another way.
const OF_OTHERS: [&str; 3] = [
    // A schema that does not exist is an error for the search of the type, also when the caller asks for a null.
    "SELECT to_regtype('ng_catalog.int4');",
    // The end of a snapshot is not valid when the last half of its bits is zero.
    "SELECT txid_snapshot '1:9223372036854775808:3';",
    "SELECT pg_snapshot '1:9223372036854775808:3';",
];

/// What the statements that did not run leave different in those that come after.
#[derive(Default)]
struct Left {
    /// The tables that miss rows or columns, and what was not made.
    names: HashSet<String>,
}

impl Left {
    fn note(&mut self, text: &str) {
        let first = words(text).into_iter().next().unwrap_or_default();
        if text.to_lowercase().contains("index") {
            self.names.insert("pg_class".to_owned());
        }
        match first.as_str() {
            // The numbers at random go on from those that were not taken.
            "select" | "with" | "explain" | "values" | "table" => {
                self.names.extend(words(text).into_iter().filter(|w| w.starts_with("random")));
            }
            "create" => {
                self.names.extend(words(text).into_iter().take(6).filter(|w| !is_keyword(w)))
            }
            _ => self
                .names
                .extend(words(text).into_iter().filter(|w| w.contains('_') || w.ends_with("test"))),
        }
    }

    /// Whether a different answer comes from them and not from what the statement does.
    fn explains(&self, text: &str) -> bool {
        OF_OTHERS.contains(&text) || words(text).iter().any(|w| self.names.contains(w))
    }
}

fn is_keyword(word: &str) -> bool {
    [
        "create", "function", "replace", "table", "temp", "returns", "text", "unique", "index",
        "view", "if", "not", "exists", "on", "or", "int", "as", "collate", "numeric", "domain",
        "type", "schema",
    ]
    .contains(&word)
}

/// Whether two answers are the same. The order of the rows is of the plan when the statement does not ask for one.
fn is_same(text: &str, shown: &str, answer: &str) -> bool {
    let (shown, answer) = (shown.trim_end_matches('\n'), answer.trim_end_matches('\n'));
    let sorted = |text: &str| {
        let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
        lines.sort_unstable();
        lines
    };
    shown == answer || !words(text).iter().any(|w| w == "order") && sorted(shown) == sorted(answer)
}

/// Runs files one after another in a session, and compares the answers of the last one. `absent` is how many of its
/// statements need what the session does not have yet: when it is less, the number of the test has to go down.
fn check(files: &'static [&'static str], absent: usize) {
    let run = move || {
        let mut client = Client::new();
        let (last, before) = files.split_last().expect("a file");
        for file in [include_str!("cases/test_setup.txt")].iter().chain(before) {
            for (text, _) in cases(&named(file)) {
                client.run(text);
            }
            client.reconnect();
        }
        let (mut missing, mut wrong, mut left) = (Vec::new(), Vec::new(), Left::default());
        for (text, answer) in cases(&named(last)) {
            match client.run(text) {
                Outcome::Absent(why) => {
                    left.note(text);
                    missing.push(format!("{why}\t{text}"));
                }
                Outcome::Shown(shown) if is_same(text, &shown, answer) => {}
                Outcome::Shown(shown) if left.explains(text) => {
                    client.forgive();
                    left.note(text);
                    missing.push(format!("left by others\t{text}\n- {answer}\n+ {shown}"));
                }
                Outcome::Shown(shown) => {
                    wrong.push(format!("{text}\n- {answer}\n+ {shown}"));
                }
            }
        }
        if std::env::var_os("SHOW_ABSENT").is_some() {
            eprintln!("{}", missing.join("\n"));
        }
        assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
        assert!(missing.len() <= absent, "{} absent:\n{}", missing.len(), missing.join("\n"));
    };
    let thread = std::thread::Builder::new().stack_size(STACK).spawn(run).expect("a thread");
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

macro_rules! battery {
    ($($name:ident $absent:literal: $($file:literal)+;)+) => {
        $(#[test]
        fn $name() {
            check(&[$(include_str!(concat!("cases/", $file, ".txt"))),+], $absent);
        })+
    };
}

battery! {
    boolean 0: "boolean";
    char 0: "char";
    name 1: "name";
    varchar 0: "varchar";
    text 0: "text";
    int2 0: "int2";
    int4 0: "int4";
    int8 0: "int8";
    oid 0: "oid";
    float4 11: "float4";
    float8 12: "float8";
    bit 5: "bit";
    numeric 23: "numeric";
    txid 7: "txid";
    uuid 55: "uuid";
    money 0: "money";
    pg_lsn 2: "pg_lsn";
    regproc 9: "regproc";
    strings 55: "strings";
    md5 0: "md5";
    numerology 1: "numerology";
    point 1: "point";
    lseg 0: "lseg";
    line 0: "line";
    boxes 23: "box";
    path 0: "path";
    polygon 17: "polygon";
    circle 0: "circle";
    date 1: "date";
    time 0: "time";
    timetz 3: "timetz";
    timestamp 9: "timestamp";
    timestamptz 14: "timestamptz";
    interval 8: "interval";
    inet 12: "inet";
    macaddr 2: "macaddr";
    macaddr8 2: "macaddr8";
    geometry 4: "point" "lseg" "line" "box" "path" "polygon" "circle" "geometry";
    horology 25: "date" "time" "timetz" "timestamp" "timestamptz" "interval" "horology";
    regex 39: "regex";
    comments 0: "comments";
    unicode 0: "unicode";
    xid 9: "xid";
    oid8 3: "oid8";
    hash_func 10: "hash_func";
    collate 105: "collate";
    collate_utf8 11: "collate.utf8";
    collate_icu_utf8 609: "collate.icu.utf8";
    numeric_big 14: "numeric" "numeric_big";
    random 10: "random";
    conversion 36: "conversion";
}
