//! The values a client gives to the parameters of a statement, in text or in binary, and how they are shown with an error.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, states};
use teseladb_rel_nodes::pipeline::Params;

use super::output::unsupported_format;
use teseladb_rel_txn::xact::block;

use crate::channel::Channel;
use crate::encoding;

/// An error with the text that was being read.
pub(super) type Failed = (SqlError, Option<String>);

fn input_error(kind: &str, name: &str) -> SqlError {
    let message = format!("no {kind} function available for type {name}");
    SqlError::new(states::UNDEFINED_FUNCTION, message)
}

/// Reads a value of a type. `what` names it in the error of a binary value with bytes left.
pub(super) fn read(
    s: &mut Session,
    channel: &Channel,
    type_oid: Oid,
    format: i16,
    bytes: Option<&[u8]>,
    what: &str,
) -> Result<Option<Datum>, Failed> {
    let plain = |e| (e, None);
    let info = s.type_info(type_oid).map_err(plain)?;
    let element = if info.element.is_valid() { info.element } else { type_oid };
    let (at, kind) = match format {
        0 => (0, "input"),
        1 => (2, "binary input"),
        other => return Err(plain(unsupported_format(other))),
    };
    let function = info.io[at];
    if !function.is_valid() {
        let name = info.row.str(t::TYPNAME).map_err(plain)?;
        return Err(plain(input_error(kind, name)));
    }
    let text = match (format, bytes) {
        (0, Some(b)) => {
            Some(encoding::to_server(s, channel.encoding(), b).map_err(plain)?.into_owned())
        }
        _ => None,
    };
    let given = match (&text, bytes) {
        (Some(text), _) => Some(Datum::text(text)),
        (None, bytes) => bytes.map(Datum::bytes),
    };
    let args = [given, Some(element.into()), Some(Datum::Int4(-1))];
    match s.call(function, Oid::INVALID, &args) {
        Ok(value) => Ok(value),
        // The function that reads a binary value has to read all its bytes.
        Err(e) if format == 1 && e.code == states::INVALID_BINARY_REPRESENTATION => {
            let incorrect = format!("incorrect binary data format in {what}");
            let same = e.message.starts_with("incorrect binary data format");
            Err(plain(if same { SqlError { message: incorrect, ..e } } else { e }))
        }
        Err(e) => Err((e, text)),
    }
}

/// A text between quotes, cut to so many bytes; a negative limit is none.
pub(super) fn quoted(text: &str, limit: i64) -> String {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let dots = if end < text.len() { "..." } else { "" };
    format!("'{}{dots}'", text[..end].replace('\'', "''"))
}

/// The parameters of a statement for the context of an error or for the log, or `None` when they are not shown.
pub(super) fn shown(s: &mut Session, params: &Params, limit: i64) -> Option<String> {
    if limit == 0 || params.is_empty() || block::is_aborted_transaction_block_state(s) {
        return None;
    }
    let mut all = Vec::with_capacity(params.len());
    for (i, (type_oid, value)) in params.iter().enumerate() {
        let text = match value {
            None => "NULL".to_owned(),
            Some(value) => {
                let output = s.type_info(*type_oid).ok()?.io[1];
                let text = s.call(output, Oid::INVALID, &[Some(value.clone())]).ok()??;
                quoted(text.as_str().ok()?, limit)
            }
        };
        all.push(format!("${} = {text}", i + 1));
    }
    Some(all.join(", "))
}

/// Adds to an error the parameters of the portal that failed.
pub(super) fn with_params(s: &mut Session, e: SqlError, portal: &str, params: &Params) -> SqlError {
    let limit = s.guc.int("log_parameter_max_length_on_error", 0);
    match shown(s, params, limit) {
        None => e,
        Some(text) if portal.is_empty() => {
            e.within(format!("unnamed portal with parameters: {text}"))
        }
        Some(text) => e.within(format!("portal \"{portal}\" with parameters: {text}")),
    }
}

#[cfg(test)]
mod tests {
    use super::quoted;

    #[test]
    fn a_value_is_quoted_and_cut() {
        assert_eq!(quoted("it's", -1), "'it''s'");
        assert_eq!(quoted("abcdef", 3), "'abc...'");
        assert_eq!(quoted("a\u{f1}o", 2), "'a...'");
        assert_eq!(quoted("abc", 0), "'...'");
    }
}
