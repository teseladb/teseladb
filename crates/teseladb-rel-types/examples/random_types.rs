//! Reads the texts that `scripts/rel-random-types.py` gave to the reference, with its answers, and shows those that are
//! different here (029 SC-002).

use std::io::{BufRead, stdin};
use std::process::ExitCode;

use teseladb_rel_core::{Datum, FnTable, Oid, Session, SqlResult};
use teseladb_rel_testkit::Kit;

/// How many differences it shows.
const SHOWN: usize = 12;

/// The text of a value that COPY wrote.
fn unescape(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some('b') => '\x08',
                Some('f') => '\x0c',
                Some('v') => '\x0b',
                Some(c) => c,
                None => '\\',
            },
            c => c,
        });
    }
    out
}

/// What the cast of a constant does: it reads it, changes its length if the type has a function for that, and writes it.
fn answer(s: &mut Session, text: &str, type_oid: Oid, type_mod: i32) -> String {
    let mut run = || -> SqlResult<String> {
        let info = s.type_info(type_oid)?;
        let args = [Some(text.into()), Some(info.element.into()), Some(type_mod.into())];
        let given = s.function(info.io[0])?.arg_types.len();
        let value = s.call(info.io[0], Oid::INVALID, &args[..given])?;
        let text: Option<Datum> = s.call(info.io[1], Oid::INVALID, &[value])?;
        text.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))
    };
    match run() {
        Ok(text) => format!("={text}"),
        Err(e) => format!("!{} {}", e.code.as_str(), e.message),
    }
}

fn main() -> ExitCode {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    let mut kit = Kit::with_table(table);
    kit.session.guc.set("timezone", "America/New_York");
    kit.session.guc.set("datestyle", "ISO, MDY");
    let (mut of, mut count, mut wrong) = ((Oid::INVALID, -1), 0, 0);
    for line in stdin().lock().lines() {
        let line = line.expect("a line of text");
        let fields: Vec<String> = line.split('\t').map(unescape).collect();
        match (&*fields[0], &fields[1..]) {
            ("type", [type_oid, type_mod]) => {
                of = (Oid(type_oid.parse().expect("a type")), type_mod.parse().expect("a number"));
            }
            ("now", [now]) => kit.clock.set(now.parse().expect("an instant")),
            (theirs, [text]) => {
                count += 1;
                let ours = answer(&mut kit.session, text, of.0, of.1);
                if ours != theirs {
                    wrong += 1;
                    if wrong <= SHOWN {
                        println!("{text:?}\n    ours {ours}\n  theirs {theirs}");
                    }
                }
            }
            _ => panic!("{line}"),
        }
    }
    println!("{wrong} different of {count}");
    if wrong == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
