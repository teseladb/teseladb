// Origin: a001e0d6c9d7eb6065cbb0e932fcd85d487bb482a6b26ebf4b56538f058a38e4
// Origin: 499d374812f19bc444d0e13993debe2bce502d657321e4fc58a0584a70a1c656
// Origin: c711302192edf4565594fbf979ec19f8336800aaee2db60b8ca34d09468e8c09
// Origin: d3dae623ed1226cfb1f919aafc26f9828c16fd5455974c6a1d425717cb8465ff
// Origin: 65901a10c2eb918ecbc4ca1a50426f04cc164262b902b806892f7311a12e485f
// Origin: 93de298a7e396504189a998d62c3cf8f8589129bbf588ca83d25eeb818ed64fc
//! Rotary positions of one row (`rotary_embedding.cpp` and its NEON and AVX2 kernels): each pair `(real, imag)` of
//! the row turns by the angle whose sine and cosine the tables hold. The pairs are the two halves of the row, or
//! neighbours when it is interleaved. The NEON kernel fuses the second product of each output into the first's
//! result and the AVX2 kernel the first product into the second's, as the originals; the vector kernels read an
//! interleaved row in pairs of lanes the way `vld2q` does, by element.

use super::lanes::Lanes;

/// The original's element-by-element form, the kernel of the CPUs without a vector one.
pub(super) fn fallback(
    input: &[f32],
    sin: &[f32],
    cos: &[f32],
    interleaved: bool,
    output: &mut [f32],
) {
    let dim = input.len();
    let half = dim / 2;
    for i in 0..dim {
        let (cache, sign, j) = if interleaved {
            let sign = i & 1 == 1;
            ((i / 2) % half, sign, if sign { i - 1 } else { i + 1 })
        } else {
            (i % half, i >= half, (i + half) % dim)
        };
        let mut out = input[i] * cos[cache];
        if sign {
            out += input[j] * sin[cache];
        } else {
            out -= input[j] * sin[cache];
        }
        output[i] = out;
    }
}

/// Which product of each output the vector kernel fuses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fusion {
    /// NEON: `real*cos - imag*sin` with `imag*sin` fused, `real*sin + imag*cos` with `imag*cos` fused.
    #[cfg(target_arch = "aarch64")]
    Second,
    /// AVX2: `real*cos - imag*sin` with `real*cos` fused, `real*sin + imag*cos` with `real*sin` fused.
    #[cfg(target_arch = "x86_64")]
    First,
}

#[inline(always)]
fn turn<V: Lanes>(
    v: V,
    fusion: Fusion,
    real: V::F,
    imag: V::F,
    sin: V::F,
    cos: V::F,
) -> (V::F, V::F) {
    match fusion {
        #[cfg(target_arch = "aarch64")]
        Fusion::Second => {
            (v.neg_mul_add(imag, sin, v.mul(real, cos)), v.mul_add(imag, cos, v.mul(real, sin)))
        }
        #[cfg(target_arch = "x86_64")]
        Fusion::First => {
            (v.mul_sub(real, cos, v.mul(imag, sin)), v.mul_add(real, sin, v.mul(imag, cos)))
        }
    }
}

/// The vector kernel of one row; `input.len()` is even and the tables hold half of it.
#[inline(always)]
pub(super) fn kernel<V: Lanes>(
    v: V,
    fusion: Fusion,
    input: &[f32],
    sin: &[f32],
    cos: &[f32],
    interleaved: bool,
    output: &mut [f32],
) {
    let n = V::N;
    let dim = input.len();
    let pair = |real: f32, imag: f32, s: f32, c: f32| {
        (v.scalar_mul_add(-imag, s, real * c), v.scalar_mul_add(imag, c, real * s))
    };
    if !interleaved {
        let half = dim / 2;
        let mut i = 0;
        while i + n <= half {
            let (r, im) = turn(
                v,
                fusion,
                v.load(&input[i..]),
                v.load(&input[half + i..]),
                v.load(&sin[i..]),
                v.load(&cos[i..]),
            );
            v.store(r, &mut output[i..]);
            v.store(im, &mut output[half + i..]);
            i += n;
        }
        for i in i..half {
            (output[i], output[half + i]) = pair(input[i], input[half + i], sin[i], cos[i]);
        }
        return;
    }
    let mut real = [0.0f32; 16];
    let mut imag = [0.0f32; 16];
    let mut i = 0;
    while i + 2 * n <= dim {
        for k in 0..n {
            real[k] = input[i + 2 * k];
            imag[k] = input[i + 2 * k + 1];
        }
        let (r, im) = turn(
            v,
            fusion,
            v.load(&real),
            v.load(&imag),
            v.load(&sin[i / 2..]),
            v.load(&cos[i / 2..]),
        );
        v.store(r, &mut real);
        v.store(im, &mut imag);
        for k in 0..n {
            output[i + 2 * k] = real[k];
            output[i + 2 * k + 1] = imag[k];
        }
        i += 2 * n;
    }
    while i + 1 < dim {
        let c = i / 2;
        (output[i], output[i + 1]) = pair(input[i], input[i + 1], sin[c], cos[c]);
        i += 2;
    }
}
