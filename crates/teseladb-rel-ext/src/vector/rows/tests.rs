use teseladb_rel_core::Oid;

use super::super::dense::to_datum;
use super::*;

const LINKS: Links = Links { most: 16, candidates: 64 };

fn vector(values: &[f32]) -> Datum {
    to_datum(values.iter().copied())
}

fn near(to: Option<Datum>) -> Vec<ScanKey> {
    vec![ScanKey {
        column: 1,
        strategy: 1,
        subtype: Oid::INVALID,
        collation: Oid::INVALID,
        function: Oid::INVALID,
        argument: to,
        any_of: false,
    }]
}

fn put(rows: &mut dyn SearchRows, key: u32, value: Option<&Datum>) {
    rows.put(&key.to_be_bytes(), value.map(|v| v.as_bytes().unwrap())).unwrap();
}

fn found(rows: &dyn SearchRows, to: Option<&Datum>, most: Option<usize>) -> Vec<(u32, f32)> {
    let found = rows.find(&near(to.cloned()), most).unwrap();
    let key = |m: &Match| u32::from_be_bytes(m.key[..].try_into().unwrap());
    found.iter().map(|m| (key(m), m.score)).collect()
}

/// The same numbers each time, between 0 and 1.
fn numbers(seed: u32) -> impl Iterator<Item = f32> {
    std::iter::successors(Some(seed.wrapping_mul(2_654_435_761) | 1), |x| {
        let x = x ^ (x << 13);
        let x = x ^ (x >> 17);
        Some(x ^ (x << 5))
    })
    .skip(4)
    .map(|x| (x >> 8) as f32 / (1 << 24) as f32)
}

fn random(seed: u32) -> Datum {
    vector(&numbers(seed).take(8).collect::<Vec<_>>())
}

#[test]
fn a_type_knows_the_distances_of_its_classes() {
    let of = |rows: fn(&str, Links) -> Option<Box<dyn SearchRows>>, names: &[&str]| {
        names.iter().map(|name| rows(name, LINKS).is_some()).collect::<Vec<_>>()
    };
    let names = ["vector_l2_squared_distance", "vector_negative_inner_product", "l1_distance"];
    assert_eq!(of(of_vectors, &names), [true; 3]);
    let names = [
        "halfvec_l2_squared_distance",
        "halfvec_negative_inner_product",
        "halfvec_l1_distance",
        "l1_distance",
    ];
    assert_eq!(of(of_halves, &names), [true, true, true, false]);
    assert_eq!(of(of_bits, &["hamming_distance", "jaccard_distance", "mine"]), [true, true, false]);
    let names = [
        "sparsevec_l2_squared_distance",
        "sparsevec_negative_inner_product",
        "sparsevec_l1_distance",
        "sparsevec_cmp",
    ];
    assert_eq!(of(of_sparse, &names), [true, true, true, false]);
    assert!(of_vectors("mine", LINKS).is_none());
}

#[test]
fn the_nearest_come_first_by_each_distance() {
    let values = [vector(&[1.0, 0.0]), vector(&[3.0, 0.5]), vector(&[1.5, 1.5])];
    let ranked = |function: &str| {
        let mut rows = of_vectors(function, LINKS).unwrap();
        for (key, value) in (0..).zip(&values) {
            put(&mut *rows, key, Some(value));
        }
        found(&*rows, Some(&vector(&[1.0, 1.0])), None)
    };
    assert_eq!(ranked("vector_l2_squared_distance"), [(2, -0.5), (0, -1.0), (1, -4.25)]);
    assert_eq!(ranked("vector_negative_inner_product"), [(1, 3.5), (2, 3.0), (0, 1.0)]);
    assert_eq!(ranked("l1_distance"), [(0, -1.0), (2, -1.0), (1, -2.5)]);
}

#[test]
fn everything_is_as_near_to_nothing() {
    let mut rows = of_vectors("l1_distance", LINKS).unwrap();
    for key in [2, 0, 1] {
        put(&mut *rows, key, Some(&random(key)));
    }
    assert_eq!(found(&*rows, None, None), [(0, 0.0), (1, 0.0), (2, 0.0)]);
    assert!(rows.find(&[], None).is_err());
}

/// Some rows whose graph has all but those that are always compared.
fn settled(rows: u32) -> Box<dyn SearchRows> {
    let mut all = of_vectors("vector_l2_squared_distance", LINKS).unwrap();
    for key in 0..rows {
        put(&mut *all, key, Some(&random(key)));
    }
    for _ in 0..rows as usize / LEAST {
        all.settle().unwrap();
    }
    all
}

#[test]
fn the_graph_finds_the_nearest_of_many() {
    let rows = settled(4_000);
    let (mut right, mut all) = (0, 0);
    for query in 10_000..10_050 {
        let query = random(query);
        let exact = found(&*rows, Some(&query), None);
        assert_eq!(exact.len(), 4_000);
        let some = found(&*rows, Some(&query), Some(40));
        assert_eq!(some.len(), 40);
        assert!(some.is_sorted_by(|a, b| a.1 >= b.1));
        right += some.iter().filter(|row| exact[..40].contains(row)).count();
        all += 40;
    }
    assert!(right * 100 >= all * 95, "{right} of {all}");
}

#[test]
fn the_rows_change_and_come_back() {
    let mut rows = settled(2_000);
    // The keys linked are the first ones.
    let (key, target) = (5, random(5));
    assert_eq!(found(&*rows, Some(&target), Some(1)), [(key, 0.0)]);
    let bytes = rows.bytes();
    let old = rows.entry(&key.to_be_bytes()).unwrap();
    assert_eq!(old.as_deref(), Some(target.as_bytes().unwrap()));

    put(&mut *rows, key, None);
    assert_eq!(rows.entry(&key.to_be_bytes()), Ok(None));
    assert!(found(&*rows, Some(&target), Some(40)).iter().all(|(k, _)| *k != key));
    put(&mut *rows, key, Some(&vector(&[9.0; 8])));
    assert_eq!(found(&*rows, Some(&vector(&[9.0; 8])), Some(1)), [(key, 0.0)]);
    assert_eq!(found(&*rows, Some(&target), None).len(), 2_000);
    // The value it had is still linked.
    rows.put(&key.to_be_bytes(), old.as_deref()).unwrap();
    assert_eq!(found(&*rows, Some(&target), Some(1)), [(key, 0.0)]);
    assert_eq!(rows.bytes(), bytes);
}

#[test]
fn a_graph_with_more_dead_than_alive_is_made_again() {
    let mut rows = settled(3_000);
    let bytes = rows.bytes();
    for key in 0..1_900 {
        put(&mut *rows, key, None);
    }
    rows.settle().unwrap();
    assert!(rows.bytes() < bytes / 2, "{} of {bytes}", rows.bytes());
    let left = found(&*rows, Some(&random(2_500)), None);
    assert_eq!((left.len(), left[0].0), (1_100, 2_500));
}

#[test]
fn what_is_not_a_number_is_the_last() {
    assert_eq!(order(f64::NAN, 1.0), Ordering::Greater);
    assert_eq!(order(1.0, f64::NAN), Ordering::Less);
    assert_eq!(order(f64::NAN, -f64::NAN), Ordering::Equal);
}
