//! `fuzzystrmatch`: how alike two texts are, by their letters or by how they sound.

mod chart;
mod daitch_mokotoff;
mod dmetaphone;
mod metaphone;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::levenshtein::{Costs, levenshtein as distance};
use teseladb_rel_core::{Datum, Extension, FnCall, PgFn, Session, SqlError, SqlResult, states};

use crate::support::upper;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "fuzzystrmatch",
    control: include_str!("../../sql/fuzzystrmatch/fuzzystrmatch.control"),
    scripts: &[
        ("1.1", include_str!("../../sql/fuzzystrmatch/fuzzystrmatch--1.1.sql")),
        ("1.0--1.1", include_str!("../../sql/fuzzystrmatch/fuzzystrmatch--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../../sql/fuzzystrmatch/fuzzystrmatch--1.1--1.2.sql")),
    ],
    library: "fuzzystrmatch",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("levenshtein", |_, c| between(c, Costs::ONE, None)),
    ("levenshtein_with_costs", |_, c| between(c, costs(c)?, None)),
    ("levenshtein_less_equal", |_, c| between(c, Costs::ONE, Some(c.arg_i32(2)?))),
    ("levenshtein_less_equal_with_costs", |_, c| between(c, costs(c)?, Some(c.arg_i32(5)?))),
    ("metaphone", metaphone),
    ("soundex", |_, c| text(metaphone::soundex(c.arg_str(0)?))),
    ("difference", difference),
    ("dmetaphone", |s, c| double_metaphone(s, c, 0)),
    ("dmetaphone_alt", |s, c| double_metaphone(s, c, 1)),
    ("daitch_mokotoff", daitch_mokotoff),
];

/// The longest text and code of `metaphone`, in bytes.
const MAX_METAPHONE: usize = 255;

fn text(text: impl AsRef<str>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::text(text)))
}

fn costs(call: &FnCall<'_>) -> SqlResult<Costs> {
    Ok(Costs { insert: call.arg_i32(2)?, remove: call.arg_i32(3)?, substitute: call.arg_i32(4)? })
}

fn between(call: &FnCall<'_>, costs: Costs, max: Option<i32>) -> SqlResult<Option<Datum>> {
    // A negative limit is none.
    let max = max.and_then(|m| u32::try_from(m).ok());
    Ok(Some(distance(call.arg_str(0)?, call.arg_str(1)?, costs, max, false)?.into()))
}

fn metaphone(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let word = call.arg_str(0)?;
    if word.is_empty() {
        return text("");
    }
    let too_long = |what| {
        SqlError::new(
            states::INVALID_PARAMETER_VALUE,
            format!("{what} exceeds the maximum length of {MAX_METAPHONE} bytes"),
        )
    };
    if word.len() > MAX_METAPHONE {
        return Err(too_long("argument"));
    }
    match usize::try_from(call.arg_i32(1)?) {
        Ok(length) if length > MAX_METAPHONE => Err(too_long("output")),
        Ok(length) if length > 0 => text(metaphone::metaphone(word, length)),
        _ => Err(SqlError::new(
            states::ZERO_LENGTH_CHARACTER_STRING,
            "output cannot be empty string",
        )),
    }
}

fn difference(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (a, b) = (metaphone::soundex(call.arg_str(0)?), metaphone::soundex(call.arg_str(1)?));
    let digit = |code: &str, i: usize| code.as_bytes().get(i).copied();
    let same = (0..metaphone::SOUNDEX).filter(|&i| digit(&a, i) == digit(&b, i)).count();
    Ok(Some((same as i32).into()))
}

fn double_metaphone(
    s: &mut Session,
    call: &mut FnCall<'_>,
    which: usize,
) -> SqlResult<Option<Datum>> {
    let word = call.arg_str(0)?;
    let upper = upper(s, call.collation, &format!("{word}{}", dmetaphone::PADDING))?;
    text(&dmetaphone::codes(upper.as_str()?, word.len())[which])
}

fn daitch_mokotoff(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(codes) = daitch_mokotoff::codes(call.arg_str(0)?) else {
        return Ok(None);
    };
    let layout = s.type_info(TEXTOID)?.layout;
    let codes = codes.into_iter().map(|c| Some(Datum::bytes(c))).collect();
    Ok(Some(Array::vector(TEXTOID, codes).to_datum(layout)?))
}
