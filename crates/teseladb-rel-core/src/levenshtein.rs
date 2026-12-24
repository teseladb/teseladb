//! The distance between two texts by the changes that turn one into the other. The hints of the analyser use it, and
//! functions of an extension.
//!
//! Only two rows of the matrix are kept. With a limit, only the columns of a row near enough to the diagonal are filled:
//! from any cell the rest of the way costs at least the insertions or the deletions that make the lengths equal.

use crate::error::{SqlError, SqlResult};
use crate::states;

/// The longest text, in characters, that a client can ask about: the cost grows with the product of the lengths.
const MAX_CHARS: usize = 255;

/// What each change of a character costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Costs {
    /// Putting one in.
    pub insert: i32,
    /// Taking one out.
    pub remove: i32,
    /// Putting one in the place of another.
    pub substitute: i32,
}

impl Costs {
    /// Every change costs one.
    pub const ONE: Costs = Costs { insert: 1, remove: 1, substitute: 1 };
}

/// The distance from `source` to `target`. With `max` it is right up to that, and beyond it is only more than `max`.
/// `trusted` is for a caller that already bounds the lengths.
pub fn levenshtein(
    source: &str,
    target: &str,
    costs: Costs,
    max: Option<u32>,
    trusted: bool,
) -> SqlResult<i32> {
    let result = if source.is_ascii() && target.is_ascii() {
        distance(source.as_bytes(), target.as_bytes(), costs, max, trusted)?
    } else {
        let (source, target): (Vec<char>, Vec<char>) =
            (source.chars().collect(), target.chars().collect());
        distance(&source, &target, costs, max, trusted)?
    };
    i32::try_from(result).map_err(|_| {
        SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "levenshtein distance out of range")
    })
}

/// The cost of so many insertions, or deletions when negative.
fn length_cost(net_inserts: i64, insert: i64, remove: i64) -> i64 {
    if net_inserts > 0 { net_inserts * insert } else { -net_inserts * remove }
}

fn distance<T: PartialEq>(
    source: &[T],
    target: &[T],
    costs: Costs,
    max: Option<u32>,
    trusted: bool,
) -> SqlResult<i64> {
    let (m, n) = (source.len(), target.len());
    let (insert, remove) = (i64::from(costs.insert), i64::from(costs.remove));
    let mut substitute = i64::from(costs.substitute);
    if m == 0 {
        return Ok(n as i64 * insert);
    }
    if n == 0 {
        return Ok(m as i64 * remove);
    }
    if !trusted && (m > MAX_CHARS || n > MAX_CHARS) {
        return Err(SqlError::new(
            states::INVALID_PARAMETER_VALUE,
            format!("levenshtein argument exceeds maximum length of {MAX_CHARS} characters"),
        ));
    }

    let width = m + 1;
    let (mut start, mut stop) = (0, width);
    let mut limit = max.map(i64::from);
    if let Some(max) = limit {
        let net_inserts = n as i64 - m as i64;
        let least = length_cost(net_inserts, insert, remove);
        if least > max {
            return Ok(max + 1);
        }
        substitute = substitute.min(insert + remove);
        let most = least + substitute * m.min(n) as i64;
        if max >= most {
            limit = None;
        } else if insert + remove > 0 {
            // Each column further right than the best one costs an insertion and a deletion more.
            let best = (-net_inserts).max(0);
            let reach = best + (max - least) / (insert + remove) + 1;
            stop = usize::try_from(reach).map_or(width, |r| r.min(width));
        }
    }

    let mut prev = vec![0i64; width];
    let mut curr = vec![0i64; width];
    for (i, cell) in prev.iter_mut().enumerate().take(stop) {
        *cell = i as i64 * remove;
    }
    for (j, y) in (1..).zip(target) {
        if stop < width {
            // Values come down the diagonal unchanged at best, so one more column is needed.
            prev[stop] = limit.unwrap_or(0) + 1;
            stop += 1;
        }
        if start == 0 {
            curr[0] = j as i64 * insert;
        }
        for i in start.max(1)..stop {
            let change = if source[i - 1] == *y { 0 } else { substitute };
            curr[i] = (prev[i] + insert).min(curr[i - 1] + remove).min(prev[i - 1] + change);
        }
        std::mem::swap(&mut prev, &mut curr);

        if let Some(max) = limit {
            // The column where what is left of both texts is as long.
            let zero = j as i64 - (n as i64 - m as i64);
            let near = |row: &[i64], i: usize| {
                row[i] + length_cost(i as i64 - zero, insert, remove) <= max
            };
            while stop > 0 && !near(&prev, stop - 1) {
                stop -= 1;
            }
            while start < stop && !near(&prev, start) {
                // These columns are not written again, so what they keep cannot be taken for a distance.
                prev[start] = max + 1;
                curr[start] = max + 1;
                start += 1;
            }
            if start >= stop {
                return Ok(max + 1);
            }
        }
    }
    Ok(prev[m])
}

/// `getClosestMatch`: the first of the names with the fewest changes from one, when they are no more than `most` nor than half
/// of it.
pub fn closest_match<'a>(
    name: &str,
    all: impl Iterator<Item = &'a str>,
    most: u32,
) -> SqlResult<Option<&'a str>> {
    let mut best: Option<(i32, &str)> = None;
    if name.is_empty() || name.len() > MAX_CHARS {
        return Ok(None);
    }
    for candidate in all {
        let changes = levenshtein(name, candidate, Costs::ONE, Some(most), true)?;
        let few = changes <= most.cast_signed() && changes as usize <= name.len() / 2;
        if few && best.is_none_or(|(least, _)| changes < least) {
            best = Some((changes, candidate));
        }
    }
    Ok(best.map(|b| b.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn costs(insert: i32, remove: i32, substitute: i32) -> Costs {
        Costs { insert, remove, substitute }
    }

    #[test]
    fn the_distances_are_those_of_the_reference() {
        let far = |s, t, c, max| levenshtein(s, t, c, max, false);
        assert_eq!(far("GUMBO", "GAMBOL", Costs::ONE, None).unwrap(), 2);
        assert_eq!(far("GUMBO", "GAMBOL", costs(2, 1, 1), None).unwrap(), 3);
        assert_eq!(far("GUMBO", "GAMBOL", costs(1, 1, 2_000_000_000), None).unwrap(), 3);
        let e = far("GUMBO", "GAMBOL", costs(2_000_000_000, 2_000_000_000, 2_000_000_000), None);
        assert_eq!(e.unwrap_err().message, "levenshtein distance out of range");
        assert_eq!(far("extensive", "exhaustive", Costs::ONE, Some(2)).unwrap(), 3);
        assert_eq!(far("extensive", "exhaustive", Costs::ONE, Some(4)).unwrap(), 4);
        let heavy = costs(1_073_741_824, 0, 1_073_741_824);
        assert_eq!(far("aaa", "aaaaa", heavy, Some(10)).unwrap(), 11);
        assert_eq!(far("", "añb", Costs::ONE, None).unwrap(), 3);
        assert_eq!(far("año", "", Costs::ONE, None).unwrap(), 3);
        assert_eq!(far("año", "ano", Costs::ONE, Some(1)).unwrap(), 1);
    }

    #[test]
    fn a_long_text_is_an_error_unless_the_caller_is_trusted() {
        let long = "a".repeat(256);
        let e = levenshtein(&long, "a", Costs::ONE, None, false).unwrap_err();
        assert_eq!(e.message, "levenshtein argument exceeds maximum length of 255 characters");
        assert_eq!(levenshtein(&long, "a", Costs::ONE, None, true).unwrap(), 255);
    }

    #[test]
    fn a_limit_gives_the_distance_up_to_it() {
        let mut rng = teseladb_types::Rng::new(3);
        let mut text = || -> String {
            (0..rng.range(0, 9)).map(|_| char::from(b'a' + rng.range(0, 3) as u8)).collect()
        };
        for i in 0..4_000 {
            let (s, t) = (text(), text());
            let c = costs(1 + i % 3, 1 + i % 2, 1 + i % 5);
            let whole = levenshtein(&s, &t, c, None, false).unwrap();
            for max in 0..12 {
                let limited = levenshtein(&s, &t, c, Some(max), false).unwrap();
                let expected = if whole <= max as i32 { whole } else { max as i32 + 1 };
                assert_eq!(limited.min(max as i32 + 1), expected, "{s} {t} {c:?} {max}");
            }
        }
    }
}
