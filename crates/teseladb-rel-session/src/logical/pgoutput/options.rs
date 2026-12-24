//! `parse_output_parameters`, with what `pgoutput_startup` checks of them.

use teseladb_rel_core::{SqlError, SqlResult, SqlState, states};

use crate::guc::check::split;
use crate::logical::proto::{
    MAX_VERSION, MIN_VERSION, PARALLEL_VERSION, STREAM_VERSION, TWO_PHASE_VERSION,
};

/// What who reads asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::logical) struct Options {
    /// The names of the publications.
    pub(in crate::logical) publications: Vec<String>,
    /// Whether the values go in binary when their type can.
    pub(in crate::logical) binary: bool,
    /// Whether the messages of `pg_logical_emit_message` go too.
    pub(in crate::logical) messages: bool,
    /// Whether what came from another server is left out.
    pub(in crate::logical) no_origin: bool,
}

fn error<T>(code: SqlState, text: impl Into<String>) -> SqlResult<T> {
    Err(SqlError::new(code, text))
}

/// `defGetBoolean` of a text.
fn boolean(name: &str, value: &str) -> SqlResult<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "on" => Ok(true),
        "false" | "off" => Ok(false),
        _ => error(states::SYNTAX_ERROR, format!("{name} requires a Boolean value")),
    }
}

/// `defGetStreamingMode`: from which version it can be asked for, 0 when it is not.
fn streaming(name: &str, value: &str) -> SqlResult<u32> {
    match value.to_ascii_lowercase().as_str() {
        "false" | "off" => Ok(0),
        "true" | "on" => Ok(STREAM_VERSION),
        "parallel" => Ok(PARALLEL_VERSION),
        _ => {
            let text = format!("{name} requires a Boolean value or \"parallel\"");
            error(states::SYNTAX_ERROR, text)
        }
    }
}

/// `strtoul` of all of a text: a sign is good, and a negative number is the one that added to it gives nothing.
fn version(value: &str) -> SqlResult<u32> {
    let text = value.trim_ascii_start();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let is_number = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    let parsed = digits.parse::<u64>().ok().filter(|_| is_number);
    let Some(parsed) = parsed else {
        return error(states::INVALID_PARAMETER_VALUE, "invalid proto_version");
    };
    let parsed = if negative { parsed.wrapping_neg() } else { parsed };
    u32::try_from(parsed).or_else(|_| {
        let text = format!("proto_version \"{value}\" out of range");
        error(states::INVALID_PARAMETER_VALUE, text)
    })
}

impl Options {
    /// Reads them and checks that what they ask for can be done.
    pub(in crate::logical) fn parse(given: &[(String, String)]) -> SqlResult<Options> {
        let mut options = Options::default();
        let mut proto_version = None;
        let (mut stream, mut two_phase) = (0, false);
        let mut names = None;
        let mut seen: Vec<&str> = Vec::new();
        for (name, value) in given {
            let known = [
                "proto_version",
                "publication_names",
                "binary",
                "messages",
                "streaming",
                "two_phase",
                "origin",
            ];
            if !known.contains(&name.as_str()) {
                return Err(SqlError::internal(format!("unrecognized pgoutput option: {name}")));
            }
            if name != "proto_version" && seen.contains(&name.as_str()) {
                return error(states::SYNTAX_ERROR, "conflicting or redundant options");
            }
            match name.as_str() {
                "proto_version" if proto_version.is_some() => {
                    return error(states::SYNTAX_ERROR, "conflicting or redundant options");
                }
                "proto_version" => proto_version = Some(version(value)?),
                "publication_names" => {
                    let Some(all) = split(value) else {
                        return error(states::INVALID_NAME, "invalid publication_names syntax");
                    };
                    names = Some(all);
                }
                "binary" => options.binary = boolean(name, value)?,
                "messages" => options.messages = boolean(name, value)?,
                "streaming" => stream = streaming(name, value)?,
                "two_phase" => two_phase = boolean(name, value)?,
                _ => match value.to_ascii_lowercase().as_str() {
                    "none" => options.no_origin = true,
                    "any" => options.no_origin = false,
                    _ => {
                        let text = format!("unrecognized origin value: \"{value}\"");
                        return error(states::INVALID_PARAMETER_VALUE, text);
                    }
                },
            }
            seen.push(name);
        }
        let missing = |name: &str| {
            SqlError::new(states::INVALID_PARAMETER_VALUE, format!("option \"{name}\" missing"))
        };
        let proto_version = proto_version.ok_or_else(|| missing("proto_version"))?;
        options.publications = names.ok_or_else(|| missing("publication_names"))?;
        check_version(proto_version, stream, two_phase)?;
        Ok(options)
    }
}

fn check_version(given: u32, stream: u32, two_phase: bool) -> SqlResult<()> {
    let limit = if given > MAX_VERSION {
        Some((MAX_VERSION, "lower"))
    } else if given < MIN_VERSION {
        Some((MIN_VERSION, "higher"))
    } else {
        None
    };
    if let Some((limit, or)) = limit {
        let given = given.cast_signed();
        return error(
            states::FEATURE_NOT_SUPPORTED,
            format!(
                "client sent proto_version={given} but server only supports protocol {limit} or {or}"
            ),
        );
    }
    let lacks = |what: &str, need: u32| {
        error(
            states::INVALID_PARAMETER_VALUE,
            format!(
                "requested proto_version={given} does not support {what}, need {need} or higher"
            ),
        )
    };
    if given < stream {
        let what = if stream == PARALLEL_VERSION { "parallel streaming" } else { "streaming" };
        return lacks(what, stream);
    }
    if two_phase {
        if given < TWO_PHASE_VERSION {
            return lacks("two-phase commit", TWO_PHASE_VERSION);
        }
        let text = "two-phase commit requested, but not supported by output plugin";
        return error(states::INVALID_PARAMETER_VALUE, text);
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn parse(given: &[(&str, &str)]) -> Result<Options, String> {
        let owned: Vec<_> = given.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
        Options::parse(&owned).map_err(|e| e.message)
    }

    #[test]
    fn what_is_asked_for_is_checked() {
        let names = ("publication_names", "a, \"B c\"");
        let options = parse(&[
            ("proto_version", " +4"),
            names,
            ("origin", "NONE"),
            ("streaming", "parallel"),
        ]);
        let options = options.unwrap();
        assert_eq!(options.publications, ["a", "B c"]);
        assert!(options.no_origin && !options.binary && !options.messages);
        let fails =
            |given: &[(&str, &str)], text: &str| assert_eq!(parse(given).unwrap_err(), text);
        fails(&[], "option \"proto_version\" missing");
        fails(&[("proto_version", "1")], "option \"publication_names\" missing");
        fails(&[("proto_version", "x")], "invalid proto_version");
        fails(&[("proto_version", "1 ")], "invalid proto_version");
        fails(&[("proto_version", "4294967296")], "proto_version \"4294967296\" out of range");
        fails(
            &[("proto_version", "1"), ("proto_version", "1")],
            "conflicting or redundant options",
        );
        fails(&[("binary", "1"), names], "binary requires a Boolean value");
        fails(&[("streaming", "x")], "streaming requires a Boolean value or \"parallel\"");
        fails(&[("origin", "x")], "unrecognized origin value: \"x\"");
        fails(&[("zap", "x")], "unrecognized pgoutput option: zap");
        fails(&[("publication_names", "a,")], "invalid publication_names syntax");
        fails(
            &[("proto_version", "9"), names],
            "client sent proto_version=9 but server only supports protocol 4 or lower",
        );
        fails(
            &[("proto_version", "0"), names],
            "client sent proto_version=0 but server only supports protocol 1 or higher",
        );
        fails(
            &[("proto_version", "1"), names, ("streaming", "on")],
            "requested proto_version=1 does not support streaming, need 2 or higher",
        );
        fails(
            &[("proto_version", "2"), names, ("streaming", "parallel")],
            "requested proto_version=2 does not support parallel streaming, need 4 or higher",
        );
        fails(
            &[("proto_version", "2"), names, ("two_phase", "on")],
            "requested proto_version=2 does not support two-phase commit, need 3 or higher",
        );
        fails(
            &[("proto_version", "3"), names, ("two_phase", "on")],
            "two-phase commit requested, but not supported by output plugin",
        );
    }
}
