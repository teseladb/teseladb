//! Makes `jsonb` values from those of other types.

use std::borrow::Cow;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::record::deform;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_types::numeric::{self, Numeric};

use super::build::{Builder, Tree};
use super::container::Container;
use super::text::{check_length, from_text};
use crate::array::take_apart;
use crate::json::category::{Categorized, Category, datetime_text};
use crate::json::write::key_error;

/// Adds a value to a document: a key as a string.
pub fn datum(
    s: &mut Session,
    value: Option<&Datum>,
    how: &Categorized,
    key: bool,
    out: &mut Builder<'static>,
) -> SqlResult<()> {
    s.check_stack()?;
    let Some(value) = value else { return out.add(Tree::Null) };
    if key && how.not_a_key() {
        return Err(key_error());
    }
    let string = |text: Vec<u8>| -> SqlResult<Tree<'static>> {
        check_length(&text)?;
        Ok(Tree::String(Cow::Owned(text)))
    };
    let tree = match how.category {
        Category::Null => Tree::Null,
        Category::Array => return array(s, value, out),
        Category::Composite => return composite(s, value, out),
        Category::Bool if key => string(if value.as_bool()? { "true" } else { "false" }.into())?,
        Category::Bool => Tree::Bool(value.as_bool()?),
        Category::Numeric if key => string(how.output(s, value)?.to_vec())?,
        Category::Numeric => number(s, value, how)?,
        Category::Datetime => string(datetime_text(s, value, how.type_oid)?)?,
        Category::Json => from_text(s, value.as_bytes()?, false)?.into_owned(),
        Category::Cast => {
            let json = how.cast(s, value)?;
            from_text(s, json.as_bytes()?, false)?.into_owned()
        }
        Category::Jsonb => Tree::from(Container::new(value)?.as_item()).into_owned(),
        Category::Other => string(how.output(s, value)?.to_vec())?,
    };
    match tree {
        Tree::String(text) if key => out.key(text),
        tree => out.add(tree),
    }
}

/// A number, or a string if it is not finite.
fn number(s: &mut Session, value: &Datum, how: &Categorized) -> SqlResult<Tree<'static>> {
    let number = match value {
        Datum::Bytes(bytes) if how.type_oid == t::NUMERICOID => Numeric::from_bytes(bytes)?,
        _ => {
            let text = how.output(s, value)?;
            let text = std::str::from_utf8(&text)
                .map_err(|_| SqlError::internal("a number that is not text"))?;
            numeric::parse(text, -1)?
        }
    };
    if number.is_special() {
        return Ok(Tree::String(Cow::Owned(how.output(s, value)?.to_vec())));
    }
    Ok(Tree::Numeric(Cow::Owned(number.to_bytes())))
}

/// Adds a value of a type.
pub fn typed(
    s: &mut Session,
    value: Option<&Datum>,
    type_oid: Oid,
    key: bool,
    out: &mut Builder<'static>,
) -> SqlResult<()> {
    let how = match value {
        None if type_oid.is_valid() => Categorized::NULL,
        _ => Categorized::of_argument(s, type_oid, true)?,
    };
    datum(s, value, &how, key, out)
}

fn array(s: &mut Session, value: &Datum, out: &mut Builder<'static>) -> SqlResult<()> {
    let (array, _) = take_apart(s, value)?;
    if array.values.is_empty() {
        out.begin_array();
        return out.end();
    }
    let how = Categorized::new(s, array.element, true)?;
    dimension(s, &array.lengths, &mut array.values.iter(), &how, out)
}

fn dimension<'v>(
    s: &mut Session,
    lengths: &[i32],
    values: &mut impl Iterator<Item = &'v Option<Datum>>,
    how: &Categorized,
    out: &mut Builder<'static>,
) -> SqlResult<()> {
    let Some((length, inner)) = lengths.split_first() else { return Ok(()) };
    out.begin_array();
    for _ in 0..*length {
        if inner.is_empty() {
            datum(s, values.next().and_then(Option::as_ref), how, false, out)?;
        } else {
            dimension(s, inner, values, how, out)?;
        }
    }
    out.end()
}

fn composite(s: &mut Session, value: &Datum, out: &mut Builder<'static>) -> SqlResult<()> {
    let (desc, row) = deform(s, value)?;
    out.begin_object();
    for (column, value) in desc.attributes.iter().zip(&row.0) {
        if !column.dropped {
            out.key(column.name.as_bytes().to_vec())?;
            typed(s, value.as_ref(), column.type_oid, false, out)?;
        }
    }
    out.end()
}
