//! The mode of the ciphers. Translated from contrib/pgcrypto/pgp-cfb.c of the reference (see NOTICE).

use super::super::cipher::Keyed;
use super::super::error::{Px, PxResult};
use super::{SessionKey, cipher};

pub(super) struct Cfb {
    cipher: Keyed,
    /// Whether it starts again after the first bytes, as the packets without a check do.
    restart: bool,
    /// How many bytes of the block are done.
    done: usize,
    /// The number of the block, up to one past those that matter.
    block: usize,
    /// What the next block is masked with, before it is encrypted.
    last: Vec<u8>,
    mask: Vec<u8>,
    encrypted: Vec<u8>,
}

/// The bytes that repeat the end of the first block, which are a block of their own when the mode starts again.
const REPEATED: usize = 2;

impl Cfb {
    pub(super) fn new(key: &SessionKey, restart: bool, iv: Option<Vec<u8>>) -> PxResult<Cfb> {
        let kind = cipher(key.cipher).ok_or(Px::CorruptData)?.kind.ok_or(Px::UnsupportedCipher)?;
        let cipher = Keyed::new(kind, &key.bytes)?;
        let zero = vec![0; cipher.block()];
        let last = iv.unwrap_or_else(|| zero.clone());
        let (mask, encrypted) = (zero.clone(), zero);
        Ok(Cfb { cipher, restart, done: 0, block: 0, last, mask, encrypted })
    }

    fn step(&mut self, byte: u8, encrypting: bool) -> u8 {
        if self.done == 0 {
            self.mask.copy_from_slice(&self.last);
            self.cipher.encrypt(&mut self.mask);
            self.block = (self.block + 1).min(REPEATED + 1);
        }
        let out = byte ^ self.mask[self.done];
        self.encrypted[self.done] = if encrypting { out } else { byte };
        self.done += 1;
        if self.restart && self.block == 2 && self.done == REPEATED {
            self.last.copy_from_slice(&self.encrypted);
            self.last.rotate_left(REPEATED);
            self.done = 0;
        } else if self.done == self.last.len() {
            self.last.copy_from_slice(&self.encrypted);
            self.done = 0;
        }
        out
    }

    pub(super) fn encrypt(&mut self, data: &[u8]) -> Vec<u8> {
        data.iter().map(|b| self.step(*b, true)).collect()
    }

    pub(super) fn decrypt(&mut self, data: &[u8]) -> Vec<u8> {
        data.iter().map(|b| self.step(*b, false)).collect()
    }
}
