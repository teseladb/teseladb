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
        let probe = q.probe(query).expect("dims");
        for v in &vectors {
            let code = q.code(v).expect("dims");
            let error =
                q.unit_dot(&probe, &code).expect("same dims") - exact_unit_dot(&q, v, query);
            total += 1;
            bias += f64::from(error);
            within += usize::from(error.abs() <= q.error_bound(&code, EPSILON0));
            within_wide += usize::from(error.abs() <= q.error_bound(&code, 5.0));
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
    let probe = q.probe(query).expect("dims");
    for v in &vectors {
        let code = q.code(v).expect("dims");
        let exact_d2: f32 = v.iter().zip(query).map(|(a, b)| (a - b) * (a - b)).sum();
        let exact_ip = dot(v, query);
        let (ro, rq) = (code.norm(), probe.norm());
        let slack = q.error_bound(&code, 5.0);
        assert!(
            (q.squared_distance(&probe, &code) - exact_d2).abs() <= 2.0 * ro * rq * slack + 1e-2
        );
        assert!((q.inner_product(&probe, &code) - exact_ip).abs() <= ro * rq * slack + 1e-2);
    }
}

#[test]
fn the_nearest_by_estimate_are_near_the_exact_nearest() {
    let dims = 96;
    let vectors = data(500, dims, 11);
    let q = Rabitq::fit(dims, vectors.iter().map(Vec::as_slice));
    let codes: Vec<Code> = vectors.iter().map(|v| q.code(v).expect("dims")).collect();
    // The sign bits of the binary quantization of the same vectors, for comparison.
    let signs =
        |v: &[f32]| -> Vec<f32> { v.iter().map(|&x| if x > 0.0 { 1.0 } else { -1.0 }).collect() };
    let signed: Vec<Vec<f32>> = vectors.iter().map(|v| signs(v)).collect();
    let (mut hits, mut sign_hits) = (0, 0);
    for query in &data(20, dims, 12) {
        let probe = q.probe(query).expect("dims");
        let distance =
            |a: &[f32], b: &[f32]| -> f32 { a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum() };
        let nearest = |score: &dyn Fn(usize) -> f32, n: usize| -> Vec<usize> {
            let mut order: Vec<usize> = (0..vectors.len()).collect();
            order.sort_by(|&a, &b| score(a).total_cmp(&score(b)));
            order.truncate(n);
            order
        };
        let want = nearest(&|i| distance(&vectors[i], query), 10);
        let by_estimate = nearest(&|i| q.squared_distance(&probe, &codes[i]), 50);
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
    assert!(q.code(&[1.0, 2.0]).is_none());
    assert!(q.probe(&[1.0]).is_none());
    let code = q.code(&[1.0, 2.0, 3.0]).expect("dims");
    let probe = q.probe(&[2.0, 2.0, 3.0]).expect("dims");
    assert!((q.squared_distance(&probe, &code) - 1.0).abs() < 1e-5);
    assert!((q.inner_product(&probe, &code) - 15.0).abs() < 1e-4);
    // A code or a probe of another quantizer's dimensions is not compared.
    let wide = Rabitq::new(vec![0.0; 200]);
    let other = wide.code(&[0.5; 200]).expect("dims");
    assert_eq!(q.unit_dot(&probe, &other), None);
    assert_eq!(q.squared_distance(&probe, &other), f32::INFINITY);
    let wide_probe = wide.probe(&[0.25; 200]).expect("dims");
    assert_eq!(q.unit_dot(&wide_probe, &code), None, "a probe of other dimensions");
    assert_eq!(q.inner_product(&wide_probe, &code), f32::NEG_INFINITY);
}

#[test]
fn the_fit_leaves_out_vectors_of_other_dimensions_and_with_components_not_finite() {
    let vectors: [&[f32]; 4] = [&[1.0, 1.0], &[3.0, 3.0], &[1.0, 2.0, 3.0], &[f32::NAN, 0.0]];
    assert_eq!(Rabitq::fit(2, vectors.into_iter()).centroid(), &[2.0, 2.0]);
    assert_eq!(Rabitq::fit(2, std::iter::empty()).centroid(), &[0.0, 0.0], "no vector");
}

/// One dimension: the rotated query has a single value, so its quantization has no step, and the error bound of a
/// code is unbounded, as is that of a code whose projection on its signs is not over zero.
#[test]
fn a_single_dimension_and_a_flat_code_have_no_error_bound() {
    let one = Rabitq::new(vec![0.0]);
    let probe = one.probe(&[3.0]).expect("dims");
    assert_eq!(probe.delta, 0.0);
    assert!(probe.planes.iter().all(|&w| w == 0), "every quantized value is 0");
    let code = one.code(&[2.0]).expect("dims");
    assert_eq!(one.error_bound(&code, 1.9), f32::INFINITY);
    let q = Rabitq::new(vec![0.0; 4]);
    let flat = q.code_from_parts([1.0, 0.0, 0.0], vec![0]).expect("one clean word");
    assert_eq!(q.error_bound(&flat, 1.9), f32::INFINITY);
    let code = q.code(&[1.0, 0.0, 0.0, 0.0]).expect("dims");
    assert!(q.error_bound(&code, 1.9).is_finite());
}

/// `⟨x̄, q̄⟩` the slow way: the signs of the rotated vector and the quantized query unpacked, one dimension at a
/// time, with the integer sums then taken as the packed estimate takes them.
fn unpacked_unit_dot(q: &Rabitq, v: &[f32], query: &[f32]) -> f32 {
    let (turned_v, _, _) = q.turned(v).expect("dims");
    let (turned_q, _, _) = q.turned(query).expect("dims");
    let (_, _, u) = quantize(&turned_q);
    let signs: Vec<u32> = turned_v.iter().map(|&x| u32::from(x >= 0.0)).collect();
    let bu: u32 = signs.iter().zip(&u).map(|(&b, &u)| b * u32::from(u)).sum();
    let b: u32 = signs.iter().sum();
    let su: u32 = u.iter().map(|&x| u32::from(x)).sum();
    let (probe, code) = (q.probe(query).expect("dims"), q.code(v).expect("dims"));
    q.estimate(&probe, &code, (bu, b, su))
}

#[test]
fn the_quantized_query_adds_little_to_the_estimate_of_the_whole_query() {
    for dims in [8usize, 16, 128] {
        let vectors = data(200, dims, 3);
        let q = Rabitq::fit(dims, vectors.iter().map(Vec::as_slice));
        let root = (q.padded() as f32).sqrt();
        for query in &data(5, dims, 5) {
            let probe = q.probe(query).expect("dims");
            let (turned_q, _, _) = q.turned(query).expect("dims");
            for v in &vectors {
                let code = q.code(v).expect("dims");
                let (turned_v, _, _) = q.turned(v).expect("dims");
                // `⟨x̄, q⟩ / ⟨ō, o⟩` with the rotated query in full precision.
                let sign = |x: f32| if x >= 0.0 { 1.0 } else { -1.0 };
                let whole: f32 =
                    turned_v.iter().zip(&turned_q).map(|(&x, &y)| sign(x) * y / root).sum();
                let whole = whole / code.ip;
                let packed = q.unit_dot(&probe, &code).expect("same dims");
                assert!(
                    (packed - whole).abs() < 0.02,
                    "{dims} dimensions: {packed} against {whole}"
                );
            }
        }
    }
}

#[test]
fn the_packed_estimate_equals_the_unpacked_one_bit_for_bit() {
    for dims in [3, 8, 64, 100, 128, 384] {
        let vectors = data(60, dims, 41);
        let q = Rabitq::fit(dims, vectors.iter().map(Vec::as_slice));
        for query in &data(5, dims, 42) {
            let probe = q.probe(query).expect("dims");
            for v in &vectors {
                let code = q.code(v).expect("dims");
                let packed = q.unit_dot(&probe, &code).expect("same dims");
                let unpacked = unpacked_unit_dot(&q, v, query);
                assert_eq!(packed.to_bits(), unpacked.to_bits(), "{dims} dimensions");
            }
        }
    }
}

#[test]
fn the_quantized_query_keeps_its_bits_and_stays_near_the_rotated_one() {
    let q = Rabitq::new(vec![0.0; 128]);
    let query = &data(1, 128, 43)[0];
    let (turned, _, _) = q.turned(query).expect("dims");
    let (low, delta, u) = quantize(&turned);
    let top = ((1u32 << QUERY_BITS) - 1) as u8;
    assert!(u.iter().all(|&x| x <= top));
    assert!(u.contains(&0) && u.contains(&top), "the range reaches both ends");
    for (x, &u) in turned.iter().zip(&u) {
        assert!((low + delta * f32::from(u) - x).abs() <= delta + 1e-6);
    }
    let probe = q.probe(query).expect("dims");
    assert_eq!(probe.planes.len(), QUERY_BITS * q.words());
    // The code of a vector keeps one bit per padded dimension and no more.
    let code = q.code(query).expect("dims");
    assert_eq!(code.bits.len(), 2);
    assert_eq!(
        q.code_from_parts([1.0, 0.5, 0.0], code.bits.clone()),
        Some(Code { norm: 1.0, ip: 0.5, along: 0.0, bits: code.bits.clone() })
    );
    assert_eq!(q.code_from_parts([1.0, 0.5, 0.0], vec![0]), None);
    let small = Rabitq::new(vec![0.0; 5]);
    assert_eq!(small.code_from_parts([1.0, 0.5, 0.0], vec![1 << 8]), None);
    assert!(small.code_from_parts([1.0, 0.5, 0.0], vec![0xFF]).is_some());
}
