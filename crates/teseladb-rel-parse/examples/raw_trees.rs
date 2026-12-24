//! The raw trees of the statements of some files, to compare them with those of the reference: a line for each statement
//! with its file, its line, its text and its tree or its error, the last two in hexadecimal.

use teseladb_rel_core::Severity;
use teseladb_rel_nodes::{Node, to_text_with_locations};
use teseladb_rel_parse::{RawParseMode, raw_parse};
use teseladb_rel_testkit::{Kit, regress};

fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

fn main() -> Result<(), std::io::Error> {
    let kit = Kit::new(&[]);
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path)?;
        let text = String::from_utf8_lossy(&bytes);
        // A file with zeros has any text between them; the others are written for the client.
        let texts: Vec<(usize, &str)> = match text.contains('\0') {
            true => text.split('\0').enumerate().collect(),
            false => regress::statements(&text).iter().map(|s| (s.line, s.text)).collect(),
        };
        for (line, text) in texts.into_iter().filter(|t| !t.1.starts_with('\\')) {
            let (kind, result) = match raw_parse(&kit.session, text, RawParseMode::Default) {
                Ok(list) => ("tree", to_text_with_locations(&Node::List(list))),
                Err(e) => {
                    assert_eq!(e.severity, Severity::Error);
                    let hint = e.fields.hint.unwrap_or_default();
                    let detail = e.fields.detail.unwrap_or_default();
                    let position = e.fields.position.map(|p| p.to_string()).unwrap_or_default();
                    (
                        "error",
                        format!("{}\0{}\0{detail}\0{hint}\0{position}", e.code.as_str(), e.message),
                    )
                }
            };
            println!("{path}\t{line}\t{}\t{kind}\t{}", hex(text), hex(&result));
        }
    }
    Ok(())
}
