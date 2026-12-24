//! Translated from utils/adt/varlena.c and utils/adt/quote.c of the reference (see NOTICE): texts made of several values,
//! `format`, `concat`, `string_agg` and `array_to_string` (029 FR-004).

use teseladb_rel_core::ids::pg_type::{INT2OID, INT4OID};
use teseladb_rel_core::quote::{quote_identifier, quote_literal};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use crate::numutils::parse_i32;
use crate::support::{
    Ret, agg, agg_state, agg_state_opt, append, bad_parameter, combine_states, f, get, get_opt, ok,
    type_output,
};
use crate::vector;
use crate::wire::Message;

/// The elements of an array joined, without the nulls or with a text in their place.
fn join(
    s: &mut Session,
    array: &Datum,
    separator: &[u8],
    null: Option<&[u8]>,
) -> SqlResult<Vec<u8>> {
    let array = vector::open(s, array)?;
    let (mut out, mut first) = (Vec::new(), true);
    for value in &array.values {
        let text = match (value, null) {
            (Some(value), _) => type_output(s, array.element, value)?,
            (None, Some(null)) => Datum::bytes(null),
            (None, None) => continue,
        };
        if !std::mem::take(&mut first) {
            append(&mut out, separator)?;
        }
        append(&mut out, text.as_bytes()?)?;
    }
    Ok(out)
}

fn array_to_text(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let (Some(array), Some(separator)) = (get_opt(c.args, 0)?, get_opt(c.args, 1)?) else {
        return Ok(None);
    };
    ok(join(s, array, separator, get_opt(c.args, 2)?)?)
}

/// The type of an argument, which a function that takes any value has to know.
fn type_of(c: &FnCall<'_>, n: usize, of: &str) -> SqlResult<Oid> {
    c.info
        .arg_types
        .get(n)
        .copied()
        .filter(|t| t.is_valid())
        .ok_or_else(|| SqlError::internal(format!("could not determine data type of {of}() input")))
}

fn concat(s: &mut Session, c: &mut FnCall<'_>, separator: &[u8], from: usize) -> Ret {
    if c.info.variadic {
        let Some(array) = get_opt(c.args, from)? else { return Ok(None) };
        return ok(join(s, array, separator, None)?);
    }
    let (mut out, mut first) = (Vec::new(), true);
    for (n, value) in c.args.iter().enumerate().skip(from) {
        let Some(value) = value else { continue };
        if !std::mem::take(&mut first) {
            append(&mut out, separator)?;
        }
        append(&mut out, type_output(s, type_of(c, n, "concat")?, value)?.as_bytes()?)?;
    }
    ok(out)
}

const TYPE_HINT: &str = "For a single \"%\" use \"%%\".";

/// The text of a specifier, read a byte at a time; it cannot end before its letter.
struct Specifier<'a> {
    text: &'a str,
    at: usize,
}

impl Specifier<'_> {
    fn byte(&self) -> u8 {
        self.text.as_bytes()[self.at]
    }

    fn advance(&mut self) -> SqlResult<()> {
        self.at += 1;
        if self.at < self.text.len() {
            return Ok(());
        }
        Err(bad_parameter("unterminated format() type specifier").hint(TYPE_HINT))
    }

    fn number(&mut self) -> SqlResult<Option<i32>> {
        let mut value = None;
        while self.byte().is_ascii_digit() {
            let digit = i32::from(self.byte() - b'0');
            let next = value.unwrap_or(0i32).checked_mul(10).and_then(|v| v.checked_add(digit));
            value = Some(next.ok_or_else(number_out_of_range)?);
            self.advance()?;
        }
        Ok(value)
    }

    fn argument(&self, n: i32) -> SqlResult<usize> {
        if n != 0 {
            return Ok(n as usize);
        }
        Err(bad_parameter("format specifies argument 0, but arguments are numbered from 1"))
    }

    /// Reads up to the letter: `[position$][-][width]`.
    fn read(&mut self) -> SqlResult<Options> {
        let mut options = Options { position: None, width_from: None, left: false, width: 0 };
        if let Some(n) = self.number()? {
            if self.byte() != b'$' {
                return Ok(Options { width: n, ..options });
            }
            options.position = Some(self.argument(n)?);
            self.advance()?;
        }
        while self.byte() == b'-' {
            options.left = true;
            self.advance()?;
        }
        if self.byte() != b'*' {
            options.width = self.number()?.unwrap_or(0);
            return Ok(options);
        }
        self.advance()?;
        options.width_from = Some(match self.number()? {
            None => None,
            Some(_) if self.byte() != b'$' => {
                return Err(bad_parameter("width argument position must be ended by \"$\""));
            }
            Some(n) => {
                let n = self.argument(n)?;
                self.advance()?;
                Some(n)
            }
        });
        Ok(options)
    }
}

struct Options {
    position: Option<usize>,
    /// The argument with the width: the next one, or one by its number.
    width_from: Option<Option<usize>>,
    left: bool,
    width: i32,
}

#[cold]
fn number_out_of_range() -> SqlError {
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "number is out of range")
}

fn pad(out: &mut Vec<u8>, text: &str, left: bool, width: i32) -> SqlResult<()> {
    if width == i32::MIN {
        return Err(number_out_of_range());
    }
    let left = left || width < 0;
    let spaces = (width.unsigned_abs() as usize).saturating_sub(text.chars().count());
    if out.len() + text.len() + spaces >= crate::support::MAX_ALLOC {
        return Err(SqlError::new(
            states::PROGRAM_LIMIT_EXCEEDED,
            format!(
                "string buffer exceeds maximum allowed length ({} bytes)",
                crate::support::MAX_ALLOC
            ),
        ));
    }
    let start = out.len() + if left { text.len() } else { 0 };
    out.extend_from_slice(text.as_bytes());
    out.splice(start..start, std::iter::repeat_n(b' ', spaces));
    Ok(())
}

fn text_format(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let Some(format) = get_opt::<&str>(c.args, 0)? else { return Ok(None) };
    let mut array = None;
    if c.info.variadic {
        array = Some(match get_opt(c.args, 1)? {
            Some(value) => vector::open(s, value)?,
            None => teseladb_rel_core::array::Array::vector(Oid::INVALID, vec![]),
        });
    }
    // The argument `n`, from 1, with its type.
    let argument = |n: usize| -> SqlResult<(Oid, Option<Datum>)> {
        let few = || bad_parameter("too few arguments for format()");
        match &array {
            Some(array) => Ok((array.element, array.values.get(n - 1).ok_or_else(few)?.clone())),
            None => {
                let value = c.args.get(n).ok_or_else(few)?.clone();
                Ok((type_of(c, n, "format")?, value))
            }
        }
    };
    let (mut out, mut next, mut at) = (Vec::with_capacity(format.len()), 1, 0);
    while let Some(found) = format[at..].find('%').map(|i| at + i) {
        append(&mut out, &format.as_bytes()[at..found])?;
        let mut specifier = Specifier { text: format, at: found };
        specifier.advance()?;
        at = specifier.at + 1;
        if specifier.byte() == b'%' {
            append(&mut out, b"%")?;
            continue;
        }
        let mut options = specifier.read()?;
        at = specifier.at + 1;
        let letter = specifier.byte();
        if !matches!(letter, b's' | b'I' | b'L') {
            let letter = format[specifier.at..].chars().next().unwrap_or_default();
            return Err(bad_parameter(format!(
                "unrecognized format() type specifier \"{letter}\""
            ))
            .hint(TYPE_HINT));
        }
        if let Some(from) = options.width_from {
            next = from.unwrap_or(next);
            let (of, value) = argument(next)?;
            next += 1;
            options.width = match value {
                None => 0,
                Some(Datum::Int4(width)) if of == INT4OID => width,
                Some(Datum::Int2(width)) if of == INT2OID => width.into(),
                Some(value) => parse_i32(type_output(s, of, &value)?.as_str()?)?,
            };
        }
        next = options.position.unwrap_or(next);
        let (of, value) = argument(next)?;
        next += 1;
        let text = match (letter, value) {
            (b's', None) => String::new(),
            (b'L', None) => "NULL".to_owned(),
            (_, None) => {
                return Err(SqlError::new(
                    states::NULL_VALUE_NOT_ALLOWED,
                    "null values cannot be formatted as an SQL identifier",
                ));
            }
            (_, Some(value)) => {
                let text = type_output(s, of, &value)?;
                let text = text.as_str()?;
                match letter {
                    b'I' => quote_identifier(s, text),
                    b'L' => quote_literal(text),
                    _ => text.to_owned(),
                }
            }
        };
        pad(&mut out, &text, options.left, options.width)?;
    }
    append(&mut out, &format.as_bytes()[at..])?;
    ok(out)
}

/// The rows of `string_agg`, each one after its delimiter. The first delimiter is not in the result, but it is kept: in the
/// state of a part of the rows, it goes between that part and the one before.
#[derive(Default)]
struct Joined {
    data: Vec<u8>,
    first: usize,
}

fn join_row(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let (args, value) = (c.args, get_opt::<&[u8]>(c.args, 1)?);
    if let Some(value) = value {
        let delimiter: &[u8] = get_opt(args, 2)?.unwrap_or_default();
        let state = agg_state(c, || Joined { data: vec![], first: delimiter.len() })?;
        append(&mut state.data, delimiter)?;
        append(&mut state.data, value)?;
    }
    Ok(None)
}

fn joined(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let state = agg_state_opt::<Joined>(c)?;
    Ok(state.map(|s| Datum::bytes(&s.data[s.first..])))
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("array_to_text", array_to_text),
        ("array_to_text_null", array_to_text),
        ("text_concat", |s, c| concat(s, c, b"", 0)),
        ("text_concat_ws", |s, c| {
            let Some(separator) = get_opt(c.args, 0)? else { return Ok(None) };
            concat(s, c, separator, 1)
        }),
        ("text_format", text_format),
        ("text_format_nv", text_format),
        ("string_agg_transfn", join_row),
        ("bytea_string_agg_transfn", join_row),
        ("string_agg_finalfn", joined),
        ("bytea_string_agg_finalfn", joined),
        ("string_agg_combine", |_, c| {
            combine_states(c, |all: &mut Joined, part: &Joined| {
                all.data.extend_from_slice(&part.data)
            })
        }),
        ("string_agg_serialize", |_, c| {
            let state = agg_state_opt::<Joined>(c)?;
            let state = state.ok_or_else(|| SqlError::internal("string_agg has no state"))?;
            ok([&(state.first as i32).to_be_bytes()[..], &state.data].concat())
        }),
        ("string_agg_deserialize", |_, c| {
            let mut message = Message::new(get(c.args, 0)?);
            let first = message.i32()? as usize;
            let state = Joined { first, data: message.rest().to_vec() };
            agg(c)?.internal = Some(Box::new(state));
            Ok(None)
        }),
        ("quote_ident", |s, c| ok(quote_identifier(s, get(c.args, 0)?))),
        ("quote_literal", f!(|v: &str| quote_literal(v))),
        ("quote_nullable", |_, c| {
            ok(get_opt(c.args, 0)?.map_or_else(|| "NULL".to_owned(), quote_literal))
        }),
    ]);
}
