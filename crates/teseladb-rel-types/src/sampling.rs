//! Translated from utils/misc/sampling.c of the reference (see NOTICE): choosing rows at random without knowing how many
//! there are.

use crate::random::Prng;

/// A number between zero and one, without them.
pub fn fraction(random: &mut Prng) -> f64 {
    loop {
        let value = random.unit();
        if value != 0.0 {
            return value;
        }
    }
}

/// The reservoir of Vitter's algorithm Z: each row that comes has the same chance of staying.
pub struct Reservoir {
    random: Prng,
    size: usize,
    w: f64,
    seen: f64,
    skip: f64,
}

impl Reservoir {
    /// One that keeps `size` rows.
    pub fn new(seed: u64, size: usize) -> Reservoir {
        let mut random = Prng::new(seed & u64::from(u32::MAX));
        let w = (-fraction(&mut random).ln() / size as f64).exp();
        Reservoir { random, size, w, seen: 0.0, skip: -1.0 }
    }

    /// The place the next row goes to: the one after the last while there is room, one that is taken later, or none.
    pub fn place(&mut self) -> Option<usize> {
        let seen = self.seen;
        self.seen += 1.0;
        if seen < self.size as f64 {
            return Some(seen as usize);
        }
        if self.size == 0 {
            return None;
        }
        if self.skip < 0.0 {
            self.skip = self.next_skip(seen);
        }
        let chosen = self.skip <= 0.0;
        self.skip -= 1.0;
        chosen.then(|| (self.size as f64 * fraction(&mut self.random)) as usize)
    }

    /// How many rows have come.
    pub fn seen(&self) -> f64 {
        self.seen
    }

    /// `reservoir_get_next_S`: how many rows go by before the next that stays, after `t` of them.
    fn next_skip(&mut self, mut t: f64) -> f64 {
        let n = self.size as f64;
        // The magic number of the paper.
        if t <= 22.0 * n {
            let v = fraction(&mut self.random);
            let mut s = 0.0;
            t += 1.0;
            let mut quotient = (t - n) / t;
            while quotient > v {
                s += 1.0;
                t += 1.0;
                quotient *= (t - n) / t;
            }
            return s;
        }
        let term = t - n + 1.0;
        loop {
            let u = fraction(&mut self.random);
            let x = t * (self.w - 1.0);
            let s = x.floor();
            let ratio = (t + 1.0) / term;
            let left = ((((u * ratio * ratio) * (term + s)) / (t + x)).ln() / n).exp();
            let right = (((t + x) / (term + s)) * term) / t;
            if left <= right {
                self.w = right / left;
                return s;
            }
            let mut y = (((u * (t + 1.0)) / term) * (t + s + 1.0)) / (t + x);
            let (mut below, limit) = if n < s { (t, term + s) } else { (t - n + s, t + 1.0) };
            let mut above = t + s;
            while above >= limit {
                y *= above / below;
                below -= 1.0;
                above -= 1.0;
            }
            self.w = (-fraction(&mut self.random).ln() / n).exp();
            if (y.ln() / n).exp() <= (t + x) / t {
                return s;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_has_the_same_chance_of_staying() {
        let (size, rows) = (100, 20_000);
        let mut kept_in_tenth = [0u32; 10];
        for seed in 0..200 {
            let mut reservoir = Reservoir::new(seed, size);
            let mut kept = vec![0; size];
            for row in 0..rows {
                if let Some(place) = reservoir.place() {
                    kept[place] = row;
                }
            }
            assert_eq!(reservoir.seen(), f64::from(rows));
            kept.sort_unstable();
            kept.dedup();
            assert_eq!(kept.len(), size);
            kept.iter().for_each(|row| kept_in_tenth[(row * 10 / rows) as usize] += 1);
        }
        // Two thousand are expected in each tenth, with a deviation of about forty-two.
        assert!(kept_in_tenth.iter().all(|kept| (1800..2200).contains(kept)), "{kept_in_tenth:?}");
    }

    #[test]
    fn few_rows_stay_all() {
        let mut reservoir = Reservoir::new(1, 10);
        assert!((0..5).all(|row| reservoir.place() == Some(row)));
        assert_eq!(Reservoir::new(1, 0).place(), None);
    }
}
