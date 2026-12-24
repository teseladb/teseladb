//! The sort of the reference, which leaves equal values in an order of its own. Translated from include/lib/sort_template.h
//! (see NOTICE). It is for the results where that order is seen; everything else sorts with the standard library.

use std::cmp::Ordering;

fn median<T>(v: &[T], a: usize, b: usize, c: usize, cmp: &impl Fn(&T, &T) -> Ordering) -> usize {
    if cmp(&v[a], &v[b]).is_lt() {
        if cmp(&v[b], &v[c]).is_lt() {
            b
        } else if cmp(&v[a], &v[c]).is_lt() {
            c
        } else {
            a
        }
    } else if cmp(&v[b], &v[c]).is_gt() {
        b
    } else if cmp(&v[a], &v[c]).is_lt() {
        a
    } else {
        c
    }
}

fn swap_runs<T>(v: &mut [T], a: usize, b: usize, n: usize) {
    for i in 0..n {
        v.swap(a + i, b + i);
    }
}

/// Puts the pivot first and gives how many values are below it and how many above.
fn split<T>(v: &mut [T], cmp: &impl Fn(&T, &T) -> Ordering) -> (usize, usize) {
    let n = v.len();
    let mut middle = n / 2;
    if n > 7 {
        let (mut low, mut high) = (0, n - 1);
        if n > 40 {
            let d = n / 8;
            low = median(v, low, low + d, low + 2 * d, cmp);
            middle = median(v, middle - d, middle, middle + d, cmp);
            high = median(v, high - 2 * d, high - d, high, cmp);
        }
        middle = median(v, low, middle, high, cmp);
    }
    v.swap(0, middle);
    // `c` and `d` are one more than where the reference has them.
    let (mut a, mut b, mut c, mut d) = (1, 1, n, n);
    loop {
        while b < c {
            let order = cmp(&v[b], &v[0]);
            if order.is_gt() {
                break;
            }
            if order.is_eq() {
                v.swap(a, b);
                a += 1;
            }
            b += 1;
        }
        while b < c {
            let order = cmp(&v[c - 1], &v[0]);
            if order.is_lt() {
                break;
            }
            if order.is_eq() {
                v.swap(c - 1, d - 1);
                d -= 1;
            }
            c -= 1;
        }
        if b >= c {
            break;
        }
        v.swap(b, c - 1);
        b += 1;
        c -= 1;
    }
    let run = a.min(b - a);
    swap_runs(v, 0, b - run, run);
    let run = (d - c).min(n - d);
    swap_runs(v, b, n - run, run);
    (b - a, d - c)
}

/// Sorts values as the reference does.
pub fn qsort<T>(mut v: &mut [T], cmp: &impl Fn(&T, &T) -> Ordering) {
    loop {
        let n = v.len();
        if n < 7 {
            for i in 1..n {
                let mut at = i;
                while at > 0 && cmp(&v[at - 1], &v[at]).is_gt() {
                    v.swap(at, at - 1);
                    at -= 1;
                }
            }
            return;
        }
        if v.windows(2).all(|w| cmp(&w[0], &w[1]).is_le()) {
            return;
        }
        let (below, above) = split(v, cmp);
        let (low, rest) = v.split_at_mut(below);
        let from = rest.len() - above;
        let high = &mut rest[from..];
        if below <= above {
            qsort(low, cmp);
            v = high;
        } else {
            qsort(high, cmp);
            v = low;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::qsort;

    #[test]
    fn it_sorts_values_of_any_length_with_repeated_ones() {
        let mut seed = 7u64;
        for n in 0..200usize {
            let mut values: Vec<u64> = (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695);
                    (seed >> 33) % (n as u64 / 3 + 1)
                })
                .collect();
            let mut expected = values.clone();
            expected.sort_unstable();
            qsort(&mut values, &u64::cmp);
            assert_eq!(values, expected);
        }
    }
}
