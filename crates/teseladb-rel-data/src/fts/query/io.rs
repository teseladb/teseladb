//! The text and the binary form of a `tsquery`. Translated from utils/adt/tsquery.c of the reference (see NOTICE).

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use super::parse::{Style, parse};
use super::{HEADER, ITEM, Item, MAX_SIZE, Node, OPERAND, OPERATOR, Op, Operand, Query};
use super::{clean, crc, value_or_empty};
use crate::fts::vector::{MAX_BYTES, MAX_PLACE, MAX_WORD};
use crate::support::wire::Message;
use crate::support::{Fail, Read, finish};

fn tsqueryin(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let noisy = call.state.soft_error.is_none();
    let text = call.arg_str(0)?;
    let tree = parse(s, text, Style::Operators, noisy, &mut |_, parser, word, weights, prefix| {
        parser.add_word(word, weights, prefix)
    });
    let value: Read<_> = tree.and_then(|t| value_or_empty(t.as_ref()).map_err(Fail::Hard));
    finish(call, value.map(Some))
}

/// Writes a query as it is read, with the parentheses it needs.
fn write(node: &Node, around: i32, right_of_phrase: bool, out: &mut Vec<u8>) {
    let (op, distance, children) = match node {
        Node::Operand(operand) => return write_operand(operand, out),
        Node::Operator { op, distance, children } => (*op, *distance, children),
        Node::Stop | Node::Kept(_) => return,
    };
    let priority = op.priority();
    let parentheses = priority < around || op == Op::Phrase && right_of_phrase;
    if parentheses {
        out.extend_from_slice(b"( ");
    }
    match (&children[..], op) {
        ([only], _) => {
            out.push(b'!');
            write(only, priority, false, out);
        }
        ([right, left], _) => {
            write(left, priority, false, out);
            match op {
                Op::Or => out.extend_from_slice(b" | "),
                Op::Phrase if distance == 1 => out.extend_from_slice(b" <-> "),
                Op::Phrase => out.extend_from_slice(format!(" <{distance}> ").as_bytes()),
                Op::And | Op::Not => out.extend_from_slice(b" & "),
            }
            write(right, priority, op == Op::Phrase, out);
        }
        _ => {}
    }
    if parentheses {
        out.extend_from_slice(b" )");
    }
}

fn write_operand(operand: &Operand<Vec<u8>>, out: &mut Vec<u8>) {
    crate::fts::vector::io::quoted(&operand.word, out);
    if operand.weights == 0 && !operand.prefix {
        return;
    }
    out.push(b':');
    if operand.prefix {
        out.push(b'*');
    }
    out.extend((0..4).rev().filter(|bit| operand.weights >> bit & 1 == 1).map(|bit| b'D' - bit));
}

fn tsqueryout(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut out = Vec::new();
    if let Some(tree) = Query::new(call.arg(0)?)?.tree(s)? {
        write(&tree, -1, false, &mut out);
    }
    Ok(Some(Datum::bytes(out)))
}

fn tsquerytree(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut out = Vec::new();
    if let Some(tree) = Query::new(call.arg(0)?)?.tree(s)? {
        match clean::without_negations(tree) {
            Some(left) => write(&left, -1, false, &mut out),
            None => out.push(b'T'),
        }
    }
    Ok(Some(Datum::bytes(out)))
}

fn tsquerysend(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let query = Query::new(call.arg(0)?)?;
    let mut out = (query.len() as u32).to_be_bytes().to_vec();
    for item in query.items() {
        match item {
            Item::Operand(o) => {
                out.extend_from_slice(&[OPERAND, o.weights, u8::from(o.prefix)]);
                out.extend_from_slice(o.word);
                out.push(0);
            }
            Item::Operator { op, distance, .. } => {
                out.extend_from_slice(&[OPERATOR, op as u8]);
                if op == Op::Phrase {
                    out.extend_from_slice(&distance.to_be_bytes());
                }
            }
        }
    }
    Ok(Some(Datum::bytes(out)))
}

fn invalid<T>(what: &str) -> SqlResult<T> {
    Err(SqlError::internal(format!("invalid tsquery: {what}")))
}

enum Received<'a> {
    Operand(Operand<&'a [u8]>),
    Operator(Op, i16),
}

fn receive_item<'a>(
    message: &mut Message<'a>,
    bytes: &mut usize,
    last: bool,
) -> SqlResult<Received<'a>> {
    match message.u8()? {
        OPERAND => {
            let (weights, prefix) = (message.u8()?, message.u8()? != 0);
            let word = message.string()?;
            if weights > 0xf {
                return invalid("invalid weight bitmap");
            }
            if word.is_empty() {
                return invalid("empty operand");
            }
            if word.len() > MAX_WORD {
                return invalid("operand too long");
            }
            if *bytes > MAX_BYTES {
                return invalid("total operand length exceeded");
            }
            *bytes += word.len() + 1;
            Ok(Received::Operand(Operand { weights, prefix, crc: crc(word), word }))
        }
        OPERATOR => {
            let code = message.u8()?;
            let Some(op) = Op::of(code) else {
                return invalid(&format!("unrecognized operator type {}", code as i8));
            };
            if last {
                return Err(SqlError::internal("invalid pointer to right operand"));
            }
            let mut distance = 0;
            if op == Op::Phrase {
                distance = message.u16()?;
                if distance > MAX_PLACE {
                    return invalid(&format!("invalid phrase distance {distance}"));
                }
            }
            Ok(Received::Operator(op, distance as i16))
        }
        code => Err(SqlError::internal(format!("unrecognized tsquery node type: {}", code as i8))),
    }
}

fn build(s: &mut Session, items: &mut std::vec::IntoIter<Received<'_>>) -> SqlResult<Node> {
    s.check_stack()?;
    Ok(match items.next() {
        None => return Err(SqlError::internal("malformed tsquery: operand not found")),
        Some(Received::Operand(Operand { weights, prefix, crc, word })) => {
            Node::Operand(Operand { weights, prefix, crc, word: word.to_vec() })
        }
        Some(Received::Operator(op, distance)) => {
            let mut children = vec![build(s, items)?];
            if op != Op::Not {
                children.push(build(s, items)?);
            }
            Node::Operator { op, distance, children }
        }
    })
}

fn tsqueryrecv(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut message = Message::new(call.arg_bytes(0)?);
    let len = message.u32()? as usize;
    if len > (MAX_SIZE - HEADER) / ITEM {
        return Err(SqlError::internal("invalid size of tsquery"));
    }
    let (mut items, mut bytes) = (Vec::new(), 0);
    for n in 0..len {
        items.push(receive_item(&mut message, &mut bytes, n + 1 == len)?);
    }
    if len == 0 {
        return Ok(Some(super::empty()));
    }
    let mut items = items.into_iter();
    let tree = build(s, &mut items)?;
    if items.next().is_some() {
        return Err(SqlError::internal("malformed tsquery: extra nodes"));
    }
    tree.value().map(Some)
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("tsqueryin", tsqueryin),
        ("tsqueryout", tsqueryout),
        ("tsquerysend", tsquerysend),
        ("tsqueryrecv", tsqueryrecv),
        ("tsquerytree", tsquerytree),
    ]);
}
