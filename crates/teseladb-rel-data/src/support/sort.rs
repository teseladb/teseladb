//! A stable sort whose comparison can fail.

use std::cmp::Ordering;

use teseladb_rel_core::SqlResult;

/// The order of the values as places in `len` of them, from a comparison of two places.
pub fn sorted_places(
    len: usize,
    mut compare: impl FnMut(usize, usize) -> SqlResult<Ordering>,
) -> SqlResult<Vec<usize>> {
    let mut from: Vec<usize> = (0..len).collect();
    let mut width = 1;
    while width < len {
        let mut to = Vec::with_capacity(len);
        for start in (0..len).step_by(width * 2) {
            let middle = (start + width).min(len);
            let end = (start + width * 2).min(len);
            let (mut a, mut b) = (start, middle);
            // Runs already in order are copied without looking at their values.
            if middle < end && compare(from[middle - 1], from[middle])?.is_le() {
                to.extend_from_slice(&from[start..end]);
                continue;
            }
            while a < middle && b < end {
                if compare(from[b], from[a])?.is_lt() {
                    to.push(from[b]);
                    b += 1;
                } else {
                    to.push(from[a]);
                    a += 1;
                }
            }
            to.extend_from_slice(&from[a..middle]);
            to.extend_from_slice(&from[b..end]);
        }
        from = to;
        width *= 2;
    }
    Ok(from)
}

/// Sorts values with a comparison that can fail.
pub fn try_sort<T>(
    values: Vec<T>,
    mut compare: impl FnMut(&T, &T) -> SqlResult<Ordering>,
) -> SqlResult<Vec<T>> {
    let places = sorted_places(values.len(), |a, b| compare(&values[a], &values[b]))?;
    let mut slots: Vec<Option<T>> = values.into_iter().map(Some).collect();
    Ok(places.into_iter().filter_map(|p| slots[p].take()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::SqlError;

    #[test]
    fn it_sorts_keeps_equals_and_stops_at_an_error() {
        for n in 0..40u32 {
            let values: Vec<(u32, u32)> = (0..n).map(|i| (i * 7919 % 5, i)).collect();
            let mut expected = values.clone();
            expected.sort_by_key(|v| v.0);
            assert_eq!(try_sort(values, |a, b| Ok(a.0.cmp(&b.0))).unwrap(), expected);
        }
        assert!(try_sort(vec![2, 1], |_, _| Err(SqlError::internal("x"))).is_err());
    }
}
