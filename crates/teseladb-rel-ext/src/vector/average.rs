//! The state of the averages: an array of `double precision` with how many vectors there are and the sum of each dimension.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::FLOAT8OID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, SqlError, SqlResult};
use teseladb_rel_data::array::element_type;
use teseladb_rel_types::float::overflow;

use super::check;
use super::dense::{Dense, Element, converted, to_datum};

struct State {
    count: f64,
    sums: Vec<f64>,
}

fn layout() -> SqlResult<ElementLayout> {
    ElementLayout::builtin(FLOAT8OID).ok_or_else(|| SqlError::internal("float8 has no layout"))
}

impl State {
    fn from_datum(state: &Datum, caller: &str) -> SqlResult<State> {
        let bad = || SqlError::internal(format!("{caller}: expected state array"));
        if element_type(state)? != FLOAT8OID {
            return Err(bad());
        }
        let Array { lengths, values, .. } = Array::from_datum(state, layout()?)?;
        let values: Option<Vec<Datum>> = values.into_iter().collect();
        let values = values.filter(|_| lengths.len() == 1).ok_or_else(bad)?;
        let (count, sums) = values.split_first().ok_or_else(bad)?;
        let sums = sums.iter().map(Datum::as_f64).collect::<SqlResult<_>>()?;
        Ok(State { count: count.as_f64()?, sums })
    }

    fn to_datum(&self) -> SqlResult<Datum> {
        let values = std::iter::once(&self.count).chain(&self.sums);
        Array::vector(FLOAT8OID, values.map(|v| Some((*v).into())).collect()).to_datum(layout()?)
    }
}

fn add(a: &[f64], b: impl Iterator<Item = f64>) -> SqlResult<Vec<f64>> {
    let sums = a.iter().zip(b).map(|(a, b)| a + b);
    sums.map(|v| if v.is_infinite() { Err(overflow()) } else { Ok(v) }).collect()
}

/// The state with one more vector.
pub(super) fn accumulate<E: Element>(
    state: &Datum,
    vector: Dense<'_, E>,
    caller: &str,
) -> SqlResult<Datum> {
    let State { count, sums } = State::from_datum(state, caller)?;
    let values = vector.reals().map(f64::from);
    let sums = if sums.is_empty() {
        values.collect()
    } else {
        check::expected(sums.len() as i32, vector.dimensions())?;
        add(&sums, values)?
    };
    State { count: count + 1.0, sums }.to_datum()
}

/// The state of the vectors of two.
pub(super) fn combine(first: &Datum, second: &Datum) -> SqlResult<Datum> {
    let [a, b] = [first, second].map(|s| State::from_datum(s, "vector_combine"));
    let (a, b) = (a?, b?);
    let sums = match (a.sums.is_empty(), b.sums.is_empty()) {
        (true, true) => Vec::new(),
        (true, false) => b.sums,
        (false, true) => a.sums,
        (false, false) => {
            f32::KIND.dimensions(a.sums.len() as i32)?;
            check::expected(a.sums.len() as i32, b.sums.len() as i32)?;
            add(&a.sums, b.sums.into_iter())?
        }
    };
    if !sums.is_empty() {
        f32::KIND.dimensions(sums.len() as i32)?;
    }
    State { count: a.count + b.count, sums }.to_datum()
}

/// The average, which is null without vectors.
pub(super) fn finish<E: Element>(state: &Datum, caller: &str) -> SqlResult<Option<Datum>> {
    let State { count, sums } = State::from_datum(state, caller)?;
    if count == 0.0 {
        return Ok(None);
    }
    E::KIND.dimensions(sums.len() as i32)?;
    let mut values = Vec::with_capacity(sums.len());
    for sum in sums {
        let value: E = converted((sum / count) as f32)?;
        check::finite(E::KIND.name, value.real())?;
        values.push(value);
    }
    Ok(Some(to_datum(values.into_iter())))
}
