//! `earthdistance` against what the reference answers (`vectors/earthdistance.sql`).

use teseladb_rel_core::ids::pg_type::POINTOID;
use teseladb_rel_ext::earthdistance::EXTENSION;

use crate::common::Library;

const VECTORS: &str = include_str!("vectors/earthdistance.tsv");

#[test]
fn the_distance_of_two_points_is_that_of_the_reference() {
    let mut library = Library::new(&EXTENSION);
    assert_eq!(VECTORS.lines().count(), 100);
    for line in VECTORS.lines() {
        let [a, b, expected] = line.split('\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
        let args = [a, b].map(|point| Some(library.read(POINTOID, point)));
        let miles = library.call("geo_distance", &args, &[]).unwrap().unwrap().as_f64().unwrap();
        // The last digits are those of the sines of the platform.
        let expected: f64 = expected.parse().unwrap();
        assert!((miles - expected).abs() <= 1e-12 * expected.max(1.0), "{line} {miles}");
    }
}
