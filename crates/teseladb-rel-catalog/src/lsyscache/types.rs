//! The types.

use teseladb_rel_core::functions::F_ARRAY_SUBSCRIPT_HANDLER;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{CacheId, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Const, Node, from_text};

use super::{column, find, format_type_be, need};
use crate::forms::PgType;

/// Whether a type is an array and not only one whose elements can be read.
pub fn is_true_array(form: &PgType) -> bool {
    form.typelem.is_valid() && form.typsubscript == F_ARRAY_SUBSCRIPT_HANDLER
}

/// The row of a type that has to be there.
pub fn get_type(s: &mut Session, type_oid: Oid) -> SqlResult<PgType> {
    need(s, CacheId::Typeoid, type_oid, "type")
}

fn of<T: Default>(
    s: &mut Session,
    type_oid: Oid,
    get: impl FnOnce(&Row) -> SqlResult<T>,
) -> SqlResult<T> {
    column(s, CacheId::Typeoid, type_oid, get)
}

/// Whether it is defined and not only named.
pub fn get_typisdefined(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    of(s, type_oid, |r| r.bool(t::TYPISDEFINED))
}

/// Its length, or zero.
pub fn get_typlen(s: &mut Session, type_oid: Oid) -> SqlResult<i16> {
    of(s, type_oid, |r| r.need(t::TYPLEN)?.as_i16())
}

/// Whether it goes by value.
pub fn get_typbyval(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    of(s, type_oid, |r| r.bool(t::TYPBYVAL))
}

/// Its length, whether it goes by value and its alignment.
pub fn get_typlenbyvalalign(s: &mut Session, type_oid: Oid) -> SqlResult<(i16, bool, u8)> {
    get_type(s, type_oid).map(|t| (t.typlen, t.typbyval, t.typalign))
}

/// What its input function takes besides the text: the type of its elements or itself.
pub fn get_type_io_param(form: &PgType) -> Oid {
    if form.typelem.is_valid() { form.typelem } else { form.oid }
}

/// Where its large values go.
pub fn get_typstorage(s: &mut Session, type_oid: Oid) -> SqlResult<u8> {
    match find::<PgType>(s, CacheId::Typeoid, type_oid)? {
        Some(form) => Ok(form.typstorage),
        None => Ok(t::TYPSTORAGE_PLAIN),
    }
}

/// The expression of its default value.
pub fn get_typdefault(s: &mut Session, type_oid: Oid) -> SqlResult<Option<Node>> {
    let form = get_type(s, type_oid)?;
    if let Some(tree) = &form.typdefaultbin {
        let node = from_text(tree)
            .map_err(|e| SqlError::internal(format!("the default of type {type_oid}: {e}")))?;
        return Ok(Some(node));
    }
    let Some(text) = &form.typdefault else { return Ok(None) };
    let args =
        [Some(text.as_str().into()), Some(get_type_io_param(&form).into()), Some((-1).into())];
    let value = s.call(form.typinput, Oid::INVALID, &args)?;
    Ok(Some(Node::from(Const {
        consttype: type_oid,
        consttypmod: -1,
        constcollid: form.typcollation,
        constlen: i32::from(form.typlen),
        constvalue: value,
        constbyval: form.typbyval,
        location: -1,
    })))
}

/// The type under a domain, or the type itself.
pub fn get_base_type(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    get_base_type_and_typmod(s, type_oid, -1).map(|(t, _)| t)
}

/// The same with the modifier: that of a domain is in the domain.
pub fn get_base_type_and_typmod(
    s: &mut Session,
    mut type_oid: Oid,
    mut typmod: i32,
) -> SqlResult<(Oid, i32)> {
    loop {
        let form = get_type(s, type_oid)?;
        if form.typtype != t::TYPTYPE_DOMAIN {
            return Ok((type_oid, typmod));
        }
        (type_oid, typmod) = (form.typbasetype, form.typtypmod);
    }
}

/// The most bytes a value takes with its modifier, or -1 when it is not known.
pub fn type_maximum_size(type_oid: Oid, typmod: i32) -> i32 {
    const HEADER: i32 = 4;
    const MAX_BYTES_OF_CHARACTER: i32 = 4;
    const BITS: i32 = 8;
    if typmod < 0 {
        return -1;
    }
    match type_oid {
        t::BPCHAROID | t::VARCHAROID => {
            (typmod - HEADER).saturating_mul(MAX_BYTES_OF_CHARACTER) + HEADER
        }
        t::NUMERICOID if typmod >= HEADER => {
            // Two bytes for each group of four digits. The first and the last group can have a single digit.
            let precision = ((typmod - HEADER) >> 16) & 0xffff;
            HEADER + 4 + 2 * ((precision + 2 * 3) / 4)
        }
        t::VARBITOID | t::BITOID => typmod.saturating_add(BITS - 1) / BITS + 2 * HEADER,
        _ => -1,
    }
}

/// The bytes a value takes on average, by its type alone.
pub fn get_typavgwidth(s: &mut Session, type_oid: Oid, typmod: i32) -> SqlResult<i32> {
    let length = i32::from(get_typlen(s, type_oid)?);
    if length > 0 {
        return Ok(length);
    }
    let most = type_maximum_size(type_oid, typmod);
    Ok(match most {
        _ if most > 0 && type_oid == t::BPCHAROID => most,
        1..=32 => most,
        33..1000 => 32 + (most - 32) / 2,
        1000.. => 32 + (1000 - 32) / 2,
        _ => 32,
    })
}

/// Its kind, or zero.
pub fn get_typtype(s: &mut Session, type_oid: Oid) -> SqlResult<u8> {
    of(s, type_oid, |r| r.char(t::TYPTYPE))
}

/// Whether its values are rows.
pub fn type_is_rowtype(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    if type_oid == t::RECORDOID {
        return Ok(true);
    }
    match get_typtype(s, type_oid)? {
        t::TYPTYPE_COMPOSITE => Ok(true),
        t::TYPTYPE_DOMAIN => {
            let base = get_base_type(s, type_oid)?;
            Ok(get_typtype(s, base)? == t::TYPTYPE_COMPOSITE)
        }
        _ => Ok(false),
    }
}

/// Whether it is an enumeration.
pub fn type_is_enum(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    Ok(get_typtype(s, type_oid)? == t::TYPTYPE_ENUM)
}

/// Whether it is a range.
pub fn type_is_range(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    Ok(get_typtype(s, type_oid)? == t::TYPTYPE_RANGE)
}

/// Whether it is a multirange.
pub fn type_is_multirange(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    Ok(get_typtype(s, type_oid)? == t::TYPTYPE_MULTIRANGE)
}

/// Its category and whether it is the one preferred in it.
pub fn get_type_category_preferred(s: &mut Session, type_oid: Oid) -> SqlResult<(u8, bool)> {
    get_type(s, type_oid).map(|t| (t.typcategory, t.typispreferred))
}

/// The relation whose rows it has.
pub fn get_typ_typrelid(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    of(s, type_oid, |r| r.oid(t::TYPRELID))
}

/// The type of the elements of an array.
pub fn get_element_type(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    let form = find::<PgType>(s, CacheId::Typeoid, type_oid)?;
    Ok(form.filter(is_true_array).map_or(Oid::INVALID, |f| f.typelem))
}

/// The arrays of a type.
pub fn get_array_type(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    of(s, type_oid, |r| r.oid(t::TYPARRAY))
}

/// The arrays of a type, or the type itself if it is one already.
pub fn get_promoted_array_type(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    let array = get_array_type(s, type_oid)?;
    if array.is_valid() {
        return Ok(array);
    }
    let element = get_element_type(s, type_oid)?;
    Ok(if element.is_valid() { type_oid } else { Oid::INVALID })
}

/// The type of the elements of an array or of a domain over one.
pub fn get_base_element_type(s: &mut Session, mut type_oid: Oid) -> SqlResult<Oid> {
    while let Some(form) = find::<PgType>(s, CacheId::Typeoid, type_oid)? {
        if form.typtype != t::TYPTYPE_DOMAIN {
            return Ok(if is_true_array(&form) { form.typelem } else { Oid::INVALID });
        }
        type_oid = form.typbasetype;
    }
    Ok(Oid::INVALID)
}

/// A type that has a function of input or output of a kind.
fn with_io(
    s: &mut Session,
    type_oid: Oid,
    what: &str,
    function: impl FnOnce(&PgType) -> Oid,
) -> SqlResult<(Oid, PgType)> {
    let form = get_type(s, type_oid)?;
    if !form.typisdefined {
        let text = format!("type {} is only a shell", format_type_be(s, type_oid)?);
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    }
    let function = function(&form);
    if !function.is_valid() {
        let name = format_type_be(s, type_oid)?;
        let text = format!("no {what} function available for type {name}");
        return Err(SqlError::new(states::UNDEFINED_FUNCTION, text));
    }
    Ok((function, form))
}

/// Its input function and what it takes besides the text.
pub fn get_type_input_info(s: &mut Session, type_oid: Oid) -> SqlResult<(Oid, Oid)> {
    with_io(s, type_oid, "input", |t| t.typinput).map(|(f, t)| (f, get_type_io_param(&t)))
}

/// Its output function and whether its length varies.
pub fn get_type_output_info(s: &mut Session, type_oid: Oid) -> SqlResult<(Oid, bool)> {
    let found = with_io(s, type_oid, "output", |t| t.typoutput);
    found.map(|(f, t)| (f, !t.typbyval && t.typlen == -1))
}

/// Its binary input function and what it takes besides the bytes.
pub fn get_type_binary_input_info(s: &mut Session, type_oid: Oid) -> SqlResult<(Oid, Oid)> {
    let found = with_io(s, type_oid, "binary input", |t| t.typreceive);
    found.map(|(f, t)| (f, get_type_io_param(&t)))
}

/// Its binary output function and whether its length varies.
pub fn get_type_binary_output_info(s: &mut Session, type_oid: Oid) -> SqlResult<(Oid, bool)> {
    let found = with_io(s, type_oid, "binary output", |t| t.typsend);
    found.map(|(f, t)| (f, !t.typbyval && t.typlen == -1))
}

/// The function that reads its modifier.
pub fn get_typmodin(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    of(s, type_oid, |r| r.oid(t::TYPMODIN))
}

/// Its collation.
pub fn get_typcollation(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    of(s, type_oid, |r| r.oid(t::TYPCOLLATION))
}

/// Whether it takes collations.
pub fn type_is_collatable(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    get_typcollation(s, type_oid).map(Oid::is_valid)
}

/// The function of its subscripts and `typelem`.
pub fn get_typsubscript(s: &mut Session, type_oid: Oid) -> SqlResult<(Oid, Oid)> {
    let form = find::<PgType>(s, CacheId::Typeoid, type_oid)?;
    Ok(form.map_or((Oid::INVALID, Oid::INVALID), |t| (t.typsubscript, t.typelem)))
}
