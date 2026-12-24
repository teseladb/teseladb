//! What is asked of the ranges of a table when it is read, so that they send less: conditions on its columns and what some calls
//! add up of its rows (034 FR-006, 032 FR-008). Columns are the numbers of the attributes, from 1.
//!
//! None of it has effects or fails for a value. The store says whether it does it: who asks has to be able to do it too.

use crate::{Datum, Session, SqlResult};

/// A comparison, with the order the index of the type has by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Test {
    /// `<`
    Less,
    /// `<=`
    LessOrEqual,
    /// `=`
    Equal,
    /// `<>`
    NotEqual,
    /// `>=`
    GreaterOrEqual,
    /// `>`
    Greater,
}

impl Test {
    /// The one that says the same with its sides in the other order.
    #[must_use]
    pub fn commuted(self) -> Test {
        match self {
            Test::Less => Test::Greater,
            Test::LessOrEqual => Test::GreaterOrEqual,
            Test::GreaterOrEqual => Test::LessOrEqual,
            Test::Greater => Test::Less,
            Test::Equal | Test::NotEqual => self,
        }
    }
}

/// The right side of a comparison.
#[derive(Clone, Debug, PartialEq)]
pub enum Side {
    /// Another column of the table, whose values are held the same way.
    Column(i16),
    /// A value of the type of the column.
    Value(Datum),
}

/// A condition, which can be true, false or null: a row is taken when it is true.
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// All of them.
    All(Vec<Filter>),
    /// Some of them.
    Any(Vec<Filter>),
    /// The opposite.
    Not(Box<Filter>),
    /// The column is null.
    IsNull(i16),
    /// The column compares so.
    Compare(i16, Test, Side),
}

/// What to add up of the rows of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// How many there are.
    Rows,
    /// How many are not null in a column.
    Count(i16),
    /// The sum of a column of `smallint`, `integer` or `bigint`, and how many there are.
    Sum(i16),
    /// The least of a column.
    Min(i16),
    /// The greatest of a column.
    Max(i16),
}

/// What a call added up in a part of the rows.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// How many.
    Count(i64),
    /// The sum of how many.
    Sum(i128, i64),
    /// The best value; `None` when all were null.
    Best(Option<Datum>),
}

/// A group of the rows: the values of its columns, and what each call added up.
pub type Group = (Vec<Option<Datum>>, Vec<State>);

/// A scan that gives groups. The same group can come more than once: whoever asked puts them together.
pub trait GroupScan {
    /// The next one.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Group>>;
}

#[cfg(test)]
mod tests {
    use super::Test;

    #[test]
    fn a_test_turned_twice_is_the_same() {
        let all = [
            (Test::Less, Test::Greater),
            (Test::LessOrEqual, Test::GreaterOrEqual),
            (Test::Equal, Test::Equal),
            (Test::NotEqual, Test::NotEqual),
        ];
        for (one, other) in all {
            assert_eq!((one.commuted(), other.commuted()), (other, one));
        }
    }
}
