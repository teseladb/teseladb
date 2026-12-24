//! Arithmetic modulo a large odd number, for the formats that do RSA and `ElGamal` with their own padding.
//! The numbers are big-endian byte strings.

use crate::bigint::{MAX_LIMBS, Mont, ct_is_zero, from_be_bytes, reduce, to_be_bytes};

/// An odd modulus of up to 8192 bits.
#[derive(Clone, Debug)]
pub struct Modulus {
    mont: Mont,
}

fn limbs(bytes: &[u8]) -> Vec<u64> {
    let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
    let bytes = &bytes[start..];
    let mut limbs = vec![0u64; bytes.len().div_ceil(8).max(1)];
    from_be_bytes(bytes, &mut limbs);
    limbs
}

impl Modulus {
    /// `None` for an even modulus, for one below three and for one too large.
    #[must_use]
    pub fn new(modulus: &[u8]) -> Option<Modulus> {
        let m = limbs(modulus);
        let valid = m[0] & 1 == 1 && (m.len() > 1 || m[0] > 1) && m.len() <= MAX_LIMBS;
        valid.then(|| Modulus { mont: Mont::new(&m) })
    }

    /// The Montgomery form of a number, reduced first.
    fn enter(&self, value: &[u8]) -> Vec<u64> {
        let (mut reduced, mut form) = (self.zero(), self.zero());
        reduce(&limbs(value), &self.mont.m, &mut reduced);
        self.mont.to_mont(&reduced, &mut form);
        form
    }

    /// The number of a Montgomery form, with as many bytes as the modulus and some zeros before.
    fn leave(&self, form: &[u64]) -> Vec<u8> {
        let mut plain = self.zero();
        self.mont.mont_to_plain(form, &mut plain);
        let mut out = vec![0u8; plain.len() * 8];
        to_be_bytes(&plain, &mut out);
        out
    }

    fn zero(&self) -> Vec<u64> {
        vec![0; self.mont.limbs()]
    }

    /// `base^exponent mod m`; the time depends on the length of the exponent alone.
    #[must_use]
    pub fn pow(&self, base: &[u8], exponent: &[u8]) -> Vec<u8> {
        let mut out = self.zero();
        self.mont.pow(&self.enter(base), &limbs(exponent), &mut out);
        self.leave(&out)
    }

    /// `a·b mod m`.
    #[must_use]
    pub fn mul(&self, a: &[u8], b: &[u8]) -> Vec<u8> {
        let mut out = self.zero();
        self.mont.mul(&self.enter(a), &self.enter(b), &mut out);
        self.leave(&out)
    }

    /// `a⁻¹ mod m` for a prime modulus; `None` for zero.
    #[must_use]
    pub fn invert(&self, a: &[u8]) -> Option<Vec<u8>> {
        let form = self.enter(a);
        if ct_is_zero(&form) != 0 {
            return None;
        }
        let mut out = self.zero();
        self.mont.invert_prime(&form, &mut out);
        Some(self.leave(&out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b))
    }

    #[test]
    fn small_numbers_are_as_by_hand() {
        let m = Modulus::new(&[0, 0, 0x03, 0xe5]).expect("an odd modulus"); // 997
        assert_eq!(number(&m.pow(&[5], &[200])), (0..200).fold(1, |n, _| n * 5 % 997));
        assert_eq!(number(&m.pow(&[0x10, 0x00], &[1])), 4096 % 997);
        assert_eq!(number(&m.mul(&[0x03, 0xe4], &[0x03, 0xe4])), 1);
        let inverse = m.invert(&[123]).expect("an inverse");
        assert_eq!(number(&m.mul(&inverse, &[123])), 1);
        assert_eq!(m.invert(&[0x03, 0xe5]), None);
    }

    #[test]
    fn a_modulus_has_to_be_odd_and_fit() {
        assert!(Modulus::new(&[4]).is_none());
        assert!(Modulus::new(&[1]).is_none());
        assert!(Modulus::new(&[]).is_none());
        assert!(Modulus::new(&[0xff; 1025]).is_none());
        assert!(Modulus::new(&[0xff; 1024]).is_some());
    }
}
