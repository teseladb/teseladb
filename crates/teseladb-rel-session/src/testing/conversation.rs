//! Whole conversations with a client, message by message, against what a server of the reference answered to the same ones.
//! The lines with `>` are of the client and those with `<` of the server, and the words of `stages` stand for queries that
//! gave the same rows and errors there. After `@` goes where an error was.

use std::collections::VecDeque;
use std::fmt::Write;

use teseladb_rel_core::SqlResult;
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::message::Body;

use super::Client;
use crate::dispatch::{Flow, handle};

/// The bytes of a line of data, where those that are not of a text are written as in the language.
fn bytes_of(line: &str) -> Vec<u8> {
    let (mut out, mut left) = (Vec::new(), line);
    while let Some((before, after)) = left.split_once('\\') {
        out.extend_from_slice(before.as_bytes());
        let length = if after.starts_with('x') { 3 } else { 1 };
        out.push(match &after[..length] {
            "n" => b'\n',
            "r" => b'\r',
            "t" => b'\t',
            "\\" => b'\\',
            hex => u8::from_str_radix(&hex[1..], 16).expect("a byte"),
        });
        left = &after[length..];
    }
    out.extend_from_slice(left.as_bytes());
    out
}

fn shown_byte(byte: u8) -> String {
    match byte {
        b'\n' => "\\n".to_owned(),
        b'\r' => "\\r".to_owned(),
        b'\t' => "\\t".to_owned(),
        b'\\' => "\\\\".to_owned(),
        b' '..=b'~' => char::from(byte).to_string(),
        _ => format!("\\x{byte:02x}"),
    }
}

fn name(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(if text == "-" { "" } else { text }.as_bytes());
    out.push(0);
}

/// The message of a line of the client.
pub fn message(line: &str) -> Message {
    let (tag, rest) = line.split_once(' ').unwrap_or((line, ""));
    let mut body = Vec::new();
    match tag {
        "Q" | "f" => name(&mut body, rest),
        "d" => body = bytes_of(rest),
        "P" => {
            let (statement, text) = rest.split_once(' ').unwrap_or((rest, ""));
            name(&mut body, statement);
            name(&mut body, text);
            body.extend_from_slice(&0i16.to_be_bytes());
        }
        "B" => {
            let words: Vec<&str> = rest.split(' ').collect();
            name(&mut body, words[0]);
            name(&mut body, words[1]);
            body.extend_from_slice(&0i16.to_be_bytes());
            body.extend_from_slice(&(words.len() as i16 - 2).to_be_bytes());
            for value in &words[2..] {
                body.extend_from_slice(&(value.len() as i32).to_be_bytes());
                body.extend_from_slice(value.as_bytes());
            }
            body.extend_from_slice(&0i16.to_be_bytes());
        }
        "E" => {
            let (portal, count) = rest.split_once(' ').expect("a count");
            name(&mut body, portal);
            body.extend_from_slice(&count.parse::<i32>().expect("a count").to_be_bytes());
        }
        "D" | "C" => {
            let (kind, of) = rest.split_once(' ').expect("a name");
            body.extend_from_slice(kind.as_bytes());
            name(&mut body, of);
        }
        _ => {}
    }
    Message { tag: tag.as_bytes()[0], body }
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("a text")
}

/// The line of a message of the server.
fn shown(tag: u8, bytes: &[u8]) -> SqlResult<String> {
    let mut line = char::from(tag).to_string();
    let mut body = Body::new(bytes);
    let mut add = |text: String| write!(line, " {text}").expect("it is in memory");
    match tag {
        b'T' => {
            for _ in 0..body.count()? {
                let name = text(body.string()?).to_owned();
                body.take(6)?;
                add(format!("{name}:{}", body.u32()?));
                body.take(8)?;
            }
        }
        b'D' => {
            for _ in 0..body.count()? {
                let length = body.i32()?;
                add(match usize::try_from(length) {
                    Ok(length) => text(body.take(length)?).to_owned(),
                    Err(_) => "NULL".to_owned(),
                });
            }
        }
        b'E' | b'N' => {
            let (mut told, mut more, mut within) = (String::new(), String::new(), String::new());
            while body.left() > 1 {
                let field = body.byte()?;
                let value = text(body.string()?);
                match field {
                    b'V' | b'C' => told.push_str(&format!("{value} ")),
                    b'M' => told.push_str(value),
                    b'D' | b'H' => more.push_str(&format!(" | {value}")),
                    b'W' => within = format!(" @ {}", value.replace('\n', "\\n")),
                    _ => {}
                }
            }
            add(told + &more + &within);
        }
        b't' => {
            for _ in 0..body.count()? {
                add(body.u32()?.to_string());
            }
        }
        b'G' | b'H' => add(format!("{} {}", body.byte()?, body.count()?)),
        b'd' => add(bytes.iter().map(|b| shown_byte(*b)).collect()),
        b'A' => {
            // The number of the backend is of each server.
            body.i32()?;
            let channel = text(body.string()?).to_owned();
            add(format!("{channel} {}", text(body.string()?)));
        }
        b'R' => add(body.i32()?.to_string()),
        b'K' => add((bytes.len() - 4).to_string()),
        b'C' | b'Z' | b'S' => add(text(bytes).trim_end_matches('\0').replace('\0', " ")),
        _ => {}
    }
    Ok(line)
}

/// What the client was sent since the last time.
pub fn answers(c: &Client) -> VecDeque<String> {
    shown_all(&c.port.sent.take()).into()
}

/// The lines of some messages of the server.
pub fn shown_all(sent: &[u8]) -> Vec<String> {
    let (mut at, mut lines) = (0, Vec::new());
    while at < sent.len() {
        let length = i32::from_be_bytes(sent[at + 1..at + 5].try_into().expect("a length"));
        let end = at + 1 + length as usize;
        lines.push(shown(sent[at], &sent[at + 5..end]).expect("a good message"));
        at = end;
    }
    lines
}

/// Plays some conversations, each one with a client of its own, and fails with what was not answered as there.
pub fn check(conversations: &[&str], client: fn() -> Client) {
    let mut wrong = String::new();
    for conversation in conversations.iter().flat_map(|c| c.trim_end().split("\n\n")) {
        let (title, lines) = conversation.split_once('\n').expect("a title");
        let mut c = client();
        let (mut said, mut lines_of_client) = (Vec::new(), Vec::new());
        lines_of_client.extend(lines.lines().filter_map(|line| line.strip_prefix("> ")));
        let is_data = |line: &&&str| line.starts_with(['d', 'c', 'f']);
        // An error goes at once, but there the answers were read at the end of the messages that wait for one.
        let waits_for_more = |line: &&str| line.starts_with(['P', 'B', 'D', 'E', 'C']);
        let mut held = Vec::new();
        for (i, line) in lines_of_client.iter().enumerate() {
            if is_data(&line) {
                continue;
            }
            said.push(format!("> {}", line.trim_end()));
            let data: Vec<&&str> = lines_of_client[i + 1..].iter().take_while(is_data).collect();
            said.extend(data.iter().map(|line| format!("> {}", line.trim_end())));
            c.port.messages.replace(data.iter().map(|line| message(line)).collect());
            assert_eq!(handle(&mut c.kit.session, &message(line)), Flow::Next, "{line}");
            held.extend(answers(&c).iter().map(|a| format!("< {}", a.trim_end())));
            if !waits_for_more(line) {
                said.append(&mut held);
            }
        }
        said.append(&mut held);
        let expected: Vec<&str> = lines.lines().map(str::trim_end).collect();
        for (i, (given, expected)) in said.iter().zip(&expected).enumerate() {
            if given != expected {
                let before = said[i.saturating_sub(5)..i].join("\n");
                write!(wrong, "{title}\n{before}\n{given}\n  and not\n{expected}\n\n")
                    .expect("text");
                break;
            }
        }
        if said.len() != expected.len() {
            writeln!(wrong, "{title}: {} lines and not {}", said.len(), expected.len())
                .expect("text");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
