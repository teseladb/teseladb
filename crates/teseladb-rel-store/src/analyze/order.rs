//! The order of the values of a sample, as bytes or places that compare on their own.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, Session, SqlResult};

use crate::index::order::sort;
use crate::key::KeyColumn;
use crate::scan::condition::compare;

/// Some bytes for each value, that compare as the values do.
pub fn keys(s: &mut Session, column: &KeyColumn, values: &[Datum]) -> SqlResult<Vec<Vec<u8>>> {
    if column.ordered() {
        let encode = |value| {
            let mut key = Vec::new();
            column.codec.encode(s, value, &mut key)?;
            Ok(key)
        };
        return values.iter().map(encode).collect();
    }
    let places = (0..values.len()).collect();
    let mut by = |a: &usize, b: &usize| compare(s, column, &values[*a], &values[*b]);
    let places = sort(places, &mut by)?;
    let mut keys = vec![Vec::new(); values.len()];
    let mut rank = 0u32;
    for (i, place) in places.iter().enumerate() {
        if i > 0 && by(&places[i - 1], place)?.is_ne() {
            rank += 1;
        }
        keys[*place] = rank.to_be_bytes().to_vec();
    }
    Ok(keys)
}

/// The places of the values in their order, equal ones by their place, with whether each is equal to the one before.
pub fn sorted(keys: &[Vec<u8>]) -> Vec<(usize, bool)> {
    let mut places: Vec<usize> = (0..keys.len()).collect();
    places.sort_by(|a, b| keys[*a].cmp(&keys[*b]));
    let same = |i: usize| i > 0 && keys[places[i]] == keys[places[i - 1]];
    places.iter().enumerate().map(|(i, place)| (*place, same(i))).collect()
}

/// Sorts as the reference does when equal values are left in any order, with its quicksort (lib/sort_template.h), so that
/// those that are cut from the end are the same ones.
pub fn quick<T>(a: &mut [T], order: &impl Fn(&T, &T) -> Ordering) {
    const FEW: usize = 7;
    const MANY: usize = 40;
    let n = a.len();
    if n < FEW {
        for m in 1..n {
            let mut l = m;
            while l > 0 && order(&a[l - 1], &a[l]).is_gt() {
                a.swap(l, l - 1);
                l -= 1;
            }
        }
        return;
    }
    if a.is_sorted_by(|a, b| order(a, b).is_le()) {
        return;
    }
    let mut middle = n / 2;
    if n > FEW {
        let (mut low, mut high) = (0, n - 1);
        if n > MANY {
            let d = n / 8;
            low = median(a, [low, low + d, low + 2 * d], order);
            middle = median(a, [middle - d, middle, middle + d], order);
            high = median(a, [high - 2 * d, high - d, high], order);
        }
        middle = median(a, [low, middle, high], order);
    }
    a.swap(0, middle);
    // Those equal to the first one go to both ends, and then to the middle. `c` and `d` are one past their place.
    let (mut pa, mut pb, mut pc, mut pd) = (1, 1, n, n);
    loop {
        while pb < pc {
            match order(&a[pb], &a[0]) {
                Ordering::Greater => break,
                Ordering::Equal => {
                    a.swap(pa, pb);
                    pa += 1;
                }
                Ordering::Less => {}
            }
            pb += 1;
        }
        while pb < pc {
            match order(&a[pc - 1], &a[0]) {
                Ordering::Less => break,
                Ordering::Equal => {
                    a.swap(pc - 1, pd - 1);
                    pd -= 1;
                }
                Ordering::Greater => {}
            }
            pc -= 1;
        }
        if pb >= pc {
            break;
        }
        a.swap(pb, pc - 1);
        pb += 1;
        pc -= 1;
    }
    let less = pb - pa;
    let greater = pd - pc;
    let moved = pa.min(less);
    (0..moved).for_each(|i| a.swap(i, pb - moved + i));
    let moved = greater.min(n - pd);
    (0..moved).for_each(|i| a.swap(pb + i, n - moved + i));
    let (left, right) = a.split_at_mut(n - greater);
    quick(&mut left[..less], order);
    quick(right, order);
}

fn median<T>(a: &[T], at: [usize; 3], order: &impl Fn(&T, &T) -> Ordering) -> usize {
    let [x, y, z] = at;
    let less = |i: usize, j: usize| order(&a[i], &a[j]).is_lt();
    if less(x, y) {
        if less(y, z) {
            y
        } else if less(x, z) {
            z
        } else {
            x
        }
    } else if order(&a[y], &a[z]).is_gt() {
        y
    } else if less(x, z) {
        x
    } else {
        z
    }
}

/// The place of a null among the different values: the last.
pub const NULL: u32 = u32::MAX;

/// The place of each value among the different ones, in their order.
pub fn ranks(s: &mut Session, column: &KeyColumn, values: &[Option<Datum>]) -> SqlResult<Vec<u32>> {
    let present: Vec<Datum> = values.iter().flatten().cloned().collect();
    let keys = keys(s, column, &present)?;
    let mut of_present = vec![0; present.len()];
    let mut rank = 0;
    for (i, (place, same)) in sorted(&keys).into_iter().enumerate() {
        rank += u32::from(i > 0 && !same);
        of_present[place] = rank;
    }
    let mut of_present = of_present.into_iter();
    let of = |value: &Option<Datum>| match value {
        Some(_) => of_present.next().unwrap_or(NULL),
        None => NULL,
    };
    Ok(values.iter().map(of).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_sizes_and_shapes_are_sorted() {
        for n in [0usize, 1, 5, 7, 8, 40, 41, 300] {
            for many in [1, 3, 1000] {
                let mut a: Vec<(usize, usize)> =
                    (0..n).map(|i| (i * 7919 % 1009 % many, i)).collect();
                quick(&mut a, &|a, b| a.0.cmp(&b.0));
                assert!(a.is_sorted_by_key(|v| v.0));
                a.sort_unstable_by_key(|v| v.1);
                assert!(a.iter().enumerate().all(|(i, v)| v.1 == i));
            }
        }
    }
}
