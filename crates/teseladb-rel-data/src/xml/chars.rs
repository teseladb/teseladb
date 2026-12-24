//! Which characters may be in a document and in its names.

use super::classes::{BASE_CHAR, COMBINING, DIGIT, EXTENDER, IDEOGRAPHIC};

fn is_in(ranges: &[(u32, u32)], c: char) -> bool {
    let c = u32::from(c);
    let after = ranges.partition_point(|(_, last)| *last < c);
    ranges.get(after).is_some_and(|(first, _)| *first <= c)
}

pub(super) fn is_blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// `Char` of the specification.
pub(super) fn is_char(c: u32) -> bool {
    matches!(c, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x1_0000..=0x10_FFFF)
}

/// Whether a name may start with it, by the first editions of XML 1.0, the ones of the names of SQL/XML.
pub(super) fn starts_old_name(c: char) -> bool {
    is_in(BASE_CHAR, c) || is_in(IDEOGRAPHIC, c) || c == '_' || c == ':'
}

/// Whether it may be in a name, by the first editions of XML 1.0.
pub(super) fn is_in_old_name(c: char) -> bool {
    starts_old_name(c)
        || matches!(c, '.' | '-')
        || is_in(DIGIT, c)
        || is_in(COMBINING, c)
        || is_in(EXTENDER, c)
}

/// `NameStartChar`, of the fifth edition.
pub(super) fn starts_name(c: char) -> bool {
    matches!(c, ':' | '_' | 'a'..='z' | 'A'..='Z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}'
        | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}'
        | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}'
        | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

/// `NameChar`, of the fifth edition.
pub(super) fn is_in_name(c: char) -> bool {
    starts_name(c)
        || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// Whether a text is a reference to a resource, by RFC 3986, and in that case whether it says its scheme.
pub(super) fn uri_scheme(text: &str) -> Option<bool> {
    let (text, fragment) = match text.split_once('#') {
        Some((before, after)) => (before, Some(after)),
        None => (text, None),
    };
    if !fragment.is_none_or(|f| is_made_of(f, b":@/?[]")) {
        return None;
    }
    let (path, query) = match text.split_once('?') {
        Some((before, after)) => (before, Some(after)),
        None => (text, None),
    };
    if !query.is_none_or(|q| is_made_of(q, b":@/?")) {
        return None;
    }
    if let Some((scheme, rest)) = path.split_once(':')
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        && is_place(rest)
    {
        return Some(true);
    }
    // The first part of a relative path has no colon.
    let first = path.split('/').next().unwrap_or("");
    (!first.contains(':') && is_place(path)).then_some(false)
}

/// The host and the path of a reference.
fn is_place(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("//") else { return is_made_of(text, b":@/") };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = match host.rsplit_once('@') {
        Some((user, host)) if is_made_of(user, b":") => host,
        Some(_) => return false,
        None => host,
    };
    let (host, port) = match host.strip_prefix('[') {
        Some(literal) => match literal.split_once(']') {
            Some((_, port)) => ("", port),
            None => return false,
        },
        None => host.split_at(host.find(':').unwrap_or(host.len())),
    };
    let port_is_right = port.is_empty()
        || port.strip_prefix(':').is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()));
    port_is_right && is_made_of(host, b"") && is_made_of(path, b":@/")
}

/// Whether a text only has the letters every part of a reference may have and some others.
fn is_made_of(text: &str, others: &[u8]) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(&b) = bytes.get(at) {
        let is_escape =
            || bytes[at + 1..].iter().take(2).filter(|b| b.is_ascii_hexdigit()).count() == 2;
        match b {
            b'%' if is_escape() => at += 3,
            _ if b.is_ascii_alphanumeric()
                || b"-._~!$&'()*+,;=".contains(&b)
                || others.contains(&b) =>
            {
                at += 1;
            }
            _ => return false,
        }
    }
    true
}
