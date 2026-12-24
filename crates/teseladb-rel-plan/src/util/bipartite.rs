//! Translated from lib/bipartite_match.c of the reference (see NOTICE): the largest matching between two sets of numbers,
//! found as Hopcroft and Karp do.

use std::collections::VecDeque;

/// Who each number of a side goes with. The numbers start at 1, and 0 is nobody.
pub struct Matching {
    /// The partner of each of the first side.
    pub first: Vec<usize>,
    /// The partner of each of the second side.
    pub second: Vec<usize>,
}

struct Search<'a> {
    adjacency: &'a [Vec<usize>],
    found: Matching,
    /// How far each of the first side is from one that is free; `None` when it cannot be reached.
    distance: Vec<Option<usize>>,
}

impl Search<'_> {
    /// `hk_breadth_search`: whether a longer matching can be made.
    fn breadth(&mut self) -> bool {
        self.distance.fill(None);
        let mut queue = VecDeque::new();
        for u in 1..self.adjacency.len() {
            if self.found.first[u] == 0 {
                self.distance[u] = Some(0);
                queue.push_back(u);
            }
        }
        while let Some(u) = queue.pop_front() {
            let Some(here) = self.distance[u].filter(|_| u != 0) else { continue };
            if self.distance[0].is_some_and(|end| here >= end) {
                continue;
            }
            for v in self.adjacency[u].iter().rev() {
                let next = self.found.second[*v];
                if self.distance[next].is_none() {
                    self.distance[next] = Some(here + 1);
                    queue.push_back(next);
                }
            }
        }
        self.distance[0].is_some()
    }

    /// `hk_depth_search`. The path is no longer than the sets, which are at most 4096 grouping sets.
    fn depth(&mut self, u: usize) -> bool {
        if u == 0 {
            return true;
        }
        let Some(here) = self.distance[u] else { return false };
        for i in (0..self.adjacency[u].len()).rev() {
            let v = self.adjacency[u][i];
            let next = self.found.second[v];
            if self.distance[next] == Some(here + 1) && self.depth(next) {
                self.found.second[v] = u;
                self.found.first[u] = v;
                return true;
            }
        }
        self.distance[u] = None;
        false
    }
}

/// `BipartiteMatch`: `adjacency` says which of the second side each one of the first can go with. Its first entry is of
/// nobody.
pub fn match_pairs(adjacency: &[Vec<usize>], second: usize) -> Matching {
    let count = adjacency.len();
    let found = Matching { first: vec![0; count], second: vec![0; second + 1] };
    let mut search = Search { adjacency, found, distance: vec![None; count] };
    while search.breadth() {
        for u in 1..count {
            if search.found.first[u] == 0 {
                search.depth(u);
            }
        }
    }
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_is_undone_when_that_makes_room_for_another() {
        let adjacency = [vec![], vec![1, 2], vec![2], vec![2, 3]];
        let found = match_pairs(&adjacency, 3);
        assert_eq!(found.first, [0, 1, 2, 3]);
        assert_eq!(found.second, [0, 1, 2, 3]);
    }

    #[test]
    fn who_goes_with_nobody_is_left_alone() {
        let found = match_pairs(&[vec![], vec![1], vec![1], vec![]], 2);
        assert_eq!(found.first.iter().filter(|v| **v != 0).count(), 1);
        assert_eq!((found.first[3], found.second[2]), (0, 0));
    }
}
