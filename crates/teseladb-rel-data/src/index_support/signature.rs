//! How a page of GiST is split when its keys are signatures: some bits, more of them set the more there is below.

use std::cmp::Ordering;

use crate::support::qsort::qsort;

/// The keys of a page, by their place.
pub(super) trait Signatures {
    /// One of the two new keys.
    type Union;

    /// How many bits are different in two keys.
    fn distance(&self, a: usize, b: usize) -> i32;

    /// A new key that has one of them.
    fn start(&self, n: usize) -> Self::Union;

    /// How many bits are different in a new key and one of the page.
    fn growth(&self, union: &Self::Union, n: usize) -> i32;

    /// Adds one of the page to a new key.
    fn join(&self, union: &mut Self::Union, n: usize);
}

/// The places that go to each page, with its key.
pub(super) type Sides<U> = [(Vec<usize>, U); 2];

/// Splits `count` keys, two at least. `balance` is how much it matters that both pages have as many.
pub(super) fn split<S: Signatures>(keys: &S, count: usize, balance: f64) -> Sides<S::Union> {
    // The two that are most different start the pages. The reference does not look at the last one here.
    let (mut seeds, mut worst) = (None, -1);
    for a in 0..count.saturating_sub(2) {
        for b in a + 1..count - 1 {
            let distance = keys.distance(b, a);
            if distance > worst {
                (seeds, worst) = (Some((a, b)), distance);
            }
        }
    }
    let (first, second) = seeds.unwrap_or((0, 1));
    let mut left = (Vec::new(), keys.start(first));
    let mut right = (Vec::new(), keys.start(second));

    // Those to which either page is the same go first, when the pages are not made yet.
    let mut order: Vec<(usize, i32)> = (0..count)
        .map(|n| (n, (keys.distance(first, n) - keys.distance(second, n)).abs()))
        .collect();
    qsort(&mut order, &|a, b| -> Ordering { a.1.cmp(&b.1) });
    for (n, _) in order {
        if n == first {
            left.0.push(n);
            continue;
        }
        if n == second {
            right.0.push(n);
            continue;
        }
        let more = (left.0.len() as i32).wrapping_sub(right.0.len() as i32);
        let wish = -f64::from(more.wrapping_mul(more).wrapping_mul(more)) * balance;
        let (a, b) = (keys.growth(&left.1, n), keys.growth(&right.1, n));
        let side = if f64::from(a) < f64::from(b) + wish { &mut left } else { &mut right };
        side.0.push(n);
        keys.join(&mut side.1, n);
    }
    [left, right]
}
