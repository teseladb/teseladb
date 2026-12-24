//! Rows and their descriptions.

use std::ops::Index;
use std::rc::Rc;

use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::relation::ElementLayout;

/// A column.
#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    /// Its name.
    pub name: Rc<str>,
    /// Its type; 0 once dropped.
    pub type_oid: Oid,
    /// The modifier of its type, -1 without one.
    pub type_mod: i32,
    /// Its collation.
    pub collation: Oid,
    /// Its dimensions, 0 when it is not an array.
    pub dimensions: i16,
    /// Whether it takes no null.
    pub not_null: bool,
    /// Whether it was dropped.
    pub dropped: bool,
    /// Whether it has a default or an expression.
    pub has_default: bool,
    /// `attgenerated`: 0, `s` or `v`.
    pub generated: u8,
    /// `attidentity`: 0, `a` or `d`.
    pub identity: u8,
    /// What the rows written before the column came have.
    pub missing: Option<Datum>,
    /// The version of the layout of the rows up to this column; 0 for what has none. It grows along the columns of a
    /// type, and it is another one when this column, or one before it, changes its type.
    pub version: u64,
    /// How the values it had are written, once dropped: the rows of before still have them.
    pub kept: Option<ElementLayout>,
}

impl Attribute {
    /// A column of a type, with nothing else.
    pub fn new(name: impl AsRef<str>, type_oid: Oid, type_mod: i32, collation: Oid) -> Attribute {
        Attribute {
            name: Rc::from(name.as_ref()),
            type_oid,
            type_mod,
            collation,
            dimensions: 0,
            not_null: false,
            dropped: false,
            has_default: false,
            generated: 0,
            identity: 0,
            missing: None,
            version: 0,
            kept: None,
        }
    }
}

/// The columns of a row, in the order of `attnum`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TupleDesc {
    /// The columns.
    pub attributes: Vec<Attribute>,
    /// The composite type of the rows, `record` or 0.
    pub type_oid: Oid,
    /// The number of a `record` of the session, -1 without one.
    pub type_mod: i32,
}

impl TupleDesc {
    /// Columns without a named type.
    pub fn new(attributes: Vec<Attribute>) -> TupleDesc {
        TupleDesc { attributes, type_oid: Oid::INVALID, type_mod: -1 }
    }

    /// How many columns, dropped ones too.
    pub fn len(&self) -> usize {
        self.attributes.len()
    }

    /// Whether it has no column.
    pub fn is_empty(&self) -> bool {
        self.attributes.is_empty()
    }

    /// The version of the layout of the first columns.
    pub fn version(&self, columns: usize) -> u64 {
        columns.checked_sub(1).and_then(|last| self.attributes.get(last)).map_or(0, |a| a.version)
    }

    /// The column `attnum`, from 1.
    pub fn attribute(&self, attnum: i16) -> Option<&Attribute> {
        usize::try_from(attnum)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| self.attributes.get(n))
    }
}

/// The values of a row, in the order of `attnum`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row(pub Vec<Option<Datum>>);

impl Row {
    /// The value of the column `attnum`, from 1; `None` when it is null or the row ends before it.
    pub fn get(&self, attnum: i16) -> Option<&Datum> {
        usize::try_from(attnum)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| self.0.get(n))
            .and_then(Option::as_ref)
    }

    /// The value of a column of a catalog that takes no null.
    pub fn need(&self, attnum: i16) -> SqlResult<&Datum> {
        self.get(attnum).ok_or_else(|| {
            SqlError::internal(format!("unexpected null value in column {attnum} of a catalog"))
        })
    }

    /// The identifier in a column.
    pub fn oid(&self, attnum: i16) -> SqlResult<Oid> {
        self.need(attnum)?.as_oid()
    }

    /// The text in a column.
    pub fn str(&self, attnum: i16) -> SqlResult<&str> {
        self.need(attnum)?.as_str()
    }

    /// The boolean in a column.
    pub fn bool(&self, attnum: i16) -> SqlResult<bool> {
        self.need(attnum)?.as_bool()
    }

    /// The `"char"` in a column.
    pub fn char(&self, attnum: i16) -> SqlResult<u8> {
        self.need(attnum)?.as_char()
    }

    /// A copy with one column changed.
    #[must_use]
    pub fn with(&self, attnum: i16, value: Option<Datum>) -> Row {
        let mut values = self.0.clone();
        let at = usize::try_from(attnum).unwrap_or(1).max(1) - 1;
        if values.len() <= at {
            values.resize(at + 1, None);
        }
        values[at] = value;
        Row(values)
    }
}

impl Index<usize> for Row {
    type Output = Option<Datum>;

    fn index(&self, i: usize) -> &Option<Datum> {
        &self.0[i]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_count_from_one() {
        let row = Row(vec![Some(1.into()), None]);
        assert_eq!(row.get(1), Some(&1.into()));
        assert_eq!((row.get(2), row.get(0), row.get(-1), row.get(9)), (None, None, None, None));
        assert!(row.need(2).is_err());
        assert_eq!(row.with(3, Some(true.into())).0.len(), 3);
    }
}
