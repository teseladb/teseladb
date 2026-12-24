//! The large numbers of the keys, and what is done with them. Translated from contrib/pgcrypto/pgp-mpi.c and
//! contrib/pgcrypto/pgp-mpi-openssl.c of the reference (see NOTICE).

use teseladb_crypto::modular::Modulus;

use super::super::error::{Px, PxResult};
use super::Context;
use super::pull::{Pull, read_exact};

/// A number with the bits that it says to have.
#[derive(Clone, Debug)]
pub(super) struct Mpi {
    bits: usize,
    pub(super) bytes: Vec<u8>,
}

/// The bits of a number that does not start by zeros.
fn count_bits(bytes: &[u8]) -> usize {
    let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
    bytes[start..].first().map_or(0, |b| (bytes.len() - start) * 8 - b.leading_zeros() as usize)
}

impl Mpi {
    pub(super) fn new(bytes: &[u8]) -> Mpi {
        let bits = count_bits(bytes);
        Mpi { bits, bytes: bytes[bytes.len() - bits.div_ceil(8)..].to_vec() }
    }

    pub(super) fn read(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<Mpi> {
        let head = read_exact(ctx, src, 2)?;
        let bits = usize::from(head[0]) << 8 | usize::from(head[1]);
        Ok(Mpi { bits, bytes: read_exact(ctx, src, bits.div_ceil(8))? })
    }

    pub(super) fn write(&self, out: &mut Vec<u8>) {
        out.extend((self.bits as u16).to_be_bytes());
        out.extend(&self.bytes);
    }

    /// The bytes, if the number has the bits that it says.
    fn checked(&self, ctx: &mut Context) -> PxResult<&[u8]> {
        let bits = count_bits(&self.bytes);
        if bits == self.bits {
            return Ok(&self.bytes);
        }
        let said = self.bits;
        ctx.note(format!("mpi_to_bn: bignum conversion failed: mpi={said}, bn={bits}"));
        Err(Px::Math)
    }

    fn modulus(&self, ctx: &mut Context) -> PxResult<Modulus> {
        Modulus::new(self.checked(ctx)?).ok_or(Px::Math)
    }
}

/// `base^exponent`, which is all that RSA does both to encrypt and to decrypt.
pub(super) fn power(ctx: &mut Context, base: &Mpi, exponent: &Mpi, modulus: &Mpi) -> PxResult<Mpi> {
    let (base, exponent) = (base.checked(ctx)?, exponent.checked(ctx)?);
    Ok(Mpi::new(&modulus.modulus(ctx)?.pow(base, exponent)))
}

/// The bits of the number by chance of each message, which can be much shorter than the modulus.
fn chance_bits(modulus: usize) -> usize {
    if modulus <= 5120 { modulus / 10 + 160 } else { (modulus / 8 + 200) * 3 / 2 }
}

/// The two numbers of a message by `ElGamal`: `g^k` and `m·y^k`.
pub(super) fn elgamal_encrypt(
    ctx: &mut Context,
    [p, g, y]: [&Mpi; 3],
    message: &Mpi,
) -> PxResult<[Mpi; 2]> {
    let (message, g, y) = (message.checked(ctx)?, g.checked(ctx)?, y.checked(ctx)?);
    let modulus = p.modulus(ctx)?;
    let bits = chance_bits(p.bits);
    let mut k = ctx.random(bits.div_ceil(8));
    let first = 1 << ((bits - 1) % 8);
    k[0] = k[0] & (first - 1) | first;
    let shared = modulus.pow(y, &k);
    Ok([Mpi::new(&modulus.pow(g, &k)), Mpi::new(&modulus.mul(message, &shared))])
}

/// The message of the two numbers: `c2 / c1^x`.
pub(super) fn elgamal_decrypt(
    ctx: &mut Context,
    (p, x): (&Mpi, &Mpi),
    [c1, c2]: [&Mpi; 2],
) -> PxResult<Mpi> {
    let (c1, c2, x) = (c1.checked(ctx)?, c2.checked(ctx)?, x.checked(ctx)?);
    let modulus = p.modulus(ctx)?;
    let inverse = modulus.invert(&modulus.pow(c1, x)).ok_or(Px::Math)?;
    Ok(Mpi::new(&modulus.mul(c2, &inverse)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_has_no_zeros_before() {
        for (bytes, bits, len) in [
            (&[][..], 0, 0),
            (&[0, 0], 0, 0),
            (&[0, 1], 1, 1),
            (&[0, 0x80, 0], 16, 2),
            (&[2, 0], 10, 2),
        ] {
            let mpi = Mpi::new(bytes);
            assert_eq!((mpi.bits, mpi.bytes.len()), (bits, len), "{bytes:?}");
        }
    }

    #[test]
    fn the_bits_by_chance_grow_with_the_modulus() {
        assert_eq!(chance_bits(1024), 262);
        assert_eq!(chance_bits(5120), 672);
        assert_eq!(chance_bits(8192), 1836);
    }
}
