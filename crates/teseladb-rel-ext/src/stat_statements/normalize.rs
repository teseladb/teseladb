//! The text that stands for all the queries that only differ in their constants. Translated from
//! `generate_normalized_query` of contrib/pg_stat_statements/pg_stat_statements.c of the reference (see NOTICE).

use std::fmt::Write;

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_parse::jumble::{JumbleState, constant_lengths};

/// The query with a parameter in the place of each constant. `query` starts `location` bytes after the text that the
/// constants are of.
pub(super) fn normalize(
    s: &Session,
    state: &JumbleState,
    query: &str,
    location: i32,
) -> SqlResult<String> {
    let mut out = String::with_capacity(query.len() + state.locations.len() * 10);
    let (mut written, mut number) = (0, state.highest_extern_param);
    for constant in constant_lengths(s, state, query, location)? {
        // A parameter of the client stays as it is, unless its number may be that of a list.
        if constant.extern_param && !state.has_squashed_lists {
            continue;
        }
        let Some(length) = constant.length else { continue };
        let start = usize::try_from(constant.location - location).unwrap_or(0);
        let Some(before) = query.get(written..start) else { continue };
        number += 1;
        let rest = if constant.squashed { " /*, ... */" } else { "" };
        let _ = write!(out, "{before}${number}{rest}");
        written = start + usize::try_from(length).unwrap_or(0);
    }
    out.push_str(query.get(written..).unwrap_or(""));
    Ok(out)
}
