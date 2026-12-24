//! The values of the columns and the expressions of some statistics, in the rows chosen.

use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};

use crate::analyze::column::{HEADER, WIDEST};
use crate::analyze::order::ranks;
use crate::key::KeyColumn;

/// The values of a column or of an expression.
#[derive(Clone, Debug)]
pub struct Dimension {
    /// Its number: -1, -2 and so on for the expressions.
    pub number: i16,
    /// Its type.
    pub type_oid: Oid,
    /// Its collation.
    pub collation: Oid,
    /// How its values are laid out.
    pub layout: ElementLayout,
    /// The values.
    pub values: Vec<Option<Datum>>,
    /// The place of each one among the different ones.
    pub places: Vec<u32>,
}

impl Dimension {
    /// Puts the values in order.
    pub fn new(
        s: &mut Session,
        number: i16,
        (type_oid, collation): (Oid, Oid),
        values: Vec<Option<Datum>>,
    ) -> SqlResult<Dimension> {
        let layout = s.type_info(type_oid)?.layout;
        let by = KeyColumn::resolve(s, type_oid, Oid::INVALID, collation, 0)?;
        let places = ranks(s, &by, &values)?;
        Ok(Dimension { number, type_oid, collation, layout, values, places })
    }

    /// Whether the value of a row is so large that the rows with it are left out.
    pub fn is_wide(&self, row: usize) -> bool {
        let wide = |v: &Datum| matches!(v, Datum::Bytes(b) if b.len() + HEADER > WIDEST);
        self.layout.length == -1 && self.values[row].as_ref().is_some_and(wide)
    }
}

/// All of them.
#[derive(Clone, Debug)]
pub struct Data {
    /// The columns in order, and then the expressions.
    pub dimensions: Vec<Dimension>,
    /// How many rows there are.
    pub rows: usize,
}

impl Data {
    /// The numbers of some dimensions.
    pub fn numbers(&self, of: &[usize]) -> Vec<i16> {
        of.iter().map(|i| self.dimensions[*i].number).collect()
    }

    /// The places of the values of some dimensions in a row.
    pub fn place(&self, of: &[usize], row: usize) -> Vec<u32> {
        of.iter().map(|i| self.dimensions[*i].places[row]).collect()
    }

    /// The same in every row.
    pub fn places(&self, of: &[usize]) -> Vec<Vec<u32>> {
        (0..self.rows).map(|row| self.place(of, row)).collect()
    }

    /// The rows without large values in some dimensions.
    pub fn narrow(&self, of: &[usize]) -> impl Iterator<Item = usize> {
        (0..self.rows).filter(|row| !of.iter().any(|i| self.dimensions[*i].is_wide(*row)))
    }

    /// The places of the values of some dimensions in those rows.
    pub fn places_without_wide(&self, of: &[usize]) -> Vec<Vec<u32>> {
        self.narrow(of).map(|row| self.place(of, row)).collect()
    }
}
