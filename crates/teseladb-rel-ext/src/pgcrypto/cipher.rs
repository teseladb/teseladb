//! The ciphers by their names, their modes and their padding. Translated from contrib/pgcrypto/openssl.c and
//! contrib/pgcrypto/px.c of the reference (see NOTICE).

use teseladb_crypto::aes::Aes;
use teseladb_crypto::des::TripleDes;

use super::blowfish::Blowfish;
use super::cast5::{self, Cast5};
use super::error::{Px, PxResult};

/// A cipher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Blowfish,
    Des,
    TripleDes,
    Cast5,
    Aes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Ecb,
    Cbc,
    Cfb,
}

impl Kind {
    /// The bytes of the longest key.
    fn key(self) -> usize {
        match self {
            Kind::Blowfish => 56,
            Kind::Des => 8,
            Kind::TripleDes => 24,
            Kind::Cast5 => cast5::KEY,
            Kind::Aes => 32,
        }
    }
}

/// A cipher with its key.
pub(super) enum Keyed {
    Blowfish(Blowfish),
    Des(Box<TripleDes>),
    Cast5(Cast5),
    Aes(Box<Aes>),
}

/// The bytes cut or followed by zeros up to a size.
fn padded(bytes: &[u8], size: usize) -> Vec<u8> {
    let mut whole = bytes[..bytes.len().min(size)].to_vec();
    whole.resize(size, 0);
    whole
}

/// Changes the two halves of a block.
fn halves(block: &mut [u8], change: impl FnOnce(u32, u32) -> (u32, u32)) {
    if let [l, r] = block.as_chunks_mut::<4>().0 {
        let (a, b) = change(u32::from_be_bytes(*l), u32::from_be_bytes(*r));
        (*l, *r) = (a.to_be_bytes(), b.to_be_bytes());
    }
}

impl Keyed {
    pub(super) fn new(kind: Kind, key: &[u8]) -> PxResult<Keyed> {
        let fits = key.len() <= kind.key();
        Ok(match kind {
            // The library of the reference takes no key as one of zeros.
            Kind::Blowfish if fits => {
                Keyed::Blowfish(Blowfish::new(if key.is_empty() { &[0] } else { key }))
            }
            Kind::Cast5 if fits => Keyed::Cast5(Cast5::new(key)),
            Kind::Blowfish | Kind::Cast5 => return Err(Px::CipherInit),
            Kind::Des | Kind::TripleDes => {
                let cipher = TripleDes::new(&padded(key, kind.key()));
                Keyed::Des(Box::new(cipher.map_err(|_| Px::CipherInit)?))
            }
            Kind::Aes => {
                let size = [16, 24, 32].into_iter().find(|size| key.len() <= *size);
                let key = padded(key, size.ok_or(Px::KeyTooBig)?);
                Keyed::Aes(Box::new(Aes::new(&key).map_err(|_| Px::CipherInit)?))
            }
        })
    }

    pub(super) fn block(&self) -> usize {
        if matches!(self, Keyed::Aes(_)) { 16 } else { 8 }
    }

    /// Encrypts a block.
    pub(super) fn encrypt(&self, block: &mut [u8]) {
        match self {
            Keyed::Blowfish(cipher) => halves(block, |l, r| cipher.encrypt(l, r)),
            Keyed::Cast5(cipher) => halves(block, |l, r| cipher.encrypt(l, r)),
            Keyed::Des(cipher) => {
                block.as_chunks_mut().0.iter_mut().for_each(|b| cipher.encrypt_block(b));
            }
            Keyed::Aes(cipher) => {
                block.as_chunks_mut().0.iter_mut().for_each(|b| cipher.encrypt_block(b));
            }
        }
    }

    fn decrypt(&self, block: &mut [u8]) {
        match self {
            Keyed::Blowfish(cipher) => halves(block, |l, r| cipher.decrypt(l, r)),
            Keyed::Cast5(cipher) => halves(block, |l, r| cipher.decrypt(l, r)),
            Keyed::Des(cipher) => {
                block.as_chunks_mut().0.iter_mut().for_each(|b| cipher.decrypt_block(b));
            }
            Keyed::Aes(cipher) => {
                block.as_chunks_mut().0.iter_mut().for_each(|b| cipher.decrypt_block(b));
            }
        }
    }
}

/// The names of the ciphers, each with the ends that say its mode.
const CIPHERS: &[(&str, Kind, &[(&str, Mode)])] = &[
    ("bf", Kind::Blowfish, ALL),
    ("blowfish", Kind::Blowfish, ALL),
    ("des", Kind::Des, BLOCKS),
    ("3des", Kind::TripleDes, BLOCKS),
    // This one has to say its mode.
    ("des3", Kind::TripleDes, &[("-cbc", Mode::Cbc), ("-ecb", Mode::Ecb)]),
    ("cast5", Kind::Cast5, BLOCKS),
    ("aes", Kind::Aes, ALL),
    ("rijndael", Kind::Aes, ALL),
];

const BLOCKS: &[(&str, Mode)] = &[("", Mode::Cbc), ("-cbc", Mode::Cbc), ("-ecb", Mode::Ecb)];
const ALL: &[(&str, Mode)] =
    &[("", Mode::Cbc), ("-cbc", Mode::Cbc), ("-ecb", Mode::Ecb), ("-cfb", Mode::Cfb)];

fn find(name: &str) -> Option<(Kind, Mode)> {
    CIPHERS.iter().find_map(|(cipher, kind, modes)| {
        let end = name.strip_prefix(cipher)?;
        modes.iter().find(|(mode, _)| *mode == end).map(|(_, mode)| (*kind, *mode))
    })
}

/// A cipher with its mode and whether it fills the last block.
#[derive(Clone, Copy, Debug)]
pub(super) struct Combo {
    kind: Kind,
    mode: Mode,
    fill: bool,
}

impl Combo {
    /// Reads `cipher[-mode][/pad:pkcs|none]`, in lower case.
    pub(super) fn find(name: &str) -> PxResult<Combo> {
        let mut parts = name.split('/');
        let cipher = parts.next().unwrap_or_default();
        let mut pad = None;
        for option in parts.filter(|p| !p.is_empty()) {
            match option.split_once(':') {
                Some(("pad", value)) => pad = Some(value),
                Some(_) => return Err(Px::BadOption),
                None => return Err(Px::BadFormat),
            }
        }
        let (kind, mode) = find(cipher).ok_or(Px::NoCipher)?;
        let fill = match pad {
            None | Some("pkcs") => true,
            Some("none") => false,
            Some(_) => return Err(Px::NoCipher),
        };
        Ok(Combo { kind, mode, fill })
    }

    /// The cipher with a key, cut if it is long, and what the first block is mixed with.
    fn start(self, key: &[u8], iv: &[u8]) -> PxResult<(Keyed, Vec<u8>)> {
        let cipher = Keyed::new(self.kind, &key[..key.len().min(self.kind.key())])?;
        let iv = padded(iv, cipher.block());
        Ok((cipher, iv))
    }

    pub(super) fn encrypt(self, key: &[u8], iv: &[u8], data: &[u8]) -> PxResult<Vec<u8>> {
        let (cipher, mut last) = self.start(key, iv)?;
        let size = cipher.block();
        let mut out = data.to_vec();
        if self.mode == Mode::Cfb {
            for block in out.chunks_mut(size) {
                cipher.encrypt(&mut last);
                block.iter_mut().zip(&last).for_each(|(byte, mask)| *byte ^= mask);
                last[..block.len()].copy_from_slice(block);
            }
            return Ok(out);
        }
        if self.fill {
            let missing = size - out.len() % size;
            out.resize(out.len() + missing, missing as u8);
        } else if !out.len().is_multiple_of(size) {
            return Err(Px::EncryptFailed);
        }
        for block in out.chunks_exact_mut(size) {
            if self.mode == Mode::Cbc {
                block.iter_mut().zip(&last).for_each(|(byte, mask)| *byte ^= mask);
            }
            cipher.encrypt(block);
            last.copy_from_slice(block);
        }
        Ok(out)
    }

    pub(super) fn decrypt(self, key: &[u8], iv: &[u8], data: &[u8]) -> PxResult<Vec<u8>> {
        let (cipher, mut last) = self.start(key, iv)?;
        let size = cipher.block();
        let mut out = data.to_vec();
        if self.mode == Mode::Cfb {
            for (block, read) in out.chunks_mut(size).zip(data.chunks(size)) {
                cipher.encrypt(&mut last);
                block.iter_mut().zip(&last).for_each(|(byte, mask)| *byte ^= mask);
                last[..read.len()].copy_from_slice(read);
            }
            return Ok(out);
        }
        if !out.len().is_multiple_of(size) {
            return Err(Px::DecryptFailed);
        }
        for (block, read) in out.chunks_exact_mut(size).zip(data.chunks_exact(size)) {
            cipher.decrypt(block);
            if self.mode == Mode::Cbc {
                block.iter_mut().zip(&last).for_each(|(byte, mask)| *byte ^= mask);
                last.copy_from_slice(read);
            }
        }
        if self.fill {
            let filled = out.last().map_or(0, |b| usize::from(*b));
            let body = out.len().wrapping_sub(filled);
            let right = (1..=size).contains(&filled)
                && out[body..].iter().all(|b| usize::from(*b) == filled);
            if !right {
                return Err(Px::DecryptFailed);
            }
            out.truncate(body);
        }
        Ok(out)
    }
}
