//! RaBitQ (Gao and Long, "RaBitQ: Quantizing High-Dimensional Vectors with a Theoretical Error Bound for
//! Approximate Nearest Neighbor Search", SIGMOD 2024, arXiv:2405.12497), the experiment of 026 FR-094 next to the
//! binary quantization.
//!
//! Each vector `o_r` is taken relative to the centroid `c` of the segment's vectors and normalized,
//! `o = (o_r − c) / ‖o_r − c‖`, and turned by a fixed random rotation `P⁻¹`. Its code keeps one bit per
//! dimension, the sign of each rotated component: the quantized vector is `x̄ = ±1/√D` per dimension. With the code
//! go three scalars of correction: `‖o_r − c‖`, `⟨ō, o⟩ = Σ|(P⁻¹o)ᵢ| / √D` and `⟨o_r − c, c⟩`. A query is turned
//! by the same rotation and kept in full precision (the paper also quantizes it to four bits, which only adds
//! error). The estimator of `⟨o, q⟩` is `⟨ō, q⟩ / ⟨ō, o⟩`, unbiased, and with probability at least
//! `1 − exp(−c₀ε₀²)` its error is under `√((1 − ⟨ō, o⟩²) / ⟨ō, o⟩²) · ε₀ / √(D − 1)` (theorem 3.2); the paper
//! takes `ε₀ = 1.9`. From it come the squared distance `‖o_r − q_r‖² = ‖o_r − c‖² + ‖q_r − c‖² −
//! 2‖o_r − c‖‖q_r − c‖⟨o, q⟩` and the inner product `⟨o_r, q_r⟩ = ‖o_r − c‖‖q_r − c‖⟨o, q⟩ + ⟨o_r − c, c⟩ +
//! ⟨q_r − c, c⟩ + ‖c‖²`.
//!
//! The rotation is three rounds of random signs and a normalized fast Walsh-Hadamard transform over the dimensions
//! padded with zeros to a power of two `D`, an orthogonal transform as the paper's random orthogonal matrix and
//! `O(D log D)` to apply. Its signs come from a fixed seed: every replica turns the same vectors the same way
//! (D-019).
//!
//! A code is kept as `f32` values like the other quantizations' views: the three scalars, then `D` components of
//! `±1/√D`. A probe, the query as the walk compares it, is `‖q_r − c‖`, `⟨q_r − c, c⟩ + ‖c‖²` and the `D` rotated
//! components of `q`.

/// The `ε₀` of the paper's experiments: about 94 % of the estimates fall within the bound.
pub const EPSILON0: f32 = 1.9;
/// Rounds of signs and transform of the rotation.
const ROUNDS: usize = 3;
/// The seed of the rotation's signs.
const SEED: u64 = 0x5241_4249_5451_0001;
/// Scalars before the components of a code.
const CODE_HEADER: usize = 3;
/// Scalars before the components of a probe.
const PROBE_HEADER: usize = 2;

/// The quantizer of one vector field: its centroid and its rotation.
#[derive(Clone, Debug, PartialEq)]
pub struct Rabitq {
    centroid: Vec<f32>,
    /// `‖c‖²`.
    centroid_norm2: f32,
    /// The dimensions padded to a power of two.
    padded: usize,
    /// `ROUNDS × padded` signs of the rotation.
    signs: Vec<f32>,
}

/// SplitMix64 of `x`.
fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The normalized fast Walsh-Hadamard transform of `v`, whose length is a power of two.
fn hadamard(v: &mut [f32]) {
    let n = v.len();
    let mut h = 1;
    while h < n {
        for start in (0..n).step_by(2 * h) {
            for i in start..start + h {
                let (a, b) = (v[i], v[i + h]);
                v[i] = a + b;
                v[i + h] = a - b;
            }
        }
        h *= 2;
    }
    let scale = 1.0 / (n as f32).sqrt();
    v.iter_mut().for_each(|x| *x *= scale);
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

impl Rabitq {
    /// The quantizer of vectors of `centroid.len()` dimensions around `centroid`.
    pub fn new(centroid: Vec<f32>) -> Rabitq {
        let padded = centroid.len().max(1).next_power_of_two();
        let signs = (0..ROUNDS * padded)
            .map(|i| if mix(SEED ^ i as u64) & 1 == 0 { 1.0 } else { -1.0 })
            .collect();
        let centroid_norm2 = dot(&centroid, &centroid);
        Rabitq { centroid, centroid_norm2, padded, signs }
    }

    /// The quantizer of `vectors` around their mean; the ones of other dimensions or with a component that is not
    /// finite are left out of it.
    pub fn fit<'a>(dims: usize, vectors: impl Iterator<Item = &'a [f32]>) -> Rabitq {
        let mut sum = vec![0f64; dims];
        let mut count = 0u64;
        for v in vectors.filter(|v| v.len() == dims && v.iter().all(|x| x.is_finite())) {
            sum.iter_mut().zip(v).for_each(|(s, &x)| *s += f64::from(x));
            count += 1;
        }
        let n = count.max(1) as f64;
        Rabitq::new(sum.iter().map(|s| (s / n) as f32).collect())
    }

    /// The centroid.
    pub fn centroid(&self) -> &[f32] {
        &self.centroid
    }

    /// The dimensions of a code: the vector's, padded to a power of two.
    pub fn padded(&self) -> usize {
        self.padded
    }

    /// `v − c` and its norm, or none when `v` has other dimensions than the centroid.
    fn residual(&self, v: &[f32]) -> Option<(Vec<f32>, f32)> {
        if v.len() != self.centroid.len() {
            return None;
        }
        let r: Vec<f32> = v.iter().zip(&self.centroid).map(|(x, c)| x - c).collect();
        let norm = dot(&r, &r).sqrt();
        Some((r, norm))
    }

    /// `P⁻¹` of the unit vector `u`, padded.
    fn rotate(&self, u: &[f32]) -> Vec<f32> {
        let mut v = vec![0f32; self.padded];
        v[..u.len()].copy_from_slice(u);
        for round in self.signs.chunks(self.padded) {
            v.iter_mut().zip(round).for_each(|(x, s)| *x *= s);
            hadamard(&mut v);
        }
        v
    }

    /// The unit residual of `v` turned by the rotation, with its norm and `⟨v − c, c⟩`.
    fn turned(&self, v: &[f32]) -> Option<(Vec<f32>, f32, f32)> {
        let (r, norm) = self.residual(v)?;
        let along = dot(&r, &self.centroid);
        let unit: Vec<f32> = match norm > 0.0 {
            true => r.iter().map(|x| x / norm).collect(),
            // The centroid itself: any unit vector; its norm of zero cancels it in every estimate.
            false => (0..r.len()).map(|i| if i == 0 { 1.0 } else { 0.0 }).collect(),
        };
        Some((self.rotate(&unit), norm, along))
    }

    /// The code of `v`: empty for a vector of other dimensions.
    pub fn code(&self, v: &[f32]) -> Vec<f32> {
        let Some((turned, norm, along)) = self.turned(v) else { return Vec::new() };
        let unit = 1.0 / (self.padded as f32).sqrt();
        let ip = turned.iter().map(|x| x.abs()).sum::<f32>() * unit;
        let mut out = Vec::with_capacity(CODE_HEADER + self.padded);
        out.extend([norm, ip, along]);
        out.extend(turned.iter().map(|&x| if x >= 0.0 { unit } else { -unit }));
        out
    }

    /// The probe of the query `q`: empty for a query of other dimensions.
    pub fn probe(&self, q: &[f32]) -> Vec<f32> {
        let Some((turned, norm, along)) = self.turned(q) else { return Vec::new() };
        let mut out = Vec::with_capacity(PROBE_HEADER + self.padded);
        out.extend([norm, along + self.centroid_norm2]);
        out.extend(turned);
        out
    }

    /// The estimate of `⟨o, q⟩` of the unit residuals: `⟨ō, q⟩ / ⟨ō, o⟩`.
    pub fn unit_dot(probe: &[f32], code: &[f32]) -> Option<f32> {
        let (p, c) = (probe.get(PROBE_HEADER..)?, code.get(CODE_HEADER..)?);
        if p.len() != c.len() {
            return None;
        }
        let ip = code[1];
        Some(if ip > 0.0 { dot(p, c) / ip } else { 0.0 })
    }

    /// The bound of theorem 3.2 on the error of [`Rabitq::unit_dot`] for `code`, at `epsilon0`.
    pub fn error_bound(code: &[f32], epsilon0: f32) -> f32 {
        let dims = code.len().saturating_sub(CODE_HEADER) as f32;
        let ip = code.get(1).copied().unwrap_or(0.0);
        if ip <= 0.0 || dims < 2.0 {
            return f32::INFINITY;
        }
        ((1.0 - ip * ip).max(0.0) / (ip * ip)).sqrt() * epsilon0 / (dims - 1.0).sqrt()
    }

    /// The estimate of the squared distance between the query of `probe` and the vector of `code`.
    pub fn squared_distance(probe: &[f32], code: &[f32]) -> f32 {
        let Some(e) = Rabitq::unit_dot(probe, code) else { return f32::INFINITY };
        let (rq, ro) = (probe[0], code[0]);
        (ro * ro + rq * rq - 2.0 * ro * rq * e).max(0.0)
    }

    /// The estimate of the inner product of the query of `probe` and the vector of `code`.
    pub fn inner_product(probe: &[f32], code: &[f32]) -> f32 {
        let Some(e) = Rabitq::unit_dot(probe, code) else { return f32::NEG_INFINITY };
        probe[0] * code[0] * e + code[2] + probe[1]
    }

    /// The section bytes of the centroid: its `u32` length and its components.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.centroid.len() as u32).to_le_bytes());
        self.centroid.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
    }
}

#[cfg(test)]
mod tests;
