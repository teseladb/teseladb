//! Writes a path.

use teseladb_rel_core::{Session, SqlResult};

use super::flat::{Node, open};
use super::kind::Kind;
use crate::json::write::escape;

/// The text of a path.
pub(super) fn to_text(s: &mut Session, bytes: &[u8]) -> SqlResult<Vec<u8>> {
    let (lax, first) = open(bytes)?;
    let mut out = if lax { Vec::new() } else { b"strict ".to_vec() };
    path(s, first, false, true, &mut out)?;
    Ok(out)
}

/// Writes the arguments of a method.
fn call(s: &mut Session, node: &Node<'_>, args: usize, out: &mut Vec<u8>) -> SqlResult<()> {
    out.push(b'.');
    out.extend_from_slice(node.kind.name().as_bytes());
    out.push(b'(');
    for n in 0..args {
        let arg = if n == 0 { node.left()? } else { node.right()? };
        if let Some(arg) = arg {
            if n > 0 {
                out.push(b',');
            }
            path(s, arg, false, false, out)?;
        }
    }
    out.push(b')');
    Ok(())
}

fn operand(s: &mut Session, node: Node<'_>, of: Kind, out: &mut Vec<u8>) -> SqlResult<()> {
    path(s, node, false, node.kind.priority() <= of.priority(), out)
}

fn level(n: u32) -> String {
    if n == u32::MAX { "last".into() } else { n.to_string() }
}

/// Writes an item and those after it. `in_key` says whether it goes after another one, and `brackets`, whether an operator
/// goes between parentheses.
fn path(
    s: &mut Session,
    first: Node<'_>,
    mut in_key: bool,
    mut brackets: bool,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    s.check_stack()?;
    let mut node = first;
    loop {
        s.check()?;
        item(s, &node, in_key, brackets, out)?;
        let Some(next) = node.next()? else { return Ok(()) };
        (node, in_key, brackets) = (next, true, true);
    }
}

fn item(
    s: &mut Session,
    node: &Node<'_>,
    in_key: bool,
    brackets: bool,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    let kind = node.kind;
    let put = |out: &mut Vec<u8>, text: &str| out.extend_from_slice(text.as_bytes());
    match kind {
        Kind::Null | Kind::Current | Kind::Root | Kind::Last | Kind::AnyArray => {
            put(out, kind.name());
        }
        Kind::String => escape(node.text()?, out),
        Kind::Numeric => {
            let text = node.number()?.to_text();
            put(out, &if node.has_next() { format!("({text})") } else { text });
        }
        Kind::Bool => put(out, if node.boolean()? { "true" } else { "false" }),
        Kind::And
        | Kind::Or
        | Kind::Equal
        | Kind::NotEqual
        | Kind::Less
        | Kind::Greater
        | Kind::LessOrEqual
        | Kind::GreaterOrEqual
        | Kind::Add
        | Kind::Sub
        | Kind::Mul
        | Kind::Div
        | Kind::Mod
        | Kind::StartsWith => {
            let (left, right) = node.args()?;
            put(out, if brackets { "(" } else { "" });
            operand(s, left, kind, out)?;
            put(out, &format!(" {} ", kind.name()));
            operand(s, right, kind, out)?;
            put(out, if brackets { ")" } else { "" });
        }
        Kind::Not | Kind::Filter | Kind::Exists | Kind::IsUnknown => {
            put(
                out,
                match kind {
                    Kind::Not => "!(",
                    Kind::Filter => "?(",
                    Kind::Exists => "exists (",
                    _ => "(",
                },
            );
            path(s, node.arg()?, false, false, out)?;
            put(out, if kind == Kind::IsUnknown { ") is unknown" } else { ")" });
        }
        Kind::Plus | Kind::Minus => {
            put(out, if brackets { "(" } else { "" });
            put(out, kind.name());
            operand(s, node.arg()?, kind, out)?;
            put(out, if brackets { ")" } else { "" });
        }
        Kind::AnyKey => put(out, if in_key { ".*" } else { "*" }),
        Kind::IndexArray => {
            out.push(b'[');
            for (n, subscript) in node.subscripts()?.enumerate() {
                let (from, to) = subscript?;
                put(out, if n > 0 { "," } else { "" });
                path(s, from, false, false, out)?;
                if let Some(to) = to {
                    put(out, " to ");
                    path(s, to, false, false, out)?;
                }
            }
            out.push(b']');
        }
        Kind::Any => {
            put(out, if in_key { "." } else { "" });
            put(
                out,
                &match node.levels()? {
                    (0, u32::MAX) => "**".into(),
                    (from, to) if from == to => format!("**{{{}}}", level(from)),
                    (from, to) => format!("**{{{} to {}}}", level(from), level(to)),
                },
            );
        }
        Kind::Key => {
            put(out, if in_key { "." } else { "" });
            escape(node.text()?, out);
        }
        Kind::Variable => {
            out.push(b'$');
            escape(node.text()?, out);
        }
        Kind::LikeRegex => {
            let (expr, pattern, flags) = node.regex()?;
            put(out, if brackets { "(" } else { "" });
            operand(s, expr, kind, out)?;
            put(out, " like_regex ");
            escape(pattern, out);
            let letters: String = flags.letters().collect();
            if !letters.is_empty() {
                put(out, &format!(" flag \"{letters}\""));
            }
            put(out, if brackets { ")" } else { "" });
        }
        Kind::Datetime
        | Kind::Time
        | Kind::TimeTz
        | Kind::Timestamp
        | Kind::TimestampTz
        | Kind::Ltrim
        | Kind::Rtrim
        | Kind::Btrim => call(s, node, 1, out)?,
        Kind::Decimal | Kind::Replace | Kind::SplitPart => call(s, node, 2, out)?,
        _ => call(s, node, 0, out)?,
    }
    Ok(())
}
