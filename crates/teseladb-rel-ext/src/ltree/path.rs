//! `ltree`: a path of labels, such as `Top.Science.Astronomy`. As a value it is its text, since no label has a dot.

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_types::collation::Locale;

use super::label;

/// The most labels of a path.
pub(super) const MAX_LEVELS: usize = u16::MAX as usize;

/// The labels of a path.
pub(super) fn levels(path: &str) -> impl Iterator<Item = &str> + Clone {
    path.split('.').filter(|label| !label.is_empty())
}

/// How many labels a path has.
pub(super) fn count(path: &str) -> usize {
    levels(path).count()
}

/// Checks a path as it is written, which is how it is kept.
pub(super) fn parse<'a>(locale: &Locale, text: &'a str) -> SqlResult<&'a str> {
    let labels = text.matches('.').count() + 1;
    if labels > MAX_LEVELS {
        let message =
            format!("number of ltree labels ({labels}) exceeds the maximum allowed ({MAX_LEVELS})");
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
    }
    // The characters of the label so far.
    let (mut length, mut position) = (0, 1);
    for c in text.chars() {
        if label::is_part(locale, c) {
            length += 1;
        } else if c == '.' && length > 0 {
            label::check_length(length, position)?;
            length = 0;
        } else {
            let message = format!("ltree syntax error at character {position}");
            return Err(SqlError::new(states::SYNTAX_ERROR, message));
        }
        position += 1;
    }
    if length == 0 && !text.is_empty() {
        return Err(SqlError::new(states::SYNTAX_ERROR, "ltree syntax error")
            .detail("Unexpected end of input."));
    }
    label::check_length(length, position)?;
    Ok(text)
}

fn compare_labels(a: &str, b: &str) -> i32 {
    match a.bytes().zip(b.bytes()).find(|(a, b)| a != b) {
        Some((a, b)) => i32::from(a) - i32::from(b),
        None => a.len() as i32 - b.len() as i32,
    }
}

/// Compares two paths label by label: negative if the first goes before the second.
pub(super) fn compare<'a, 'b>(
    mut a: impl Iterator<Item = &'a str>,
    mut b: impl Iterator<Item = &'b str>,
) -> i32 {
    loop {
        match (a.next(), b.next()) {
            (None, None) => return 0,
            (None, Some(_)) => return -1 - b.count() as i32,
            (Some(_), None) => return 1 + a.count() as i32,
            (Some(x), Some(y)) => match compare_labels(x, y) {
                0 => {}
                other => return other,
            },
        }
    }
}

/// How far the first path is from the second, with the sign of `compare`: more the sooner they part.
pub(super) fn distance(a: &str, b: &str) -> f32 {
    let apart =
        |difference: i32, left: usize| (f64::from(difference) * 10.0 * (left + 1) as f64) as f32;
    let (in_a, in_b) = (count(a), count(b));
    let mut left = in_a;
    for (x, y) in levels(a).zip(levels(b)) {
        if x != y {
            let same_start = x.starts_with(y) || y.starts_with(x);
            let difference = compare_labels(x, y);
            return apart(if same_start { difference } else { difference.signum() }, left);
        }
        left -= 1;
    }
    apart(in_a as i32 - in_b as i32, left)
}

/// Whether a path starts with every label of another.
pub(super) fn is_under(path: &str, ancestor: &str) -> bool {
    let mut labels = levels(path);
    levels(ancestor).all(|label| labels.next() == Some(label))
}

/// The labels from one place to before another.
pub(super) fn part(path: &str, start: i32, end: i32) -> SqlResult<String> {
    let count = count(path) as i32;
    if start < 0 || end < 0 || start >= count || start > end {
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, "invalid positions"));
    }
    let labels: Vec<&str> = levels(path).take(end as usize).skip(start as usize).collect();
    Ok(labels.join("."))
}

/// A path after another.
pub(super) fn concat(a: &str, b: &str) -> SqlResult<String> {
    let labels = count(a) + count(b);
    if labels > MAX_LEVELS {
        let message =
            format!("number of ltree levels ({labels}) exceeds the maximum allowed ({MAX_LEVELS})");
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
    }
    let dot = if a.is_empty() || b.is_empty() { "" } else { "." };
    Ok([a, dot, b].concat())
}

/// Where a path has another inside, from a place that counts from the end when it is negative; -1 if it has not.
pub(super) fn index(path: &str, part: &str, start: i32) -> i32 {
    let (labels, wanted): (Vec<&str>, Vec<&str>) = (levels(path).collect(), levels(part).collect());
    let start = match usize::try_from(start) {
        Ok(start) => start,
        Err(_) => labels.len().saturating_sub(start.unsigned_abs() as usize),
    };
    if wanted.is_empty() || start >= labels.len() {
        return -1;
    }
    let found = labels[start..].windows(wanted.len()).position(|w| w == wanted);
    found.map_or(-1, |i| (start + i) as i32)
}

/// The longest path that is above all of these, if none of them is empty.
pub(super) fn common_ancestor<'a>(paths: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut paths = paths.into_iter();
    let mut common: Vec<&str> = levels(paths.next()?).collect();
    common.pop()?;
    for path in paths {
        let above = levels(path).take(count(path).checked_sub(1)?);
        let shared = common.into_iter().zip(above).take_while(|(a, b)| a == b);
        common = shared.map(|(label, _)| label).collect();
    }
    Some(common.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_distance_is_more_the_sooner_two_paths_part() {
        assert_eq!(distance("a.b", "a.b"), 0.0);
        assert_eq!(distance("a.b.c", "b"), -40.0);
        assert_eq!(distance("a.c.c", "a.b"), 30.0);
        // A label that starts with the other is as far as the letters it has more.
        assert_eq!(distance("abcd", "a"), 60.0);
        assert_eq!(distance("a", "a.b.c"), -20.0);
        assert_eq!(distance("a.b.c", "a"), 60.0);
    }
}
