//! The class of operators for GiST: the key of a page is the least box that has those of its rows.

use teseladb_rel_core::index_support::{
    GistConsistent, GistPenalty, GistSame, GistSplit, GistUnion, PLACEHOLDER, context,
};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};

use super::value::Cube;
use super::{chebyshev, coordinate, euclidean, taxicab};

/// The operators of the class that are conditions.
mod condition {
    pub const OVERLAP: i16 = 3;
    pub const SAME: i16 = 6;
    pub const CONTAINS: i16 = 7;
    pub const CONTAINED: i16 = 8;
    pub const OLD_CONTAINS: i16 = 13;
    pub const OLD_CONTAINED: i16 = 14;
}

/// The operators of the class that give an order.
mod order {
    pub const COORDINATE: i16 = 15;
    pub const TAXICAB: i16 = 16;
    pub const EUCLIDEAN: i16 = 17;
    pub const CHEBYSHEV: i16 = 18;
}

pub(super) fn consistent(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = false;
    let (key, query) = (Cube::from_datum(&data.key)?, Cube::from_datum(c.arg(1)?)?);
    let possible = match c.arg_i16(2)? {
        condition::OVERLAP => key.overlaps(&query),
        condition::SAME if data.leaf => key.compare(&query).is_eq(),
        condition::SAME | condition::CONTAINS | condition::OLD_CONTAINS => key.contains(&query),
        condition::CONTAINED | condition::OLD_CONTAINED if data.leaf => query.contains(&key),
        condition::CONTAINED | condition::OLD_CONTAINED => key.overlaps(&query),
        _ => false,
    };
    Ok(Some(possible.into()))
}

pub(super) fn distance(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = false;
    let key = Cube::from_datum(&data.key)?;
    let measure = match c.arg_i16(2)? {
        order::COORDINATE => {
            return coordinate(&key, c.arg_i32(1)?, data.leaf).map(|n| Some(n.into()));
        }
        order::TAXICAB => taxicab,
        order::EUCLIDEAN => euclidean,
        order::CHEBYSHEV => chebyshev,
        other => {
            let message = format!("unrecognized cube strategy number: {other}");
            return Err(SqlError::internal(message));
        }
    };
    Ok(Some(measure(&key, &Cube::from_datum(c.arg(1)?)?).into()))
}

pub(super) fn union(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistUnion>(c)?;
    let data = support.get();
    let mut keys = data.entries.iter().map(Cube::from_datum);
    let first = keys.next().ok_or_else(|| SqlError::internal("a page without keys"))??;
    let all = keys.try_fold(first, |all, key| Ok::<_, SqlError>(all.union(&key?)))?;
    Ok(Some(all.to_datum()))
}

/// How much larger a page is made by a key.
pub(super) fn penalty(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistPenalty>(c)?;
    let mut data = support.set();
    let original = Cube::from_datum(&data.original)?;
    let both = original.union(&Cube::from_datum(&data.new)?);
    data.penalty = (both.size() - original.size()) as f32;
    Ok(Some(PLACEHOLDER))
}

pub(super) fn same(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let same = Cube::from_datum(c.arg(0)?)?.compare(&Cube::from_datum(c.arg(1)?)?).is_eq();
    context::<GistSame>(c)?.set().same = same;
    Ok(Some(PLACEHOLDER))
}

/// One of the pages that a page is split in.
struct Page {
    key: Cube,
    size: f64,
    members: Vec<usize>,
}

impl Page {
    fn new(key: &Cube) -> Page {
        Page { key: key.clone(), size: key.size(), members: Vec::new() }
    }

    /// The key it would have with another one, and its size.
    fn with(&self, key: &Cube) -> (Cube, f64) {
        let both = self.key.union(key);
        let size = both.size();
        (both, size)
    }

    fn add(&mut self, member: usize, (key, size): (Cube, f64)) {
        (self.key, self.size) = (key, size);
        self.members.push(member);
    }
}

/// The two keys that would waste the most space together. The last one, which is the row being added, is not looked at.
fn seeds(keys: &[Cube]) -> [usize; 2] {
    let old = keys.split_last().map_or(keys, |(_, old)| old);
    let mut worst: Option<(f64, [usize; 2])> = None;
    for (i, a) in old.iter().enumerate() {
        for (j, b) in old.iter().enumerate().skip(i + 1) {
            let waste = a.union(b).size() - a.intersection(b).size();
            if worst.is_none_or(|(most, _)| waste > most) {
                worst = Some((waste, [i, j]));
            }
        }
    }
    worst.map_or([0, 1], |(_, seeds)| seeds)
}

pub(super) fn pick_split(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistSplit>(c)?;
    let mut data = support.set();
    let keys = data.entries.iter().map(Cube::from_datum).collect::<SqlResult<Vec<_>>>()?;
    let [first, second] = seeds(&keys);
    let (Some(a), Some(b)) = (keys.get(first), keys.get(second)) else {
        return Err(SqlError::internal("a page with fewer than two keys cannot be split"));
    };
    let (mut left, mut right) = (Page::new(a), Page::new(b));
    for (i, key) in keys.iter().enumerate() {
        if i == first {
            left.members.push(i);
        } else if i == second {
            right.members.push(i);
        } else {
            let (in_left, in_right) = (left.with(key), right.with(key));
            if in_left.1 - left.size < in_right.1 - right.size {
                left.add(i, in_left);
            } else {
                right.add(i, in_right);
            }
        }
    }
    (data.left_key, data.right_key) = (Some(left.key.to_datum()), Some(right.key.to_datum()));
    (data.left, data.right) = (left.members, right.members);
    Ok(Some(PLACEHOLDER))
}
