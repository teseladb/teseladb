use teseladb_rel_types::random::Prng;

use super::pool::{Chromosome, Fitness, Pool, select};
use super::pool_size;
use super::tour::{EdgeTable, random_tour};

fn of(number: usize, cost: f64) -> Chromosome {
    Chromosome { tour: vec![number], worth: Fitness { disabled_nodes: 0, cost } }
}

fn numbers(pool: &Pool) -> Vec<usize> {
    pool.0.iter().map(|one| one.tour[0]).collect()
}

#[test]
fn the_size_grows_with_the_relations_within_the_effort() {
    assert_eq!(pool_size(0, 5, 2), 50);
    assert_eq!(pool_size(0, 5, 6), 128);
    assert_eq!(pool_size(0, 5, 12), 250);
    assert_eq!(pool_size(0, 1, 1600), 50);
    assert_eq!(pool_size(1, 5, 12), 250);
    assert_eq!(pool_size(7, 5, 12), 7);
}

#[test]
fn an_order_goes_once_through_each_relation() {
    let mut random = Prng::from_f64(0.5);
    for relations in 2..20 {
        let mut edges = EdgeTable::new(relations);
        for _ in 0..200 {
            let (one, other) =
                (random_tour(relations, &mut random), random_tour(relations, &mut random));
            edges.fill(&one, &other);
            for mut tour in [one, other, edges.tour(&mut random).unwrap()] {
                tour.sort_unstable();
                assert_eq!(tour, (1..=relations).collect::<Vec<_>>());
            }
        }
    }
}

#[test]
fn two_equal_orders_give_their_steps() {
    let mut random = Prng::from_f64(0.0);
    let mut edges = EdgeTable::new(6);
    let one = [3, 1, 4, 6, 5, 2];
    edges.fill(&one, &one);
    let tour = edges.tour(&mut random).unwrap();
    let at = |of: usize| one.iter().position(|r| *r == of).unwrap();
    for step in tour.windows(2) {
        let far = at(step[0]).abs_diff(at(step[1]));
        assert!(far == 1 || far == 5, "{tour:?}");
    }
}

#[test]
fn a_new_order_takes_the_place_of_the_worst() {
    let mut pool = Pool(vec![of(4, 40.0), of(1, 10.0), of(3, 30.0), of(2, 20.0)]);
    pool.sort();
    assert_eq!(numbers(&pool), [1, 2, 3, 4]);
    pool.insert(of(5, 50.0));
    assert_eq!(numbers(&pool), [1, 2, 3, 4]);
    pool.insert(of(6, 25.0));
    assert_eq!(numbers(&pool), [1, 2, 6, 3]);
    pool.insert(of(7, 5.0));
    assert_eq!(numbers(&pool), [7, 1, 2, 6]);
    pool.insert(Chromosome { tour: vec![8], worth: Fitness::INVALID });
    assert_eq!(numbers(&pool), [7, 1, 2, 6]);
    // One that is as good as another goes before it.
    pool.insert(of(9, 20.0));
    assert_eq!(numbers(&pool), [7, 1, 9, 2]);
}

#[test]
fn the_best_ones_are_chosen_more_often() {
    let mut random = Prng::from_f64(0.25);
    let pool = Pool((0..10).map(|n| of(n, n as f64)).collect());
    let mut times = [0; 10];
    for _ in 0..5_000 {
        let (one, other) = select(&pool, 2.0, &mut random);
        assert_ne!(one.tour, other.tour);
        times[one.tour[0]] += 1;
    }
    assert!(times[0] > times[4] && times[4] > times[9], "{times:?}");
}
