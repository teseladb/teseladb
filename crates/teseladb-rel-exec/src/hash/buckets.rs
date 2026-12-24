//! Places by their hash, each one near the bucket of its hash. Translated from lib/simplehash.h of the reference (see
//! NOTICE). The order in which the places are gone through is what gives the groups of a hash their order.

use teseladb_rel_core::SqlResult;

const FILL: f64 = 0.9;
const MIN_FILL: f64 = 0.1;
/// How far from its bucket a place can be, and how many others can move for it, before the table grows.
const MAX_DISTANCE: u32 = 25;
const MAX_MOVES: u32 = 150;

const EMPTY: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Bucket {
    hash: u32,
    place: u32,
}

pub(crate) struct Buckets {
    data: Vec<Bucket>,
    members: usize,
    grow_at: usize,
}

/// Where a walk over the places is.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Walk {
    at: u32,
    end: u32,
    done: bool,
}

fn threshold(size: usize) -> usize {
    (size as f64 * FILL) as usize
}

impl Buckets {
    /// Buckets for about `count` places.
    pub fn new(count: u32) -> Buckets {
        let size = ((f64::from(count) / FILL) as u64).max(2).next_power_of_two().min(1 << 31);
        let size = size as usize;
        Buckets {
            data: vec![Bucket { hash: 0, place: EMPTY }; size],
            members: 0,
            grow_at: threshold(size),
        }
    }

    /// Forgets the places and keeps the buckets.
    pub fn clear(&mut self) {
        self.data.fill(Bucket { hash: 0, place: EMPTY });
        self.members = 0;
    }

    /// How many buckets there are.
    pub fn size(&self) -> usize {
        self.data.len()
    }

    fn mask(&self) -> u32 {
        (self.data.len() - 1) as u32
    }

    fn distance(&self, hash: u32, at: u32) -> u32 {
        at.wrapping_sub(hash) & self.mask()
    }

    fn grow(&mut self) {
        let size = self.data.len() * 2;
        let old = std::mem::replace(&mut self.data, vec![Bucket { hash: 0, place: EMPTY }; size]);
        self.grow_at = threshold(size);
        let mask = self.mask();
        // From a bucket whose place did not have to move, so that those after it find theirs free.
        let start = old
            .iter()
            .enumerate()
            .position(|(i, b)| b.place == EMPTY || b.hash & mask == i as u32)
            .unwrap_or(0);
        for bucket in old[start..].iter().chain(&old[..start]).filter(|b| b.place != EMPTY) {
            let mut at = bucket.hash & mask;
            while self.data[at as usize].place != EMPTY {
                at = (at + 1) & mask;
            }
            self.data[at as usize] = *bucket;
        }
    }

    /// The place with a hash that is the `same`.
    pub fn find(
        &self,
        hash: u32,
        mut same: impl FnMut(u32) -> SqlResult<bool>,
    ) -> SqlResult<Option<u32>> {
        let mask = self.mask();
        let mut at = hash & mask;
        loop {
            let bucket = self.data[at as usize];
            if bucket.place == EMPTY {
                return Ok(None);
            }
            if bucket.hash == hash && same(bucket.place)? {
                return Ok(Some(bucket.place));
            }
            at = (at + 1) & mask;
        }
    }

    /// The place with a hash that is the `same`; without one, `place` is added.
    pub fn insert(
        &mut self,
        hash: u32,
        place: u32,
        mut same: impl FnMut(u32) -> SqlResult<bool>,
    ) -> SqlResult<Option<u32>> {
        'again: loop {
            if self.members >= self.grow_at {
                self.grow();
            }
            let mask = self.mask();
            let full = self.members as f64 / self.data.len() as f64 >= MIN_FILL;
            let mut at = hash & mask;
            let mut distance = 0;
            loop {
                let bucket = self.data[at as usize];
                if bucket.place == EMPTY {
                    break;
                }
                if bucket.hash == hash && same(bucket.place)? {
                    return Ok(Some(bucket.place));
                }
                // One nearer its bucket than the new one would be leaves it its place.
                if distance > self.distance(bucket.hash, at) {
                    if !self.make_room(at, full) {
                        self.grow_at = 0;
                        continue 'again;
                    }
                    break;
                }
                at = (at + 1) & mask;
                distance += 1;
                if distance > MAX_DISTANCE && full {
                    self.grow_at = 0;
                    continue 'again;
                }
            }
            self.data[at as usize] = Bucket { hash, place };
            self.members += 1;
            return Ok(None);
        }
    }

    /// Moves what is from `at` on by one bucket; `false` when that would be too many.
    fn make_room(&mut self, at: u32, full: bool) -> bool {
        let mask = self.mask();
        let mut empty = at;
        let mut moves = 0;
        loop {
            empty = (empty + 1) & mask;
            if self.data[empty as usize].place == EMPTY {
                break;
            }
            moves += 1;
            if moves > MAX_MOVES && full {
                return false;
            }
        }
        while empty != at {
            let before = empty.wrapping_sub(1) & mask;
            self.data[empty as usize] = self.data[before as usize];
            empty = before;
        }
        true
    }

    /// The start of a walk over every place.
    pub fn walk(&self) -> Walk {
        let at = self.data.iter().position(|b| b.place == EMPTY).unwrap_or(0) as u32;
        Walk { at, end: at, done: false }
    }

    /// The next place of a walk.
    pub fn next(&self, walk: &mut Walk) -> Option<u32> {
        while !walk.done {
            let bucket = self.data[walk.at as usize];
            walk.at = walk.at.wrapping_sub(1) & self.mask();
            walk.done = walk.at == walk.end;
            if bucket.place != EMPTY {
                return Some(bucket.place);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_found_and_walked_once() {
        let mut buckets = Buckets::new(1);
        // Many hashes that fall together, and some that are the same.
        let hash = |n: u32| (n / 3).wrapping_mul(0x9e37) & 0xffff;
        for n in 0..5000 {
            assert_eq!(buckets.insert(hash(n), n, |other| Ok(other == n)), Ok(None));
            assert_eq!(buckets.insert(hash(n), 9999, |other| Ok(other == n)), Ok(Some(n)));
        }
        for n in 0..5000 {
            assert_eq!(buckets.find(hash(n), |other| Ok(other == n)), Ok(Some(n)));
        }
        assert_eq!(buckets.find(7, |_| Ok(false)), Ok(None));
        let mut walk = buckets.walk();
        let mut all: Vec<u32> = std::iter::from_fn(|| buckets.next(&mut walk)).collect();
        all.sort_unstable();
        assert_eq!(all, (0..5000).collect::<Vec<_>>());
        buckets.clear();
        assert_eq!(buckets.next(&mut buckets.walk()), None);
        assert_eq!(buckets.find(hash(1), |_| Ok(true)), Ok(None));
    }
}
