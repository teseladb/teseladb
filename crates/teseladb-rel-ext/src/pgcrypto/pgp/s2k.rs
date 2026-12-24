//! Keys made from passwords. Translated from contrib/pgcrypto/pgp-s2k.c of the reference (see NOTICE).

use super::super::digest::Md;
use super::super::error::{Px, PxResult};
use super::pull::{Pull, read_byte, read_exact};
use super::{Context, SessionKey, cipher, digest};

pub(super) const SIMPLE: i32 = 0;
pub(super) const SALTED: i32 = 1;
pub(super) const ITERATED: i32 = 3;

const SALT: usize = 8;

/// How a key is made from a password.
#[derive(Clone, Default)]
pub(super) struct S2k {
    pub(super) mode: u8,
    pub(super) digest: u8,
    salt: Vec<u8>,
    /// The bytes that are digested, as the packets write them.
    count: u8,
}

/// The number of bytes that a count means.
fn decode_count(count: u8) -> u32 {
    (16 + u32::from(count & 15)) << (u32::from(count >> 4) + 6)
}

impl S2k {
    /// A way of making keys, with its salt.
    pub(super) fn choose(ctx: &Context) -> S2k {
        let (mode, digest) = (ctx.s2k_mode as u8, ctx.s2k_digest as u8);
        let salt = if ctx.s2k_mode == SIMPLE { Vec::new() } else { ctx.random(SALT) };
        let count = match ctx.s2k_count {
            _ if ctx.s2k_mode != ITERATED => 0,
            // Between 65536 and 262144, so that not all the messages have the same.
            None => 96 + (ctx.random(1)[0] & 0x1f),
            Some(least) => (0..=u8::MAX)
                .find(|count| i64::from(decode_count(*count)) >= i64::from(least))
                .unwrap_or(u8::MAX),
        };
        S2k { mode, digest, salt, count }
    }

    pub(super) fn read(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<S2k> {
        let (mode, digest) = (read_byte(ctx, src)?, read_byte(ctx, src)?);
        let (salt, count) = match i32::from(mode) {
            SIMPLE => (Vec::new(), 0),
            SALTED => (read_exact(ctx, src, SALT)?, 0),
            ITERATED => (read_exact(ctx, src, SALT)?, read_byte(ctx, src)?),
            _ => return Err(Px::BadS2kMode),
        };
        Ok(S2k { mode, digest, salt, count })
    }

    pub(super) fn write(&self) -> Vec<u8> {
        let mut out = vec![self.mode, self.digest];
        out.extend(&self.salt);
        if i32::from(self.mode) == ITERATED {
            out.push(self.count);
        }
        out
    }

    pub(super) fn bytes(&self) -> i32 {
        decode_count(self.count).cast_signed()
    }

    /// The key for a cipher.
    pub(super) fn key(&self, code: i32, password: &[u8]) -> PxResult<SessionKey> {
        let size = cipher(code).ok_or(Px::UnsupportedCipher)?.key;
        let algorithm = digest(i32::from(self.digest))?;
        let salted = [&self.salt, password].concat();
        let total = if i32::from(self.mode) == ITERATED {
            salted.len().max(decode_count(self.count) as usize)
        } else {
            salted.len()
        };
        let mut bytes = Vec::new();
        let mut zeros = Vec::new();
        while bytes.len() < size {
            // A digest is not enough for some keys: the next ones are of the same after some zeros.
            let mut md = Md::new(algorithm);
            md.update(&zeros);
            zeros.push(0);
            let mut left = total;
            while left > 0 {
                let some = left.min(salted.len());
                md.update(&salted[..some]);
                left -= some;
            }
            bytes.extend(md.finish().as_ref());
        }
        bytes.resize(size, 0);
        Ok(SessionKey { cipher: code, bytes })
    }
}
