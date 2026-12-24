//! The names of SQL as names of XML, and back.

use teseladb_rel_core::SqlResult;

use super::chars::{is_in_old_name, starts_old_name};

/// The name of XML of an identifier. What it cannot have goes as `_x…_`, with its number. With `fully`, also the colons
/// that are not at its start and an `xml` that is; with `periods`, the points too.
pub(super) fn to_xml(identifier: &str, fully: bool, periods: bool) -> String {
    let mut out = String::with_capacity(identifier.len());
    for (at, c) in identifier.char_indices() {
        let rest = &identifier[at..];
        let is_first = at == 0;
        let is_reserved = || rest.get(..3).is_some_and(|start| start.eq_ignore_ascii_case("xml"));
        if c == ':' && (is_first || fully) {
            out.push_str("_x003A_");
        } else if rest.starts_with("_x") {
            out.push_str("_x005F_");
        } else if fully && is_first && is_reserved() {
            out.push_str(if c == 'x' { "_x0078_" } else { "_x0058_" });
        } else if periods && c == '.' {
            out.push_str("_x002E_");
        } else if if is_first { starts_old_name(c) } else { is_in_old_name(c) } {
            out.push(c);
        } else {
            out.push_str(&format!("_x{:04X}_", u32::from(c)));
        }
    }
    out
}

/// What the analysis of a statement asks for the names of its elements.
pub(super) fn of_statement(identifier: &str, fully: bool) -> SqlResult<String> {
    Ok(to_xml(identifier, fully, false))
}

/// A name of several parts, such as those of the types.
pub(super) fn of_parts(kind: &str, parts: &[Option<&str>]) -> String {
    let mut out = to_xml(kind, true, true);
    for part in parts.iter().flatten() {
        out.push('.');
        out.push_str(&to_xml(part, true, true));
    }
    out
}
