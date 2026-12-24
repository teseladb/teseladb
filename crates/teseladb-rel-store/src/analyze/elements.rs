//! The elements that come in most of the values of a column, by the lossy counting of Manku and Motwani: those that come
//! seldom are forgotten at the end of each bucket.

use teseladb_rel_core::HashMap;

struct Item<T> {
    value: T,
    frequency: i64,
    /// How many times it can have come before it was counted.
    before: i64,
    /// The last row it came in.
    row: usize,
}

/// The elements counted, by a key that sorts as they do.
pub struct Elements<T> {
    items: HashMap<Vec<u8>, Item<T>>,
    width: i64,
    bucket: i64,
    /// How many elements have come, once for each row.
    pub count: i64,
}

/// The most common ones, in their order.
pub struct Common<T> {
    /// Each one with the rows it is in.
    pub found: Vec<(T, i64)>,
    /// The least and the most rows of an element.
    pub limits: (i64, i64),
}

impl<T> Elements<T> {
    /// Counts with buckets of some elements.
    pub fn new(width: i64) -> Elements<T> {
        Elements { items: HashMap::default(), width, bucket: 1, count: 0 }
    }

    /// Counts an element of a row, once for each row.
    pub fn add(&mut self, key: Vec<u8>, row: usize, value: impl FnOnce() -> T) {
        match self.items.get_mut(&key) {
            Some(item) if item.row == row => return,
            Some(item) => {
                item.frequency += 1;
                item.row = row;
            }
            None => {
                let item = Item { value: value(), frequency: 1, before: self.bucket - 1, row };
                self.items.insert(key, item);
            }
        }
        self.count += 1;
        if self.count % self.width == 0 {
            let bucket = self.bucket;
            self.items.retain(|_, item| item.frequency + item.before > bucket);
            self.bucket += 1;
        }
    }

    /// The ones that come most.
    pub fn common(self, most: usize) -> Common<T> {
        let least = 9 * self.count / self.width;
        let mut found: Vec<_> =
            self.items.into_iter().filter(|(_, item)| item.frequency > least).collect();
        let highest = found.iter().map(|(_, item)| item.frequency).max();
        let mut lowest = least + 1;
        if most < found.len() {
            // Those as common as the last that stays are chosen by their order.
            found.sort_unstable_by(|a, b| {
                b.1.frequency.cmp(&a.1.frequency).then_with(|| a.0.cmp(&b.0))
            });
            found.drain(most..);
            lowest = found.last().map_or(lowest, |(_, item)| item.frequency);
        }
        found.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Common {
            found: found.into_iter().map(|(_, item)| (item.value, item.frequency)).collect(),
            limits: (lowest, highest.unwrap_or(lowest)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_common_stay_and_come_in_order() {
        let mut elements = Elements::new(10);
        for row in 0..100usize {
            // One in every row, twice; another in half of them, and one that is new each time.
            for value in [7u8, 7, if row % 2 == 0 { 3 } else { 100 + (row % 50) as u8 }] {
                elements.add(vec![value], row, || value);
            }
        }
        assert_eq!(elements.count, 200);
        assert_eq!(elements.items.len(), 2);
        let all = elements.common(10);
        assert_eq!((all.found, all.limits), (vec![], (181, 181)));
        let mut elements = Elements::new(1000);
        for row in 0..60usize {
            for value in 0..=(row / 20) as u8 {
                elements.add(vec![9 - value], row, || value);
            }
        }
        let two = elements.common(2);
        assert_eq!((two.found, two.limits), (vec![(1, 40), (0, 60)], (40, 60)));
    }
}
