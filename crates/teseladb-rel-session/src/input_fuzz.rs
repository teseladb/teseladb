//! Broken inputs of a client (027 FR-020): its messages, the start of a connection, the commands of the replication, what a
//! publisher sends, the data of a copy, the values of the variables, the rules of the node and the strings of a connection.
//! An error, never a panic.

use teseladb_names::rel::URI_PREFIXES;
use teseladb_rel_testkit::fuzz;
use teseladb_sqlwire::rel::client::{conninfo, options};
use teseladb_sqlwire::rel::frame::Frames;
use teseladb_sqlwire::rel::hba;
use teseladb_sqlwire::rel::start::{self, Start, Step};

use crate::copy::lines::{Lines, Source};
use crate::copy::options::{Format, Options};
use crate::dispatch::{Flow, handle};
use crate::encoding::Encoding;
use crate::guc;
use crate::logical::proto::read;
use crate::logical::sender::command;
use crate::testing::conversation::message;
use crate::testing::talker;

/// About how many inputs each reader is given.
const ROUNDS: u64 = 2_000;

/// Some messages as they come by the connection.
fn sent(lines: &[&str]) -> String {
    let mut all = Vec::new();
    for line in lines {
        let of = message(line);
        all.push(of.tag);
        all.extend((of.body.len() as u32 + 4).to_be_bytes());
        all.extend(of.body);
    }
    String::from_utf8(all).expect("messages of ASCII")
}

#[test]
fn the_messages_of_a_client() {
    let corpus = [
        sent(&["Q rows 3"]),
        sent(&["Q begin", "Q fail", "Q rows 1", "Q commit"]),
        sent(&["P a rows 2", "B p a", "D P p", "E p 1", "E p 0", "C P p", "C S a", "S"]),
        sent(&["P - rows 1", "D S -", "B - -", "E - 0", "H", "S"]),
        sent(&["f no", "d 41", "c", "X"]),
    ];
    let corpus: Vec<&str> = corpus.iter().map(String::as_str).collect();
    let mut c = talker();
    fuzz::run(&corpus, ROUNDS, |bytes| {
        let mut frames = Frames::default();
        frames.push(bytes);
        while let Ok(Some(message)) = frames.read() {
            if handle(&mut c.kit.session, &message) == Flow::End {
                c = talker();
                break;
            }
        }
        c.port.sent.take();
    });
}

#[test]
fn the_start_of_a_connection() {
    let packet = |params: &[(&str, &str)]| {
        String::from_utf8(start::packet(3 << 16, params)).expect("a text")
    };
    let corpus = [
        packet(&[("user", "a"), ("database", "b"), ("options", "-c a=b --c-d=e\\ f")]),
        packet(&[("user", "a"), ("replication", "database"), ("_pq_.x", "1")]),
    ];
    let corpus: Vec<&str> = corpus.iter().map(String::as_str).collect();
    fuzz::run(&corpus, ROUNDS, |bytes| {
        for tls in [false, true] {
            let mut frames = Frames::default();
            frames.push(bytes);
            let mut start = Start::new(tls);
            for _ in 0..8 {
                if !matches!(start.receive(&mut frames, &mut Vec::new()), Ok(Step::Tls)) {
                    break;
                }
                let _ = start.encrypted(true);
            }
        }
        if let Ok(text) = std::str::from_utf8(bytes) {
            let _ = start::switches(text);
        }
    });
}

#[test]
fn the_commands_of_the_replication() {
    let corpus = [
        "IDENTIFY_SYSTEM",
        "CREATE_REPLICATION_SLOT s TEMPORARY LOGICAL pgoutput (SNAPSHOT 'export', FAILOVER)",
        "START_REPLICATION SLOT \"s\" LOGICAL 0/16B3748 (proto_version '4', publication_names '\"p\",q')",
        "ALTER_REPLICATION_SLOT s (FAILOVER false)",
        "DROP_REPLICATION_SLOT s WAIT; ",
        "READ_REPLICATION_SLOT s",
        "TIMELINE_HISTORY 1",
        "SHOW work_mem",
    ];
    let mut c = talker();
    let s = &mut c.kit.session;
    for good in corpus {
        assert!(command::parse(s, good).is_ok_and(|c| c.is_some()), "{good}");
    }
    fuzz::run(&corpus, ROUNDS, |bytes| {
        if let Ok(text) = std::str::from_utf8(bytes) {
            let _ = command::parse(s, text);
        }
    });
}

#[test]
fn the_changes_of_a_publisher() {
    let corpus = [
        "B\0\0\0\0vx=\0\0\u{3}\u{6}eM'\u{4}\0\u{2}\u{6}H",
        "R\0\0@\u{1}public\0t\0d\0\u{2}\u{1}a\0\0\0\0\u{17}\0\0\0\u{1}\0b\0\0\0\0\u{19}\0\0\0\u{1}",
        "I\0\0@\u{1}N\0\u{2}t\0\0\0\u{1}1n",
        "U\0\0@\u{1}K\0\u{2}t\0\0\0\u{1}1nN\0\u{2}b\0\0\0\u{1}2u",
        "D\0\0@\u{1}O\0\u{1}t\0\0\0\u{1}1",
        "T\0\0\0\u{1}\u{3}\0\0@\u{1}",
        "M\u{1}\0\0\0\0vxA\u{8}pre\0\0\0\0\u{3}now",
        "Y\0\0@\u{1}public\0mood\0",
    ];
    fuzz::run(&corpus, ROUNDS, |bytes| {
        let _ = read(bytes, &mut |text| Ok(String::from_utf8_lossy(text).into_owned()));
    });
}

#[test]
fn the_data_of_a_copy() {
    let corpus = [
        "1\tone\\tx\n\\N\t\\x41\\101\n\\.\n",
        "a\tb\r\nc\td\r\n",
        "1,\"o\"\"ne\nx\",\n,\"\"\n\\.\n",
        "x\ry\r\\.\r",
    ];
    let formats = [Format::Text, Format::Csv].map(|format| {
        let is_csv = format == Format::Csv;
        Options {
            format,
            null: if is_csv { String::new() } else { "\\N".to_owned() },
            default: Some("D".to_owned()),
            delimiter: if is_csv { b',' } else { b'\t' },
            quote: b'"',
            escape: if is_csv { b'"' } else { b'\\' },
            ..Options::default()
        }
    });
    let mut c = talker();
    let s = &mut c.kit.session;
    fuzz::run(&corpus, ROUNDS, |bytes| {
        for options in &formats {
            // It comes in pieces that end anywhere.
            let mut pieces: Vec<Vec<u8>> = bytes.chunks(7).map(<[u8]>::to_vec).rev().collect();
            let from = Source::Server(Box::new(move |_| Ok(pieces.pop())));
            let mut lines = Lines::new(from, Encoding::default());
            while let Ok(over) = lines.next(s, options) {
                let _ = lines.split(options, 2);
                if over {
                    break;
                }
            }
        }
    });
}

#[test]
fn the_values_of_the_variables() {
    let names = [
        "work_mem",
        "search_path",
        "DateStyle",
        "TimeZone",
        "client_encoding",
        "log_connections",
        "log_destination",
        "statement_timeout",
        "transaction_isolation",
        "random_page_cost",
        "synchronous_standby_names",
        "my.own",
    ];
    let corpus = [
        "64kB",
        "\"$user\", public",
        "ISO, MDY",
        "Europe/Madrid",
        "UTF8",
        "all",
        "1.5e3",
        "<+01>-01",
    ];
    let mut c = talker();
    let s = &mut c.kit.session;
    fuzz::run(&corpus, ROUNDS, |bytes| {
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        for name in names {
            let _ = guc::set_from_client(s, name, Some(text), false);
        }
        let _ = guc::set_from_client(s, text, Some("1"), false);
    });
}

#[test]
fn the_rules_of_a_node_and_the_strings_of_a_connection() {
    let uri =
        format!("{}u:p%41@[::1]:5432,h/db?sslmode=disable&connect_timeout=3", URI_PREFIXES[0]);
    assert!(conninfo::parse(&uri).is_ok_and(|given| given.len() > 3), "{uri}");
    let corpus = [
        "host all \"a b\",+c 10.0.0.0/8 scram-sha-256 # who\n",
        "hostssl \"sameuser\" /^x$ ::1/128 cert map=m clientcert=verify-full\nlocal all all trust",
        "host=a,b port=5432,5433 user='it\\'s' sslmode=require",
        &uri,
    ];
    fuzz::run(&corpus, ROUNDS, |bytes| {
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        let _ = hba::parse_lines(text);
        if let Ok(given) = conninfo::parse(text) {
            let _ = options::Options::parse(&given, "who");
        }
    });
}
