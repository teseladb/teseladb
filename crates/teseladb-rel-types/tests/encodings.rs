//! The encodings against what the reference answers: every character of each one, by `scripts/rel-vectors.py`, and the
//! texts of its own tests, which stop at the first character that is not valid.

use std::collections::HashMap;

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::functions::F_MD5_BYTEA;
use teseladb_rel_core::{Datum, FnTable, Oid, Session, SqlError};
use teseladb_rel_testkit::Kit;
use teseladb_rel_types::encoding::{self, FindConversion, names};

/// The functions already found.
#[derive(Default)]
struct Found(HashMap<(i32, i32), Oid>);

fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    let mut kit = Kit::with_table(table);
    *kit.session.slot::<FindConversion>() = FindConversion(|s, from, to| {
        if let Some(function) = s.slot::<Found>().0.get(&(from, to)) {
            return Ok(*function);
        }
        let function = FindConversion::default().0(s, from, to)?;
        s.slot::<Found>().0.insert((from, to), function);
        Ok(function)
    });
    kit
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// The characters of a group, as `vectors/encodings.sql` makes them.
fn characters(kind: &str, part: u32) -> Vec<Vec<u8>> {
    let utf8 = |points: &mut dyn Iterator<Item = u32>| {
        points.filter_map(char::from_u32).map(|c| c.to_string().into_bytes()).collect()
    };
    let first = part as u8;
    match kind {
        "one" => (1..=255).map(|b| vec![b]).collect(),
        "two" => (0..=255).map(|b| vec![first, b]).collect(),
        "three" => (160..=255).map(|b| vec![0x8f, first, b]).collect(),
        "plane" => {
            let row = |a: u8| (160..=255).map(move |b| vec![0x8e, first, a, b]);
            (160..=255).flat_map(row).collect()
        }
        "four" => {
            let all = (48..=57).flat_map(|b| (129..=254).map(move |c| (b, c)));
            let all = all.flat_map(|(b, c)| (48..=57).map(move |d| vec![first, b, c, d]));
            all.filter(|c: &Vec<u8>| c.iter().map(|b| u32::from(*b)).sum::<u32>() % 7 == 0)
                .collect()
        }
        "point" => utf8(&mut (part << 12..(part + 1) << 12).filter(|p| *p > 0)),
        "high" => utf8(&mut (part << 12..(part + 1) << 12)),
        _ => utf8(&mut (196_608..=1_114_111).step_by(97).filter(|p| p >> 16 == part)),
    }
}

fn message(error: &SqlError) -> String {
    format!("!{} {}", error.code.as_str(), error.message)
}

#[test]
fn every_character_goes_where_the_reference_takes_it() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut wrong = Vec::new();
    let lines: Vec<&str> = include_str!("vectors/encodings.tsv").lines().skip(1).collect();
    assert!(lines.len() > 1000);
    for line in lines {
        let fields: Vec<&str> = line.split('\t').collect();
        let args: Vec<&str> = fields[5].split('\x01').collect();
        let [from, to] = [args[0], args[1]].map(|n| names::by_name(n).unwrap());
        let answer = |c: Vec<u8>| {
            let text = encoding::verify_text(from, &c)
                .and_then(|()| encoding::convert(s, &c, from, to).map(|t| hex(&t)));
            text.unwrap_or_else(|e| message(&e))
        };
        let answers: Vec<String> =
            characters(args[2], args[3].parse().unwrap()).into_iter().map(answer).collect();
        let all = Some(Datum::bytes(answers.join(",").into_bytes()));
        let sum = kit_md5(s, all);
        if fields[4] != format!("={sum}") && fields[4] != sum {
            wrong.push(format!("{args:?} {}", answers[answers.len() / 2]));
        }
    }
    assert!(wrong.is_empty(), "{} groups: {:#?}", wrong.len(), &wrong[..wrong.len().min(20)]);
}

fn kit_md5(s: &mut Session, value: Option<Datum>) -> String {
    let sum = s.call(F_MD5_BYTEA, Oid::INVALID, &[value]).unwrap().unwrap();
    sum.as_str().unwrap().to_owned()
}

#[test]
fn a_text_stops_where_the_reference_stops() {
    let mut kit = kit();
    let s = &mut kit.session;
    for line in include_str!("vectors/conversion.tsv").lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [from, to] = [fields[0], fields[1]].map(|n| names::by_name(n).unwrap());
        let given = unhex(fields[2]);
        let (error, text, read) = if from == to {
            let read = encoding::verify::verify_text(from, &given);
            let error = encoding::verify_text(from, &given).err();
            (error, given[..read].to_vec(), read)
        } else {
            let error = encoding::run_conversion(s, &given, from, to, false).err();
            let (text, read) = encoding::run_conversion(s, &given, from, to, true).unwrap();
            (error, text, read)
        };
        let shown = [hex(&text), hex(&given[read..]), error.map_or(String::new(), |e| e.message)];
        assert_eq!(shown, fields[3..6], "{line}");
    }
}

#[test]
fn a_client_with_another_encoding_reads_and_writes_in_it() {
    let mut kit = kit();
    let s = &mut kit.session;
    s.guc.set("client_encoding", "LATIN1");
    assert_eq!(encoding::client_to_server(s, b"a\xf1o").unwrap(), "año");
    let sent = encoding::server_to_client(s, &"año".into()).unwrap();
    assert_eq!(sent.as_bytes().unwrap(), b"a\xf1o");
    let error = encoding::server_to_client(s, &"5 €".into()).unwrap_err();
    assert_eq!(
        (error.severity, message(&error).as_str()),
        (
            Severity::Error,
            "!22P05 character with byte sequence 0xe2 0x82 0xac in encoding \"UTF8\" has no equivalent in encoding \"LATIN1\""
        )
    );
}

#[test]
fn a_conversion_without_a_function_fails() {
    let mut kit = kit();
    let error =
        encoding::convert(&mut kit.session, b"\xe1", names::KOI8R, names::LATIN2).unwrap_err();
    assert_eq!(
        message(&error),
        "!42883 default conversion function for encoding \"KOI8R\" to \"LATIN2\" does not exist"
    );
}
