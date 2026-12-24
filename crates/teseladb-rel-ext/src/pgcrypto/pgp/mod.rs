//! Messages of `OpenPGP`. Translated from contrib/pgcrypto/pgp.c of the reference (see NOTICE).

pub(super) mod armor;
mod cfb;
mod decrypt;
mod encrypt;
pub(super) mod info;
mod key;
mod mpi;
mod options;
mod pull;
mod s2k;
pub(super) mod sql;

use std::rc::Rc;

use teseladb_rel_core::services::Env;

use super::cipher::Kind;
use super::digest::Algorithm;
use super::error::{Px, PxResult};
use key::Key;
use s2k::S2k;

/// The bytes of the longest key of a cipher.
const MAX_KEY: usize = 32;

/// The kinds of packets.
mod tag {
    pub(super) const PUBLIC_SESSION_KEY: u8 = 1;
    pub(super) const SIGNATURE: u8 = 2;
    pub(super) const SESSION_KEY: u8 = 3;
    pub(super) const SECRET_KEY: u8 = 5;
    pub(super) const PUBLIC_KEY: u8 = 6;
    pub(super) const SECRET_SUBKEY: u8 = 7;
    pub(super) const COMPRESSED: u8 = 8;
    pub(super) const ENCRYPTED: u8 = 9;
    pub(super) const MARKER: u8 = 10;
    pub(super) const LITERAL: u8 = 11;
    pub(super) const TRUST: u8 = 12;
    pub(super) const USER_ID: u8 = 13;
    pub(super) const PUBLIC_SUBKEY: u8 = 14;
    pub(super) const USER_ATTRIBUTE: u8 = 17;
    pub(super) const ENCRYPTED_CHECKED: u8 = 18;
    pub(super) const CHECK: u8 = 19;
    /// Some secret rings have it.
    pub(super) const PRIVATE_61: u8 = 61;
}

/// The ways of compressing.
mod compression {
    pub(super) const NONE: i32 = 0;
    pub(super) const ZIP: i32 = 1;
    pub(super) const ZLIB: i32 = 2;
    pub(super) const BZIP2: i32 = 3;
}

/// The first bytes of the packet with the check of the others, which goes at the end.
const CHECK_HEADER: [u8; 2] = [0xc0 | tag::CHECK, 20];

/// A cipher of the format.
struct Cipher {
    names: &'static [&'static str],
    code: i32,
    /// None for the one that has a code and that the library cannot do.
    kind: Option<Kind>,
    key: usize,
    block: usize,
}

const AES_128: i32 = 7;

const CIPHERS: &[Cipher] = &[
    Cipher { names: &["3des"], code: 2, kind: Some(Kind::TripleDes), key: 24, block: 8 },
    Cipher { names: &["cast5"], code: 3, kind: Some(Kind::Cast5), key: 16, block: 8 },
    Cipher { names: &["bf", "blowfish"], code: 4, kind: Some(Kind::Blowfish), key: 16, block: 8 },
    Cipher { names: &["aes", "aes128"], code: AES_128, kind: Some(Kind::Aes), key: 16, block: 16 },
    Cipher { names: &["aes192"], code: 8, kind: Some(Kind::Aes), key: 24, block: 16 },
    Cipher { names: &["aes256"], code: 9, kind: Some(Kind::Aes), key: 32, block: 16 },
    Cipher { names: &["twofish"], code: 10, kind: None, key: 32, block: 16 },
];

const SHA1: i32 = 2;

const DIGESTS: &[(&str, i32, Algorithm)] = &[
    ("md5", 1, Algorithm::Md5),
    ("sha1", SHA1, Algorithm::Sha1),
    ("sha-1", SHA1, Algorithm::Sha1),
    ("ripemd160", 3, Algorithm::Ripemd160),
    ("sha256", 8, Algorithm::Sha256),
    ("sha384", 9, Algorithm::Sha384),
    ("sha512", 10, Algorithm::Sha512),
];

fn cipher(code: i32) -> Option<&'static Cipher> {
    CIPHERS.iter().find(|cipher| cipher.code == code)
}

fn cipher_code(name: &str) -> PxResult<i32> {
    let has = |cipher: &&Cipher| cipher.names.iter().any(|n| n.eq_ignore_ascii_case(name));
    CIPHERS.iter().find(has).map(|cipher| cipher.code).ok_or(Px::UnsupportedCipher)
}

fn digest_code(name: &str) -> PxResult<i32> {
    let found = DIGESTS.iter().find(|(n, ..)| n.eq_ignore_ascii_case(name));
    found.map(|(_, code, _)| *code).ok_or(Px::UnsupportedHash)
}

fn digest(code: i32) -> PxResult<Algorithm> {
    let found = DIGESTS.iter().find(|(_, c, _)| *c == code);
    found.map(|(.., algorithm)| *algorithm).ok_or(Px::CorruptData)
}

/// A key as it is used: the code of its cipher and its bytes.
#[derive(Clone, Default)]
struct SessionKey {
    cipher: i32,
    bytes: Vec<u8>,
}

/// What a message is written with, or what is seen in one that is read.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each one is an option of the functions, or something seen that is reported at the end"
)]
struct Context {
    env: Rc<dyn Env>,
    s2k: S2k,
    s2k_mode: i32,
    /// None is a number chosen by chance.
    s2k_count: Option<i32>,
    s2k_digest: i32,
    /// None is that of the message.
    s2k_cipher: Option<i32>,
    cipher: i32,
    compression: i32,
    compression_level: i32,
    without_check: bool,
    own_session_key: bool,
    text: bool,
    convert_ends: bool,
    unicode: bool,

    corrupt_prefix: bool,
    unsupported_compression: bool,
    unexpected_binary: bool,

    key: Option<Key>,
    password: Vec<u8>,
    session_key: SessionKey,
    /// What went wrong step by step, if it is wanted.
    notes: Option<Vec<String>>,
}

impl Context {
    fn new(env: Rc<dyn Env>) -> Context {
        Context {
            env,
            s2k: S2k::default(),
            s2k_mode: s2k::ITERATED,
            s2k_count: None,
            s2k_digest: SHA1,
            s2k_cipher: None,
            cipher: AES_128,
            compression: compression::NONE,
            compression_level: 6,
            without_check: false,
            own_session_key: false,
            text: false,
            convert_ends: false,
            unicode: false,
            corrupt_prefix: false,
            unsupported_compression: false,
            unexpected_binary: false,
            key: None,
            password: Vec::new(),
            session_key: SessionKey::default(),
            notes: None,
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        if let Some(notes) = &mut self.notes {
            notes.push(text.into());
        }
    }

    /// Notes what is wrong with the data and gives the error of any data that is wrong.
    fn corrupt(&mut self, text: impl Into<String>) -> Px {
        self.note(text);
        Px::CorruptData
    }

    fn random(&self, size: usize) -> Vec<u8> {
        super::random_bytes(&*self.env, size)
    }
}
