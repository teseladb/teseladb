//! `crosstab`: the rows of each name in one row, with a column for each category.

use std::rc::Rc;

use teseladb_rel_core::result_type::{ResultClass, result_type};
use teseladb_rel_core::{Datum, FnCall, HashMap, Session, SqlError, SqlResult, TupleDesc, states};

use super::{Source, Target, Text, expected, query, unlike, wrong_query, wrong_return};

/// How many bytes of the name of a category are looked at.
const NAME: usize = 62;

/// Puts the values of each name from left to right, whatever their category.
pub(super) fn crosstab(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(result) = query(s, c.arg_str(0)?)? else {
        c.state.set.rows = Some(Vec::new());
        return Ok(None);
    };
    if result.desc.len() != 3 {
        let detail = "The query must return 3 columns: row_name, category, and value.";
        return Err(wrong_query("crosstab source data", detail));
    }
    let given = result_type(s, c.info.oid, None, c.state.set.desc.as_ref())?;
    let desc = match (given.class, given.desc) {
        (ResultClass::Composite, Some(desc)) => desc,
        (ResultClass::Record, _) => {
            return Err(SqlError::unsupported(
                "function returning record called in context that cannot accept type record",
            ));
        }
        _ => {
            let message = "return type must be a row type";
            return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
        }
    };
    check(s, &desc, &result.desc)?;

    let (mut source, mut target) = (Source::new(s, result)?, Target::new(s, desc.clone())?);
    for (name, rows) in source.runs(s)? {
        let mut texts = vec![name];
        for row in rows.take(desc.len() - 1) {
            texts.push(source.text(s, row, 2)?);
        }
        texts.resize(desc.len(), None);
        target.push(s, &texts)?;
    }
    target.finish(c);
    Ok(None)
}

/// Whether the columns of the result can take those of the query.
fn check(s: &mut Session, result: &TupleDesc, source: &TupleDesc) -> SqlResult<()> {
    if result.len() < 2 {
        return Err(few_columns());
    }
    if let Some((from, to)) = unlike(s, &source.attributes[0], &result.attributes[0])? {
        let detail = format!(
            "Source row_name datatype {from} does not match return row_name datatype {to}."
        );
        return Err(wrong_return("crosstab", detail));
    }
    for (i, column) in result.attributes.iter().enumerate().skip(1) {
        if let Some((from, to)) = unlike(s, &source.attributes[2], column)? {
            let at = i + 1;
            let detail = format!(
                "Source value datatype {from} does not match return value datatype {to} in column {at}."
            );
            return Err(wrong_return("crosstab", detail));
        }
    }
    Ok(())
}

fn few_columns() -> SqlError {
    wrong_return("crosstab", "Return row must have at least two columns.".to_owned())
}

/// The part of the name of a category that tells it from the others.
fn key(name: &[u8]) -> Rc<[u8]> {
    name[..name.len().min(NAME)].into()
}

/// The place of each category that a query gives.
fn categories(s: &mut Session, text: &str) -> SqlResult<HashMap<Rc<[u8]>, usize>> {
    let mut places = HashMap::default();
    let Some(result) = query(s, text)? else { return Ok(places) };
    if result.desc.len() != 1 {
        return Err(wrong_query("crosstab categories", "The query must return one column."));
    }
    let mut source = Source::new(s, result)?;
    for row in 0..source.rows.len() {
        let Some(name) = source.text(s, row, 0)? else {
            let message = "crosstab category value must not be null";
            return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
        };
        if places.insert(key(&name), row).is_some() {
            return Err(SqlError::new(states::DUPLICATE_OBJECT, "duplicate category name"));
        }
    }
    Ok(places)
}

/// Puts each value in the column of its category, which another query lists.
pub(super) fn crosstab_hash(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let desc = expected(c)?;
    if desc.len() < 2 {
        return Err(few_columns());
    }
    let places = categories(s, c.arg_str(1)?)?;
    let mut target = Target::new(s, desc.clone())?;
    let Some(result) = query(s, c.arg_str(0)?)? else {
        target.finish(c);
        return Ok(None);
    };
    if places.is_empty() {
        let message = "crosstab categories query must return at least one row";
        return Err(SqlError::new(states::CARDINALITY_VIOLATION, message));
    }
    let columns = result.desc.len();
    if columns < 3 {
        let detail = "The query must return at least 3 columns: row_name, category, and value.";
        return Err(wrong_query("crosstab source data", detail));
    }
    let (extra, wanted) = (columns - 2, columns - 2 + places.len());
    if desc.len() != wanted {
        let detail = format!("Return row must have {wanted} columns, not {}.", desc.len());
        return Err(wrong_return("crosstab", detail));
    }

    let mut source = Source::new(s, result)?;
    for (name, rows) in source.runs(s)? {
        let mut texts: Vec<Text> = vec![None; wanted];
        texts[0] = name;
        for (column, text) in texts.iter_mut().enumerate().take(extra).skip(1) {
            *text = source.text(s, rows.start, column)?;
        }
        for row in rows {
            let category = source.text(s, row, columns - 2)?;
            if let Some(place) = category.and_then(|name| places.get(&key(&name))) {
                texts[extra + place] = source.text(s, row, columns - 1)?;
            }
        }
        target.push(s, &texts)?;
    }
    target.finish(c);
    Ok(None)
}
