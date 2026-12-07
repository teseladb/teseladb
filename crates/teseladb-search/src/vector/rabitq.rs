//! RaBitQ (Gao and Long, "RaBitQ: Quantizing High-Dimensional Vectors with a Theoretical Error Bound for
//! Approximate Nearest Neighbor Search", SIGMOD 2024, arXiv:2405.12497), the experiment of 026 FR-094 next to the
//! binary quantization.
//!
//! Each vector `o_r` is taken relative to the centroid `c` of the segment's vectors and normalized,
//! `o = (o_r − c) / ‖o_r − c‖`, and turned by a fixed random rotation `P⁻¹`. Its code keeps one bit per
//! dimension, the sign of each rotated component, packed 64 to a word ([`super::bits`]): the quantized vector is
//! `x̄ = (2b − 1)/√D`. With the bits go three scalars of correction: `‖o_r − c‖`, `⟨ō, o⟩ = Σ|(P⁻¹o)ᵢ| / √D` and
//! `⟨o_r − c, c⟩`. The estimator of `⟨o, q⟩` is `⟨ō, q⟩ / ⟨ō, o⟩`, unbiased, and with probability at least
//! `1 − exp(−c₀ε₀²)` its error is under `√((1 − ⟨ō, o⟩²) / ⟨ō, o⟩²) · ε₀ / √(D − 1)` (theorem 3.2); the paper
//! takes `ε₀ = 1.9`. From it come the squared distance `‖o_r − q_r‖² = ‖o_r − c‖² + ‖q_r − c‖² −
//! 2‖o_r − c‖‖q_r − c‖⟨o, q⟩` and the inner product `⟨o_r, q_r⟩ = ‖o_r − c‖‖q_r − c‖⟨o, q⟩ + ⟨o_r − c, c⟩ +
//! ⟨q_r − c, c⟩ + ‖c‖²`.
//!
//! The query is turned by the same rotation and quantized as in section 3.3 of the paper to [`QUERY_BITS`] bits
//! per dimension, `q̄ᵢ = Δ·uᵢ + v_l` with `uᵢ = ⌊(q'ᵢ − v_l)/Δ + dᵢ⌋`, where `v_l` and `v_r` are its lowest and
//! highest rotated component, `Δ = (v_r − v_l)/(2^B − 1)` and `dᵢ` a fixed dither in `[0, 1)` per dimension (the
//! paper's randomized rounding, from a fixed seed so that every replica ranks alike). Each bit of the `uᵢ` makes a
//! plane of packed bits, and `⟨x̄, q̄⟩ = (2Δ/√D)·Σⱼ 2ʲ·popcount(b ∧ uʲ) + (2v_l/√D)·popcount(b) − (Δ/√D)·Σuᵢ −
//! √D·v_l`: the walk compares a probe with a code with population counts only. The paper takes `B = 4`, whose error
//! it shows negligible in high dimensions; with 16 dimensions it already moved the estimates of a search without
//! the second pass past what the graph's tests accept, so `B = 8`, at twice the population counts.
//!
//! The rotation is three rounds of random signs and a normalized fast Walsh-Hadamard transform over the dimensions
//! padded with zeros to a power of two `D`, an orthogonal transform as the paper's random orthogonal matrix and
//! `O(D log D)` to apply. Its signs come from a fixed seed: every replica turns the same vectors the same way
//! (D-019).

use super::bits::{WORD_BITS, ones, ones_and, pack, words_for};

/// The `ε₀` of the paper's experiments: about 94 % of the estimates fall within the bound.
pub const EPSILON0: f32 = 1.9;
/// Bits per dimension of a quantized query, the paper's `B_q`.
pub const QUERY_BITS: usize = 8;
/// The highest value of a quantized query component.
const QUERY_TOP: f32 = ((1 << QUERY_BITS) - 1) as f32;
/// Rounds of signs and transform of the rotation.
const ROUNDS: usize = 3;
/// The seed of the rotation's signs.
const SEED: u64 = 0x5241_4249_5451_0001;
/// The seed of the dither of the query's quantization.
const DITHER_SEED: u64 = 0x5241_4249_5451_0002;
/// Scalars of correction of a code in a section.
pub const CODE_SCALARS: usize = 3;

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

/// The code of a vector: its packed bits and its scalars of correction.
#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    /// `‖o_r − c‖`.
    norm: f32,
    /// `⟨ō, o⟩`.
    ip: f32,
    /// `⟨o_r − c, c⟩`.
    along: f32,
    /// The signs of the rotated unit residual, `D` bits.
    bits: Vec<u64>,
}

/// A query as the walk compares it with the codes: its rotated components quantized to [`QUERY_BITS`] bits and
/// kept as planes of packed bits, with the scalars of the estimates.
#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    /// `‖q_r − c‖`.
    norm: f32,
    /// `⟨q_r − c, c⟩ + ‖c‖²`.
    offset: f32,
    /// `v_l`.
    low: f32,
    /// `Δ`.
    delta: f32,
    /// `Σuᵢ`.
    sum: u32,
    /// Plane `j` (bit `j` of every `uᵢ`) in the words `j·W..(j+1)·W`.
    planes: Vec<u64>,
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

/// The dither of dimension `i` of a quantized query, in `[0, 1)`.
fn dither(i: usize) -> f32 {
    (mix(DITHER_SEED ^ i as u64) >> 40) as f32 / (1u64 << 24) as f32
}

/// The quantization of the rotated query `turned`: `v_l`, `Δ` and the `uᵢ`.
fn quantize(turned: &[f32]) -> (f32, f32, Vec<u8>) {
    let low = turned.iter().copied().fold(f32::INFINITY, f32::min);
    let high = turned.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let delta = if high > low { (high - low) / QUERY_TOP } else { 0.0 };
    let u = turned
        .iter()
        .enumerate()
        .map(|(i, &x)| match delta > 0.0 {
            true => ((x - low) / delta + dither(i)).floor().clamp(0.0, QUERY_TOP) as u8,
            false => 0,
        })
        .collect();
    (low, delta, u)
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

    /// The words of a code's bits.
    pub fn words(&self) -> usize {
        words_for(self.padded)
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

    /// The code of `v`: none for a vector of other dimensions.
    pub fn code(&self, v: &[f32]) -> Option<Code> {
        let (turned, norm, along) = self.turned(v)?;
        let ip = turned.iter().map(|x| x.abs()).sum::<f32>() / (self.padded as f32).sqrt();
        let bits = pack(self.padded, |i| turned[i] >= 0.0);
        Some(Code { norm, ip, along, bits })
    }

    /// The code of a section: its scalars and words, or none when the words are not as many as a code has or a bit
    /// past the last dimension is set.
    pub fn code_from_parts(&self, [norm, ip, along]: [f32; 3], bits: Vec<u64>) -> Option<Code> {
        let tail = self.padded % WORD_BITS;
        let clean = tail == 0 || bits.last().is_some_and(|w| w >> tail == 0);
        (bits.len() == self.words() && clean).then_some(Code { norm, ip, along, bits })
    }

    /// The probe of the query `q`: none for a query of other dimensions.
    pub fn probe(&self, q: &[f32]) -> Option<Probe> {
        let (turned, norm, along) = self.turned(q)?;
        let (low, delta, u) = quantize(&turned);
        let words = self.words();
        let mut planes = Vec::with_capacity(QUERY_BITS * words);
        for j in 0..QUERY_BITS {
            planes.extend(pack(self.padded, |i| u[i] >> j & 1 == 1));
        }
        let sum = u.iter().map(|&x| u32::from(x)).sum();
        Some(Probe { norm, offset: along + self.centroid_norm2, low, delta, sum, planes })
    }

    /// `⟨x̄, q̄⟩` from the integer sums `Σbᵢuᵢ`, `Σbᵢ` and `Σuᵢ`.
    fn quantized_dot(&self, probe: &Probe, bu: u32, b: u32, u: u32) -> f32 {
        let root = (self.padded as f32).sqrt();
        let (low, delta) = (probe.low, probe.delta);
        (2.0 * delta * bu as f32 + 2.0 * low * b as f32 - delta * u as f32) / root - root * low
    }

    /// `⟨x̄, q̄⟩ / ⟨ō, o⟩` from the integer sums of [`Rabitq::quantized_dot`].
    fn estimate(&self, probe: &Probe, code: &Code, (bu, b, u): (u32, u32, u32)) -> f32 {
        match code.ip > 0.0 {
            true => self.quantized_dot(probe, bu, b, u) / code.ip,
            false => 0.0,
        }
    }

    /// The estimate of `⟨o, q⟩` of the unit residuals, `⟨x̄, q̄⟩ / ⟨ō, o⟩`, from population counts over the packed
    /// words; none when the probe or the code is not of this quantizer's dimensions.
    pub fn unit_dot(&self, probe: &Probe, code: &Code) -> Option<f32> {
        let words = self.words();
        if code.bits.len() != words || probe.planes.len() != QUERY_BITS * words {
            return None;
        }
        let bu = (0..QUERY_BITS)
            .map(|j| ones_and(&code.bits, &probe.planes[j * words..(j + 1) * words]) << j)
            .sum();
        Some(self.estimate(probe, code, (bu, ones(&code.bits), probe.sum)))
    }

    /// The bound of theorem 3.2 on the error of [`Rabitq::unit_dot`] for `code`, at `epsilon0`.
    pub fn error_bound(&self, code: &Code, epsilon0: f32) -> f32 {
        let dims = self.padded as f32;
        if code.ip <= 0.0 || dims < 2.0 {
            return f32::INFINITY;
        }
        ((1.0 - code.ip * code.ip).max(0.0) / (code.ip * code.ip)).sqrt() * epsilon0
            / (dims - 1.0).sqrt()
    }

    /// The estimate of the squared distance between the query of `probe` and the vector of `code`.
    pub fn squared_distance(&self, probe: &Probe, code: &Code) -> f32 {
        let Some(e) = self.unit_dot(probe, code) else { return f32::INFINITY };
        let (rq, ro) = (probe.norm, code.norm);
        (ro * ro + rq * rq - 2.0 * ro * rq * e).max(0.0)
    }

    /// The estimate of the inner product of the query of `probe` and the vector of `code`.
    pub fn inner_product(&self, probe: &Probe, code: &Code) -> f32 {
        let Some(e) = self.unit_dot(probe, code) else { return f32::NEG_INFINITY };
        probe.norm * code.norm * e + code.along + probe.offset
    }

    /// The section bytes of the centroid: its `u32` length and its components.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.centroid.len() as u32).to_le_bytes());
        self.centroid.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
    }

    /// The bytes a code takes in memory past its header.
    pub fn code_heap_bytes(&self) -> usize {
        self.words() * std::mem::size_of::<u64>()
    }
}

impl Code {
    /// `‖o_r − c‖`.
    pub fn norm(&self) -> f32 {
        self.norm
    }

    /// The section bytes of the code: its three scalars, then its words.
    pub fn encode(&self, out: &mut Vec<u8>) {
        [self.norm, self.ip, self.along]
            .iter()
            .for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        self.bits.iter().for_each(|w| out.extend_from_slice(&w.to_le_bytes()));
    }
}

impl Probe {
    /// `‖q_r − c‖`.
    pub fn norm(&self) -> f32 {
        self.norm
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
