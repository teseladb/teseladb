//! Translated from statistics/mvdistinct.c of the reference (see NOTICE): how many different values some columns have
//! together.

use teseladb_rel_core::extended_stats::{Distinct, DistinctItem};

use super::data::Data;

/// The groups of `size` of the first `n` numbers, in order.
fn combinations(n: usize, size: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    for _ in 0..size {
        let longer = |c: &Vec<usize>| {
            let from = c.last().map_or(0, |last| last + 1);
            let with = |i| c.iter().copied().chain([i]).collect::<Vec<_>>();
            (from..n).map(with).collect::<Vec<_>>()
        };
        all = all.iter().flat_map(longer).collect();
    }
    all
}

/// `estimate_ndistinct`: how many different values there are in all the rows, when `different` came in `rows` of them and
/// `once` of those only one time.
fn estimate(total: f64, rows: f64, different: f64, once: f64) -> f64 {
    let estimate = rows * different / ((rows - once) + once * rows / total);
    let estimate = if estimate < different { different } else { estimate };
    (if estimate > total { total } else { estimate } + 0.5).floor()
}

/// `statext_ndistinct_build`.
pub fn build(data: &Data, total: f64) -> Distinct {
    let mut items = Vec::new();
    for size in 2..=data.dimensions.len() {
        for combination in combinations(data.dimensions.len(), size) {
            let mut rows = data.places(&combination);
            rows.sort_unstable();
            let groups: Vec<usize> = rows.chunk_by(|a, b| a == b).map(<[_]>::len).collect();
            let once = groups.iter().filter(|rows| **rows == 1).count();
            let numbers = [data.rows, groups.len(), once].map(|n| n as f64);
            let distinct = estimate(total, numbers[0], numbers[1], numbers[2]);
            items.push(DistinctItem { distinct, columns: data.numbers(&combination) });
        }
    }
    Distinct(items)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::extended_stats::MOST_COLUMNS;

    use super::*;

    #[test]
    fn the_groups_come_in_order() {
        assert_eq!(combinations(4, 3), [[0, 1, 2], [0, 1, 3], [0, 2, 3], [1, 2, 3]]);
        assert_eq!(combinations(MOST_COLUMNS, 2).len(), 28);
    }
}
