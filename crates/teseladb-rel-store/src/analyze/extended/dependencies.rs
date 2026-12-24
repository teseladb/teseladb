//! Translated from statistics/dependencies.c of the reference (see NOTICE): how much the value of a column depends on those
//! of others.

use teseladb_rel_core::extended_stats::{Dependencies, Dependency};

use super::data::Data;

/// `generate_dependencies`: some of the first `n` numbers in order and, at the end, each of the rest.
fn candidates(n: usize, size: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    for index in 0..size {
        let longer = |c: &Vec<usize>| {
            let from = if index + 1 < size { c.last().map_or(0, |last| last + 1) } else { 0 };
            let with = |i| c.iter().copied().chain([i]).collect::<Vec<_>>();
            (from..n).filter(|i| !c.contains(i)).map(with).collect::<Vec<_>>()
        };
        all = all.iter().flat_map(longer).collect();
    }
    all
}

/// `dependency_degree`.
fn degree(data: &Data, candidate: &[usize]) -> f64 {
    let mut rows = data.places_without_wide(candidate);
    rows.sort_unstable();
    let last = candidate.len() - 1;
    let groups = rows.chunk_by(|a, b| a[..last] == b[..last]);
    let holds = |rows: &&[Vec<u32>]| rows.first().map(|r| r[last]) == rows.last().map(|r| r[last]);
    let supporting: usize = groups.filter(holds).map(<[_]>::len).sum();
    supporting as f64 / data.rows as f64
}

/// `statext_dependencies_build`; `None` when no column depends on others.
pub fn build(data: &Data) -> Option<Dependencies> {
    let mut found = Vec::new();
    for size in 2..=data.dimensions.len() {
        for candidate in candidates(data.dimensions.len(), size) {
            let degree = degree(data, &candidate);
            if degree != 0.0 {
                found.push(Dependency { degree, columns: data.numbers(&candidate) });
            }
        }
    }
    (!found.is_empty()).then_some(Dependencies(found))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_candidates_come_as_in_the_reference() {
        assert_eq!(candidates(3, 2), [[0, 1], [0, 2], [1, 0], [1, 2], [2, 0], [2, 1]]);
        assert_eq!(candidates(3, 3), [[0, 1, 2], [0, 2, 1], [1, 2, 0]]);
    }
}
