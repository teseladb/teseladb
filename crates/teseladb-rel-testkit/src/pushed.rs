//! What a store does with the rows where they are: it leaves out those a filter does not take, adds them up by groups and
//! finds many by their keys. It is off until a test asks for it, as in a store that does none of it.

use teseladb_rel_core::pushed::{Call, Filter, Group, GroupScan, Side, State, Test};
use teseladb_rel_core::services::StoredRow;
use teseladb_rel_core::{Datum, Row, Session, SqlResult};

use crate::store::{compare, compare_opt};

/// Whether the store works on the rows where they are, and how many times it did, in a slot.
#[derive(Default)]
pub struct Remote {
    /// Whether it does.
    pub on: bool,
    /// The scans with a filter.
    pub filters: u64,
    /// The scans by groups.
    pub groups: u64,
    /// How many keys were asked for each time.
    pub keys: Vec<usize>,
}

fn holds(test: Test, a: &Datum, b: &Datum) -> bool {
    let order = compare(a, b);
    match test {
        Test::Less => order.is_lt(),
        Test::LessOrEqual => order.is_le(),
        Test::Equal => order.is_eq(),
        Test::NotEqual => order.is_ne(),
        Test::GreaterOrEqual => order.is_ge(),
        Test::Greater => order.is_gt(),
    }
}

/// What a filter says of a row; `None` is null.
fn truth(filter: &Filter, row: &Row) -> Option<bool> {
    let some = |all: &[Filter], decides: bool| {
        let found: Vec<_> = all.iter().map(|one| truth(one, row)).collect();
        if found.contains(&Some(decides)) {
            return Some(decides);
        }
        (!found.contains(&None)).then_some(!decides)
    };
    match filter {
        Filter::All(all) => some(all, false),
        Filter::Any(all) => some(all, true),
        Filter::Not(one) => truth(one, row).map(|is| !is),
        Filter::IsNull(column) => Some(row.get(*column).is_none()),
        Filter::Compare(column, test, side) => {
            let right = match side {
                Side::Column(other) => row.get(*other)?,
                Side::Value(value) => value,
            };
            Some(holds(*test, row.get(*column)?, right))
        }
    }
}

pub(crate) fn takes(filter: &Filter, row: &Row) -> bool {
    truth(filter, row) == Some(true)
}

struct Groups(std::vec::IntoIter<Group>);

impl GroupScan for Groups {
    fn next(&mut self, _: &mut Session) -> SqlResult<Option<Group>> {
        Ok(self.0.next())
    }
}

fn state(call: Call, rows: &[&Row]) -> SqlResult<State> {
    let values = |column: i16| rows.iter().filter_map(move |row| row.get(column));
    let best = |column: i16| values(column).min_by(|a, b| compare(a, b)).cloned();
    Ok(match call {
        Call::Rows => State::Count(rows.len() as i64),
        Call::Count(column) => State::Count(values(column).count() as i64),
        Call::Sum(column) => {
            let mut sum = (0, 0);
            for value in values(column) {
                let value = match value {
                    Datum::Int2(v) => i64::from(*v),
                    Datum::Int4(v) => i64::from(*v),
                    other => other.as_i64()?,
                };
                sum = (sum.0 + i128::from(value), sum.1 + 1);
            }
            State::Sum(sum.0, sum.1)
        }
        Call::Min(column) => State::Best(best(column)),
        Call::Max(column) => State::Best(values(column).max_by(|a, b| compare(a, b)).cloned()),
    })
}

/// The groups of some rows, in the order of their columns.
pub(crate) fn groups(
    rows: &[StoredRow],
    by: &[i16],
    calls: &[Call],
) -> SqlResult<Box<dyn GroupScan>> {
    let key = |row: &Row| by.iter().map(|c| row.get(*c).cloned()).collect::<Vec<_>>();
    let mut found: Vec<(Vec<Option<Datum>>, Vec<&Row>)> = Vec::new();
    if by.is_empty() {
        found.push(Default::default());
    }
    for row in rows {
        let key = key(&row.row);
        let same = |other: &Vec<Option<Datum>>| {
            let mut pairs = other.iter().zip(&key);
            pairs.all(|(a, b)| compare_opt(a.as_ref(), b.as_ref()).is_eq())
        };
        match found.iter_mut().find(|(other, _)| same(other)) {
            Some((_, rows)) => rows.push(&row.row),
            None => found.push((key, vec![&row.row])),
        }
    }
    let mut groups = Vec::with_capacity(found.len());
    for (key, rows) in found {
        let states = calls.iter().map(|call| state(*call, &rows)).collect::<SqlResult<_>>()?;
        groups.push((key, states));
    }
    Ok(Box::new(Groups(groups.into_iter())))
}
