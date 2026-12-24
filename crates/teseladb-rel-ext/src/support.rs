//! What several extensions need of the server's own functions, called by their identifiers as SQL would.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::{pg_depend, pg_extension, pg_proc, pg_type};
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_types::collation::{Class, Locale, locale};

/// Calls a function of the server that gives no null, by the default collation.
pub(crate) fn call(s: &mut Session, function: Oid, args: &[Datum]) -> SqlResult<Datum> {
    call_by(s, function, DEFAULT_COLLATION_OID, args)
}

fn call_by(s: &mut Session, function: Oid, collation: Oid, args: &[Datum]) -> SqlResult<Datum> {
    let args: Vec<Option<Datum>> = args.iter().cloned().map(Some).collect();
    s.call(function, collation, &args)?
        .ok_or_else(|| SqlError::internal(format!("function {function} returned a null")))
}

/// The text in upper case, by the rules of a collation.
pub(crate) fn upper(s: &mut Session, collation: Oid, text: &str) -> SqlResult<Datum> {
    call_by(s, functions::F_UPPER_TEXT, collation, &[Datum::text(text)])
}

/// The text in lower case, by the rules of the database.
pub(crate) fn lower(s: &mut Session, text: &str) -> SqlResult<Datum> {
    Ok(database_locale(s)?.lower(text).into())
}

/// The rules of the database for its letters.
pub(crate) fn database_locale(s: &mut Session) -> SqlResult<Rc<Locale>> {
    locale(s, DEFAULT_COLLATION_OID)
}

/// Whether a character is a letter or a digit.
pub(crate) fn is_word(locale: &Locale, c: char) -> bool {
    locale.is(c.into(), Class::Alnum)
}

/// The CRC-32 the first releases of the reference worked out, whose results are stored in indexes: the table of the
/// reflected polynomial used as if it were not reflected.
pub(crate) fn legacy_crc32(bytes: impl IntoIterator<Item = u8>) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    let step = |crc: u32, byte: u8| TABLE[usize::from((crc >> 24) as u8 ^ byte)] ^ (crc << 8);
    !bytes.into_iter().fold(u32::MAX, step)
}

/// An integer option of a class of operators: its name, the value it has when it is not given and its bounds.
pub(crate) struct IntOption {
    pub name: &'static str,
    pub default: i32,
    pub min: i32,
    pub max: i32,
}

/// Reads the options given to a class that has a single one.
pub(crate) fn int_option(given: &[(String, String)], option: &IntOption) -> SqlResult<i32> {
    let wrong = |message: String| SqlError::new(states::INVALID_PARAMETER_VALUE, message);
    let mut value = None;
    for (name, text) in given {
        if name != option.name {
            return Err(wrong(format!("unrecognized parameter \"{name}\"")));
        }
        if value.is_some() {
            return Err(wrong(format!("parameter \"{name}\" specified more than once")));
        }
        let read = integer(text)
            .ok_or_else(|| wrong(format!("invalid value for integer option \"{name}\": {text}")))?;
        if read < option.min || read > option.max {
            let IntOption { min, max, .. } = option;
            return Err(wrong(format!("value {text} out of bounds for option \"{name}\""))
                .detail(format!("Valid values are between \"{min}\" and \"{max}\".")));
        }
        value = Some(read);
    }
    Ok(value.unwrap_or(option.default))
}

/// An integer as the options are written: in decimal, octal after a 0, hexadecimal after `0x`, or with decimals, rounded.
fn integer(text: &str) -> Option<i32> {
    let text = text.trim_ascii();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let value = if let Some(hex) = digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()?
    } else if digits.len() > 1
        && digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        i64::from_str_radix(digits, 8).ok()?
    } else {
        let value = digits.parse::<f64>().ok()?.round_ties_even();
        (value <= f64::from(i32::MAX) + 1.0).then_some(value as i64)?
    };
    i32::try_from(if negative { -value } else { value }).ok()
}

/// Calls the estimate that the server has for its own operators with the arguments of this call, for another operator if one
/// is given, which is the argument 1.
pub(crate) fn built_in(
    s: &mut Session,
    c: &mut FnCall<'_>,
    function: Oid,
    operator: Option<i32>,
) -> SqlResult<Option<Datum>> {
    let info = s.function(function)?;
    let mut args = c.args.to_vec();
    if let Some(operator) = operator {
        args[1] = Some(Oid(operator as u32).into());
    }
    s.invoke(&mut FnCall { args: &args, collation: c.collation, info: &info, state: c.state })
}

/// What says in `pg_depend` that an object is of an extension.
const OF_EXTENSION: u8 = b'e';

/// The type with this name of the extension that a function is of, if there is one.
pub(crate) fn sibling_type(s: &mut Session, function: Oid, name: &str) -> SqlResult<Option<Oid>> {
    let catalog = s.catalog();
    let relation = pg_depend::DEPEND_RELATION_ID;
    let owner = [
        (pg_depend::CLASSID, pg_proc::PROCEDURE_RELATION_ID.into()),
        (pg_depend::OBJID, function.into()),
        (pg_depend::REFCLASSID, pg_extension::EXTENSION_RELATION_ID.into()),
        (pg_depend::DEPTYPE, OF_EXTENSION.into()),
    ];
    let Some(extension) = catalog.scan(s, relation, &owner)?.first().cloned() else {
        return Ok(None);
    };
    let types = [
        (pg_depend::REFCLASSID, pg_extension::EXTENSION_RELATION_ID.into()),
        (pg_depend::REFOBJID, extension.oid(pg_depend::REFOBJID)?.into()),
        (pg_depend::CLASSID, pg_type::TYPE_RELATION_ID.into()),
        (pg_depend::DEPTYPE, OF_EXTENSION.into()),
    ];
    for row in catalog.scan(s, relation, &types)? {
        let oid = row.oid(pg_depend::OBJID)?;
        let named = [(pg_type::OID, oid.into()), (pg_type::TYPNAME, Datum::text(name))];
        if !catalog.scan(s, pg_type::TYPE_RELATION_ID, &named)?.is_empty() {
            return Ok(Some(oid));
        }
    }
    Ok(None)
}

/// The name of a type with its modifier, for an error.
pub(crate) fn type_name(s: &mut Session, oid: Oid, type_mod: i32) -> SqlResult<String> {
    let args = [Some(oid.into()), Some(type_mod.into())];
    let name = s.call(functions::F_FORMAT_TYPE, Oid::INVALID, &args)?;
    name.map_or(Ok("???".to_owned()), |v| v.as_str().map(str::to_owned))
}
