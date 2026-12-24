//! Translated from optimizer/geqo/geqo_pool.c, geqo_selection.c and geqo_copy.c and from optimizer/geqo_gene.h of the
//! reference (see NOTICE): the orders that are kept, from the best to the worst.

use std::cmp::Ordering;

use teseladb_rel_data::support::qsort::qsort;
use teseladb_rel_types::random::Prng;

/// How good an order is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Fitness {
    pub disabled_nodes: i32,
    pub cost: f64,
}

impl Fitness {
    /// The one of an order that cannot be done.
    pub(super) const INVALID: Fitness = Fitness { disabled_nodes: i32::MAX, cost: f64::MAX };

    pub(super) fn is_valid(self) -> bool {
        self.disabled_nodes < i32::MAX || self.cost < f64::MAX
    }

    fn order(self, other: Fitness) -> Ordering {
        let costs = || self.cost.partial_cmp(&other.cost).unwrap_or(Ordering::Greater);
        self.disabled_nodes.cmp(&other.disabled_nodes).then_with(costs)
    }
}

/// An order, with the relations numbered from 1.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Chromosome {
    pub tour: Vec<usize>,
    pub worth: Fitness,
}

/// The orders. There is always one at least.
pub(super) struct Pool(pub Vec<Chromosome>);

impl Pool {
    /// `sort_pool`. Those of the same cost stay as the sort of the reference leaves them.
    pub(super) fn sort(&mut self) {
        qsort(&mut self.0, &|a: &Chromosome, b: &Chromosome| a.worth.order(b.worth));
    }

    pub(super) fn best(&self) -> &Chromosome {
        &self.0[0]
    }

    /// `spread_chromo`: puts one at its place and forgets the worst, unless it is worse than all of them.
    pub(super) fn insert(&mut self, new: Chromosome) {
        let last = self.0.len() - 1;
        let order = |at: usize| new.worth.order(self.0[at].worth);
        if order(last) == Ordering::Greater {
            return;
        }
        let (mut top, mut middle, mut bottom) = (0, self.0.len() / 2, last);
        let at = loop {
            if order(top) != Ordering::Greater {
                break top;
            }
            if order(middle) == Ordering::Equal {
                break middle;
            }
            if order(bottom) == Ordering::Equal || bottom - top <= 1 {
                break bottom;
            }
            if order(middle) == Ordering::Less {
                bottom = middle;
            } else {
                top = middle;
            }
            middle = top + (bottom - top) / 2;
        };
        self.0.pop();
        self.0.insert(at, new);
    }
}

/// `geqo_selection`: two orders that are not the same one, the best ones more often.
pub(super) fn select<'a>(
    pool: &'a Pool,
    bias: f64,
    random: &mut Prng,
) -> (&'a Chromosome, &'a Chromosome) {
    let size = pool.0.len();
    let first = biased(size, bias, random);
    let mut second = biased(size, bias, random);
    while size > 1 && first == second {
        second = biased(size, bias, random);
    }
    (&pool.0[first], &pool.0[second])
}

/// `linear_rand`.
fn biased(size: usize, bias: f64, random: &mut Prng) -> usize {
    let most = size as f64;
    loop {
        let mut root = (bias * bias) - 4.0 * (bias - 1.0) * random.unit();
        if root > 0.0 {
            root = root.sqrt();
        }
        let at = most * (bias - root) / 2.0 / (bias - 1.0);
        if (0.0..most).contains(&at) {
            return at as usize;
        }
    }
}
