//! The distances between vectors (026 FR-051): the dot product, the squared euclidean distance and the cosine, as
//! `$vectorSearch` scores with them (011) and as the vector functions of SQL compute them. One implementation for both,
//! so a distance in SQL is the one the search ranks by.
//!
//! The sums follow the reference search library's scalar vector code: fused multiply-adds, in four accumulators for
//! the first multiple of four terms of a vector longer than 32 dimensions (measured: the euclidean score of an
//! 8-dimension vector of `tests/compat/scenarios/vector-quantization.json` matches the reference search server only
//! with fused multiply-adds).

/// Above this length the reference search library's scalar code adds the terms in four accumulators.
const UNROLL_ABOVE: usize = 32;

/// `Σ term(i)` as the reference search library's scalar vector code adds it: fused multiply-adds, in four accumulators
/// for the first multiple of four terms of a long vector, then one by one.
fn fused_sum(len: usize, term: impl Fn(usize) -> (f32, f32)) -> f32 {
    let mut res = 0f32;
    let mut i = 0;
    if len > UNROLL_ABOVE {
        let mut acc = [0f32; 4];
        while i + 4 <= len {
            for (k, a) in acc.iter_mut().enumerate() {
                let (x, y) = term(i + k);
                *a = x.mul_add(y, *a);
            }
            i += 4;
        }
        res += acc[0] + acc[1] + acc[2] + acc[3];
    }
    while i < len {
        let (x, y) = term(i);
        res = x.mul_add(y, res);
        i += 1;
    }
    res
}

// `#[inline]` on each: the graph search calls them from another crate for every pair it compares, and inlines them
// as it did when they were its own.

/// The dot product of two vectors of the same length.
#[inline]
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    fused_sum(a.len().min(b.len()), |i| (a[i], b[i]))
}

/// The squared euclidean distance of two vectors of the same length.
#[inline]
pub fn squared_distance(a: &[f32], b: &[f32]) -> f32 {
    fused_sum(a.len().min(b.len()), |i| {
        let d = a[i] - b[i];
        (d, d)
    })
}

/// The cosine of the angle between two vectors of the same length: the dot product divided by the root of the norms'
/// product, which multiply and take their root in double precision (measured: the single-precision roots differ in
/// the last bit from the reference search server). 0 when either vector has norm zero.
#[inline]
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    cosine_of_nonzero(a, b).unwrap_or(0.0)
}

/// [`cosine`], or `None` when either vector has norm zero and so no direction: SQL's `vec_cosine_distance` is NULL
/// there (026 FR-051), where the search scores it as a cosine of 0.
#[inline]
pub fn cosine_of_nonzero(a: &[f32], b: &[f32]) -> Option<f32> {
    let (na, nb) = (f64::from(dot(a, a)), f64::from(dot(b, b)));
    match na == 0.0 || nb == 0.0 {
        true => None,
        false => Some((f64::from(dot(a, b)) / (na * nb).sqrt()) as f32),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn distances_of_two_dimensions() {
        let (a, b) = ([1.0, 0.0], [0.0, 1.0]);
        assert_eq!(1.0 / (1.0 + squared_distance(&a, &b)), 1.0 / 3.0);
        assert_eq!(cosine(&a, &b), 0.0);
        assert_eq!(cosine(&a, &a), 1.0);
        // A vector of norm zero has no direction: its cosine with any other is 0.
        assert_eq!(cosine(&a, &[0.0, 0.0]), 0.0);
        assert_eq!(cosine_of_nonzero(&a, &[0.0, 0.0]), None);
        assert_eq!(cosine_of_nonzero(&[0.0, 0.0], &a), None);
        assert_eq!(cosine_of_nonzero(&a, &a), Some(1.0));
        assert_eq!(dot(&a, &a), 1.0);
        assert_eq!(dot(&[2.0, 3.0], &[4.0, -1.0]), 5.0);
        assert_eq!(squared_distance(&[1.0, 1.0], &[4.0, 5.0]), 25.0);
    }
}

/// A vector longer than 32 dimensions adds in four accumulators first (`m87.js` of lane 3: the
/// euclidean score of these 41 dimensions on the reference search server 1.70.6).
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod long_vectors {
    use super::squared_distance;

    const A: [f32; 41] = [
        1.1528152,
        1.2457374,
        0.19333442,
        -1.0368195,
        -1.3137263,
        -0.38279924,
        0.9000716,
        1.3554208,
        0.5646023,
        -0.74530894,
        -1.3699865,
        -0.7351049,
        0.5756288,
        1.3571321,
        0.89089435,
        -0.39442754,
        -1.3171146,
        -1.0288526,
        0.20533177,
        1.250735,
        1.1462182,
        -0.012126294,
        -1.1593219,
        -1.2406423,
        -0.1813219,
        1.044705,
        1.310235,
        0.37114093,
        -0.90917844,
        -1.3536034,
        -0.5535316,
        0.75545454,
        1.3698792,
        0.72484326,
        -0.58661026,
        -1.358737,
        -0.8816472,
        0.40602496,
        1.3203996,
        1.020805,
        -0.21731305,
    ];
    const B: [f32; 41] = [
        0.91,
        0.6960064,
        0.1546701,
        -0.45940995,
        -0.85742235,
        -0.8521756,
        -0.44613734,
        0.16972625,
        0.70576495,
        0.90987134,
        0.6860511,
        0.13957022,
        -0.4725527,
        -0.86242664,
        -0.8466879,
        -0.4327386,
        0.18473442,
        0.715324,
        0.90948546,
        0.6759018,
        0.124430865,
        -0.4855618,
        -0.86718714,
        -0.84096086,
        -0.41921753,
        0.19969037,
        0.7246807,
        0.90884244,
        0.6655613,
        0.10925634,
        -0.49843362,
        -0.8717025,
        -0.83499604,
        -0.4055779,
        0.21458985,
        0.73383266,
        0.9079425,
        0.65503275,
        0.09405093,
        -0.51116455,
        -0.8759713,
    ];

    #[test]
    fn euclidean_score_of_41_dimensions() {
        assert_eq!(1.0 / (1.0 + squared_distance(&B, &A)), 0.017_494_7_f32);
    }
}
