//! The steps over rows and arrays as values. Translated from executor/execExprInterp.c and access/common/attmap.c of the
//! reference (see NOTICE).

use teseladb_rel_core::array::{Array, MAX_DIMENSIONS, count};
use teseladb_rel_core::record::{deform, form, row_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, states};

use super::subscript::check_bounds;
use crate::typing::type_name;

/// Whether every column of a row is null, or none is.
pub(super) fn row_is_null(
    s: &mut Session,
    value: Option<&Datum>,
    is_null: bool,
) -> SqlResult<bool> {
    let Some(value) = value else { return Ok(is_null) };
    let (desc, row) = deform(s, value)?;
    let mut columns = desc.attributes.iter().zip(&row.0).filter(|(a, _)| !a.dropped);
    Ok(columns.all(|(_, v)| v.is_none() == is_null))
}

/// A field of a row.
pub(super) fn field(
    s: &mut Session,
    value: &Datum,
    field: i16,
    type_oid: Oid,
) -> SqlResult<Option<Datum>> {
    let (desc, row) = deform(s, value)?;
    if field <= 0 {
        return Err(SqlError::internal(format!(
            "unsupported reference to system column {field} in FieldSelect"
        )));
    }
    let Some(attribute) = desc.attribute(field) else {
        return Err(SqlError::internal(format!(
            "attribute number {field} exceeds number of columns {}",
            desc.len()
        )));
    };
    if attribute.dropped {
        return Ok(None);
    }
    if attribute.type_oid != type_oid {
        let (has, wants) = (type_name(s, attribute.type_oid), type_name(s, type_oid));
        return Err(SqlError::new(
            states::DATATYPE_MISMATCH,
            format!("attribute {field} has wrong type"),
        )
        .detail(format!("Table has type {has}, but query expects {wants}.")));
    }
    Ok(row.get(field).cloned())
}

/// A row with the columns of another type that have the same names.
pub(super) fn convert(s: &mut Session, value: &Datum, to: Oid) -> SqlResult<Datum> {
    let (from, row) = deform(s, value)?;
    let to = row_type(s, to, -1)?;
    let mut values = Vec::with_capacity(to.len());
    for wanted in &to.attributes {
        if wanted.dropped {
            values.push(None);
            continue;
        }
        let place = from.attributes.iter().position(|a| !a.dropped && a.name == wanted.name);
        let matches = place.map(|i| {
            let a = &from.attributes[i];
            a.type_oid == wanted.type_oid && a.type_mod == wanted.type_mod
        });
        if let (Some(i), Some(true)) = (place, matches) {
            values.push(row.0.get(i).cloned().flatten());
            continue;
        }
        let (has, wants) = (type_name(s, from.type_oid), type_name(s, to.type_oid));
        let name = &wanted.name;
        return Err(SqlError::new(states::DATATYPE_MISMATCH, "could not convert row type").detail(
            if matches.is_none() {
                format!("Attribute \"{name}\" of type {wants} does not exist in type {has}.")
            } else {
                format!(
                    "Attribute \"{name}\" of type {wants} does not match corresponding attribute of type {has}."
                )
            },
        ));
    }
    form(s, &to, Row(values))
}

/// An array of one more dimension from arrays; `mismatch` is the error of those with other lengths.
pub(super) fn array_of_arrays(
    s: &mut Session,
    values: &[Option<Datum>],
    (element, layout): (Oid, ElementLayout),
    mismatch: &str,
) -> SqlResult<Datum> {
    let mismatch = || SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, mismatch);
    let mut result = Array { element, lengths: vec![], lower: vec![], values: vec![] };
    let (mut inner, mut some_empty): (Option<(Vec<i32>, Vec<i32>)>, bool) = (None, false);
    let mut outer = 0;
    for value in values {
        // A null array is left out, as an empty one is.
        let Some(value) = value else {
            some_empty = true;
            continue;
        };
        let part = Array::from_datum(value, layout)?;
        if part.element != element {
            let (has, wants) = (type_name(s, part.element), type_name(s, element));
            return Err(SqlError::new(
                states::DATATYPE_MISMATCH,
                "cannot merge incompatible arrays",
            )
            .detail(format!(
                "Array with element type {has} cannot be included in ARRAY construct with element type {wants}."
            )));
        }
        if part.lengths.is_empty() {
            some_empty = true;
            continue;
        }
        match &inner {
            None => {
                let dimensions = part.lengths.len() + 1;
                if dimensions > MAX_DIMENSIONS {
                    return Err(SqlError::new(
                        states::PROGRAM_LIMIT_EXCEEDED,
                        format!(
                            "number of array dimensions ({dimensions}) exceeds the maximum allowed ({MAX_DIMENSIONS})"
                        ),
                    ));
                }
                inner = Some((part.lengths, part.lower));
            }
            Some((lengths, lower)) if *lengths != part.lengths || *lower != part.lower => {
                return Err(mismatch());
            }
            Some(_) => {}
        }
        result.values.extend(part.values);
        outer += 1;
    }
    let Some((lengths, lower)) = inner else { return result.to_datum(layout) };
    if some_empty {
        return Err(mismatch());
    }
    result.lengths = std::iter::once(outer).chain(lengths).collect();
    result.lower = std::iter::once(1).chain(lower).collect();
    count(&result.lengths)?;
    check_bounds(&result.lengths, &result.lower)?;
    result.to_datum(layout)
}
