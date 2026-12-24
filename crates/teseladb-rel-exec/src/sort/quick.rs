//! The sort in memory. Translated from lib/sort_template.h of the reference (see NOTICE): rows that are equal have to come
//! out in the same order as there.

use std::cmp::Ordering;

use teseladb_rel_core::{Session, SqlResult};

/// From this many entries the middle one of three is not enough to choose where to part them.
const LARGE: usize = 40;
/// Fewer entries than these are sorted by moving each one to its place.
const SMALL: usize = 7;

/// The order of two entries.
pub(super) trait Order<T>: FnMut(&mut Session, &T, &T) -> SqlResult<Ordering> {}
impl<T, F: FnMut(&mut Session, &T, &T) -> SqlResult<Ordering>> Order<T> for F {}

/// Which of three entries is in the middle.
fn middle<T>(
    s: &mut Session,
    data: &[T],
    (a, b, c): (usize, usize, usize),
    order: &mut impl Order<T>,
) -> SqlResult<usize> {
    let (x, y, z) = (&data[a], &data[b], &data[c]);
    Ok(if order(s, x, y)?.is_lt() {
        if order(s, y, z)?.is_lt() {
            b
        } else if order(s, x, z)?.is_lt() {
            c
        } else {
            a
        }
    } else if order(s, y, z)?.is_gt() {
        b
    } else if order(s, x, z)?.is_lt() {
        a
    } else {
        c
    })
}

/// Whether some entries are in order already.
pub(super) fn is_sorted<T>(
    s: &mut Session,
    data: &[T],
    order: &mut impl Order<T>,
) -> SqlResult<bool> {
    for pair in data.windows(2) {
        if order(s, &pair[0], &pair[1])?.is_gt() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn by_insertion<T>(s: &mut Session, data: &mut [T], order: &mut impl Order<T>) -> SqlResult<()> {
    for from in 1..data.len() {
        let mut at = from;
        while at > 0 && order(s, &data[at - 1], &data[at])?.is_gt() {
            data.swap(at - 1, at);
            at -= 1;
        }
    }
    Ok(())
}

/// The entry to part the others by.
fn pivot<T>(s: &mut Session, data: &[T], order: &mut impl Order<T>) -> SqlResult<usize> {
    let n = data.len();
    let mut mid = n / 2;
    if n > SMALL {
        let (mut low, mut high) = (0, n - 1);
        if n > LARGE {
            let d = n / 8;
            low = middle(s, data, (low, low + d, low + 2 * d), order)?;
            mid = middle(s, data, (mid - d, mid, mid + d), order)?;
            high = middle(s, data, (high - 2 * d, high - d, high), order)?;
        }
        mid = middle(s, data, (low, mid, high), order)?;
    }
    Ok(mid)
}

fn swap_blocks<T>(data: &mut [T], a: usize, b: usize, count: usize) {
    for i in 0..count {
        data.swap(a + i, b + i);
    }
}

/// Parts the entries by the first one: how many are less, and how many are greater.
fn part<T>(
    s: &mut Session,
    data: &mut [T],
    order: &mut impl Order<T>,
) -> SqlResult<(usize, usize)> {
    let n = data.len();
    // The equal ones wait at both ends; `c` and `d` are one past the place the reference keeps.
    let (mut a, mut b) = (1, 1);
    let (mut c, mut d) = (n, n);
    loop {
        while b < c {
            let r = order(s, &data[b], &data[0])?;
            if r.is_gt() {
                break;
            }
            if r.is_eq() {
                data.swap(a, b);
                a += 1;
            }
            b += 1;
        }
        while b < c {
            let r = order(s, &data[c - 1], &data[0])?;
            if r.is_lt() {
                break;
            }
            if r.is_eq() {
                data.swap(c - 1, d - 1);
                d -= 1;
            }
            c -= 1;
        }
        if b >= c {
            break;
        }
        data.swap(b, c - 1);
        b += 1;
        c -= 1;
    }
    let count = a.min(b - a);
    swap_blocks(data, 0, b - count, count);
    let count = (d - c).min(n - d);
    swap_blocks(data, b, n - count, count);
    Ok((b - a, d - c))
}

/// Sorts some entries.
pub(super) fn sort<T>(
    s: &mut Session,
    mut data: &mut [T],
    order: &mut impl Order<T>,
) -> SqlResult<()> {
    loop {
        s.check()?;
        if data.len() < SMALL {
            return by_insertion(s, data, order);
        }
        if is_sorted(s, data, order)? {
            return Ok(());
        }
        let first = pivot(s, data, order)?;
        data.swap(0, first);
        let (less, greater) = part(s, data, order)?;
        let (rest, high) = data.split_at_mut(data.len() - greater);
        let low = &mut rest[..less];
        // The shorter part goes first, so that the stack stays short.
        let (short, long) = if less <= greater { (low, high) } else { (high, low) };
        sort(s, short, order)?;
        data = long;
    }
}

#[cfg(test)]
mod tests {
    use teseladb_rel_testkit::Kit;

    use super::*;

    #[test]
    fn every_length_and_shape_comes_out_in_order() {
        let mut kit = Kit::new(&[]);
        let mut order = |_: &mut Session, a: &u32, b: &u32| Ok(a.cmp(b));
        let mut seed = 7u32;
        for length in (0..60).chain([200, 1000]) {
            for kinds in [1, 3, 1_000_000] {
                let mut data: Vec<u32> = (0..length)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (seed >> 8) % kinds
                    })
                    .collect();
                let mut wanted = data.clone();
                wanted.sort_unstable();
                sort(&mut kit.session, &mut data, &mut order).unwrap();
                assert_eq!(data, wanted);
                data.reverse();
                sort(&mut kit.session, &mut data, &mut order).unwrap();
                assert_eq!(data, wanted);
            }
        }
    }

    #[test]
    fn an_order_that_makes_no_sense_ends_all_the_same() {
        let mut kit = Kit::new(&[]);
        let mut turn = 0u32;
        let mut order = |_: &mut Session, _: &u32, _: &u32| {
            turn = turn.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            Ok([Ordering::Less, Ordering::Equal, Ordering::Greater][(turn >> 16) as usize % 3])
        };
        let mut data: Vec<u32> = (0..500).collect();
        sort(&mut kit.session, &mut data, &mut order).unwrap();
        data.sort_unstable();
        assert_eq!(data, (0..500).collect::<Vec<_>>());
        let mut fails = |_: &mut Session, _: &u32, _: &u32| {
            Err(teseladb_rel_core::SqlError::internal("no order"))
        };
        assert!(sort(&mut kit.session, &mut data, &mut fails).is_err());
    }
}
