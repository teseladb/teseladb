//! Translated from optimizer/geqo/geqo_main.c of the reference (see NOTICE): the order of the joins of many relations, looked
//! for with a genetic algorithm. An order is a tour that goes once through each relation, and with the same seed the same
//! orders are tried.

mod eval;
mod pool;
mod tour;

use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_types::random::Prng;

use crate::info::{Planner, RelId, RootId};
use eval::{evaluate, tree};
use pool::{Chromosome, Pool, select};
use tour::{EdgeTable, random_tour};

/// How many orders that cannot be done are tried before giving up when none could.
const MOST_BAD: usize = 10_000;

/// The variables of the search.
struct Settings {
    pool: usize,
    generations: usize,
    bias: f64,
    seed: f64,
}

impl Settings {
    fn new(s: &Session, relations: usize) -> Settings {
        let number = |name, default| usize::try_from(s.guc.int(name, default)).unwrap_or(0);
        let pool = pool_size(number("geqo_pool_size", 0), number("geqo_effort", 5), relations);
        let generations = match number("geqo_generations", 0) {
            0 => pool,
            given => given,
        };
        let bias = s.guc.real("geqo_selection_bias", 2.0);
        Settings { pool, generations, bias, seed: s.guc.real("geqo_seed", 0.0) }
    }
}

/// `gimme_pool_size`: what is asked for, or two to the number of relations and one more, between what the effort allows.
fn pool_size(asked: usize, effort: usize, relations: usize) -> usize {
    if asked >= 2 {
        return asked;
    }
    let wanted = 1usize.checked_shl(relations as u32 + 1).unwrap_or(usize::MAX);
    wanted.clamp(10 * effort, 50 * effort)
}

/// `geqo`: the join of all the relations in the best order found.
pub fn geqo(p: &mut Planner<'_>, root: RootId, initial: Vec<RelId>) -> SqlResult<RelId> {
    let relations = initial.len();
    let settings = Settings::new(p.s, relations);
    let mut random = Prng::from_f64(settings.seed);
    let mut pool = random_pool(p, root, &initial, settings.pool, &mut random)?;
    pool.sort();
    let mut edges = EdgeTable::new(relations);
    for _ in 0..settings.generations {
        p.s.check()?;
        let (one, other) = select(&pool, settings.bias, &mut random);
        edges.fill(&one.tour, &other.tour);
        let tour = edges.tour(&mut random)?;
        let worth = evaluate(p, root, &initial, &tour)?;
        pool.insert(Chromosome { tour, worth });
    }
    tree(p, root, &initial, &pool.best().tour)?.ok_or_else(no_plan)
}

/// `random_init_pool`: orders at random that can be done.
fn random_pool(
    p: &mut Planner<'_>,
    root: RootId,
    initial: &[RelId],
    size: usize,
    random: &mut Prng,
) -> SqlResult<Pool> {
    let (mut all, mut bad) = (Vec::with_capacity(size), 0);
    while all.len() < size {
        p.s.check()?;
        let tour = random_tour(initial.len(), random);
        let worth = evaluate(p, root, initial, &tour)?;
        if worth.is_valid() {
            all.push(Chromosome { tour, worth });
            continue;
        }
        bad += 1;
        if all.is_empty() && bad >= MOST_BAD {
            return Err(no_plan());
        }
    }
    Ok(Pool(all))
}

#[cold]
fn no_plan() -> SqlError {
    SqlError::internal("geqo failed to make a valid plan")
}

#[cfg(test)]
mod tests;
