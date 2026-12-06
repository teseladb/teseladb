use super::*;

/// A number in `[-1, 1)` from `seed`.
fn uniform(seed: u64) -> f32 {
    (mix(seed) >> 40) as f32 / (1u64 << 23) as f32 - 1.0
}

/// A standard normal number from `seed` (Box-Muller).
fn normal(seed: u64) -> f32 {
    let u1 = ((mix(seed) >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
    let u2 = (mix(seed ^ 0xABCD) >> 11) as f64 / (1u64 << 53) as f64;
    ((-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()) as f32
}

/// `n` vectors of `dims` normal components around an offset, so that the centroid matters.
fn data(n: usize, dims: usize, seed: u64) -> Vec<Vec<f32>> {
    (0..n)
        .map(|i| (0..dims).map(|d| 3.0 + normal(seed ^ ((i as u64) << 20 | d as u64))).collect())
        .collect()
}

fn exact_unit_dot(q: &Rabitq, a: &[f32], b: &[f32]) -> f32 {
    let (ra, na) = q.residual(a).expect("dims");
    let (rb, nb) = q.residual(b).expect("dims");
    dot(&ra, &rb) / (na * nb)
}

#[test]
fn the_rotation_keeps_norms_and_inner_products() {
    let q = Rabitq::new(vec![0.0; 100]);
    assert_eq!(q.padded(), 128);
    let a: Vec<f32> = (0..100).map(uniform).collect();
    let b: Vec<f32> = (0..100).map(|i| uniform(i + 1000)).collect();
    let (ra, rb) = (q.rotate(&a), q.rotate(&b));
    assert!((dot(&ra, &ra) - dot(&a, &a)).abs() < 1e-3);
    assert!((dot(&ra, &rb) - dot(&a, &b)).abs() < 1e-3);
    assert_eq!(q.rotate(&a), ra, "the same rotation every time");
}

#[test]
fn the_estimator_stays_within_its_error_bound_and_is_unbiased() {
    let dims = 128;
    let vectors = data(400, dims, 7);
    let queries = data(50, dims, 99);
    let q = Rabitq::fit(dims, vectors.iter().map(Vec::as_slice));
    let (mut within, mut within_wide, mut total, mut bias) = (0usize, 0usize, 0usize, 0f64);
    for query in &queries {
        let probe = q.probe(query);
        for v in &vectors {
            let code = q.code(v);
            let error =
                Rabitq::unit_dot(&probe, &code).expect("same dims") - exact_unit_dot(&q, v, query);
            total += 1;
            bias += f64::from(error);
            within += usize::from(error.abs() <= Rabitq::error_bound(&code, EPSILON0));
            within_wide += usize::from(error.abs() <= Rabitq::error_bound(&code, 5.0));
        }
    }
    // At ε₀ = 1.9 the error is a normal deviate of 1.9 standard deviations: about 94 % within.
    let share = within as f64 / total as f64;
    assert!(share >= 0.92, "{share} of the estimates within the bound at ε₀ = 1.9");
    assert_eq!(within_wide, total, "every estimate within the bound at ε₀ = 5");
    // Each error has a deviation of about 0.07 here; their mean over 20,000 pairs stays near zero.
    let mean = bias / total as f64;
    assert!(mean.abs() < 1e-2, "mean error {mean}");
}

#[test]
fn distances_and_inner_products_follow_the_estimate() {
    let dims = 64;
    let vectors = data(200, dims, 3);
    let q = Rabitq::fit(dims, vectors.iter().map(Vec::as_slice));
    let query = &data(1, dims, 5)[0];
    let probe = q.probe(query);
    for v in &vectors {
        let code = q.code(v);
        let exact_d2: f32 = v.iter().zip(query).map(|(a, b)| (a - b) * (a - b)).sum();
        let exact_ip = dot(v, query);
        let (ro, rq) = (code[0], probe[0]);
        let slack = Rabitq::error_bound(&code, 5.0);
        assert!(
            (Rabitq::squared_distance(&probe, &code) - exact_d2).abs()
                <= 2.0 * ro * rq * slack + 1e-2
        );
        assert!((Rabitq::inner_product(&probe, &code) - exact_ip).abs() <= ro * rq * slack + 1e-2);
    }
}

#[test]
fn the_nearest_by_estimate_are_near_the_exact_nearest() {
    let dims = 96;
    let vectors = data(500, dims, 11);
    let q = Rabitq::fit(dims, vectors.iter().map(Vec::as_slice));
    let codes: Vec<Vec<f32>> = vectors.iter().map(|v| q.code(v)).collect();
    // The sign bits of the binary quantization of the same vectors, for comparison.
    let signs =
        |v: &[f32]| -> Vec<f32> { v.iter().map(|&x| if x > 0.0 { 1.0 } else { -1.0 }).collect() };
    let signed: Vec<Vec<f32>> = vectors.iter().map(|v| signs(v)).collect();
    let (mut hits, mut sign_hits) = (0, 0);
    for query in &data(20, dims, 12) {
        let probe = q.probe(query);
        let distance =
            |a: &[f32], b: &[f32]| -> f32 { a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum() };
        let nearest = |score: &dyn Fn(usize) -> f32, n: usize| -> Vec<usize> {
            let mut order: Vec<usize> = (0..vectors.len()).collect();
            order.sort_by(|&a, &b| score(a).total_cmp(&score(b)));
            order.truncate(n);
            order
        };
        let want = nearest(&|i| distance(&vectors[i], query), 10);
        let by_estimate = nearest(&|i| Rabitq::squared_distance(&probe, &codes[i]), 50);
        let query_signs = signs(query);
        let by_signs = nearest(&|i| distance(&signed[i], &query_signs), 50);
        hits += want.iter().filter(|i| by_estimate.contains(i)).count();
        sign_hits += want.iter().filter(|i| by_signs.contains(i)).count();
    }
    // The ten nearest of each query among the fifty nearest by estimate, what a second pass on the whole vectors
    // with an oversampling of five finds: nine in ten of them, and more than with the sign bits.
    assert!(hits >= 180, "{hits} of 200");
    assert!(hits > sign_hits, "{hits} against {sign_hits} with the sign bits");
}

#[test]
fn a_vector_of_other_dimensions_has_no_code_and_the_centroid_estimates_its_own_distance() {
    let q = Rabitq::new(vec![1.0, 2.0, 3.0]);
    assert!(q.code(&[1.0, 2.0]).is_empty());
    assert!(q.probe(&[1.0]).is_empty());
    assert_eq!(Rabitq::unit_dot(&q.probe(&[1.0, 2.0]), &q.code(&[1.0, 2.0, 3.0])), None);
    let code = q.code(&[1.0, 2.0, 3.0]);
    let probe = q.probe(&[2.0, 2.0, 3.0]);
    assert!((Rabitq::squared_distance(&probe, &code) - 1.0).abs() < 1e-5);
    assert!((Rabitq::inner_product(&probe, &code) - 15.0).abs() < 1e-4);
}
