//! The digests by their names, and the codes of authentication over them. Translated from contrib/pgcrypto/openssl.c and
//! contrib/pgcrypto/px-hmac.c of the reference (see NOTICE).

use teseladb_crypto::blake::{blake2b512, blake2s256};
use teseladb_crypto::ripemd160::ripemd160;
use teseladb_crypto::sha3::sha3;
use teseladb_crypto::sha224::Sha224;
use teseladb_crypto::sha512::{Sha384, Sha512, sha512_224, sha512_256};
use teseladb_crypto::sm3::sm3;
use teseladb_crypto::{Digest, Md5, Output, Sha1, Sha256, md5, sha1};

use super::error::{Px, PxResult};

/// A digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Algorithm {
    Md5,
    Md5Sha1,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    Sha512To224,
    Sha512To256,
    Sha3To224,
    Sha3To256,
    Sha3To384,
    Sha3To512,
    Ripemd160,
    Blake2b512,
    Blake2s256,
    Sm3,
}

/// The names of each one, which the library of the reference takes from its objects and from its providers.
const NAMES: &[(Algorithm, &str)] = &[
    (Algorithm::Md5, "md5 rsa-md5 md5withrsaencryption ssl3-md5 1.2.840.113549.2.5"),
    (Algorithm::Md5Sha1, "md5-sha1"),
    (
        Algorithm::Sha1,
        "sha1 sha-1 rsa-sha1 rsa-sha1-2 sha1withrsaencryption ssl3-sha1 1.3.14.3.2.26",
    ),
    (
        Algorithm::Sha224,
        "sha224 sha-224 sha2-224 rsa-sha224 sha224withrsaencryption 2.16.840.1.101.3.4.2.4",
    ),
    (
        Algorithm::Sha256,
        "sha256 sha-256 sha2-256 rsa-sha256 sha256withrsaencryption 2.16.840.1.101.3.4.2.1",
    ),
    (
        Algorithm::Sha384,
        "sha384 sha-384 sha2-384 rsa-sha384 sha384withrsaencryption 2.16.840.1.101.3.4.2.2",
    ),
    (
        Algorithm::Sha512,
        "sha512 sha-512 sha2-512 rsa-sha512 sha512withrsaencryption 2.16.840.1.101.3.4.2.3",
    ),
    (
        Algorithm::Sha512To224,
        "sha512-224 sha-512/224 sha2-512/224 rsa-sha512/224 sha512-224withrsaencryption 2.16.840.1.101.3.4.2.5",
    ),
    (
        Algorithm::Sha512To256,
        "sha512-256 sha-512/256 sha2-512/256 rsa-sha512/256 sha512-256withrsaencryption 2.16.840.1.101.3.4.2.6",
    ),
    (
        Algorithm::Sha3To224,
        "sha3-224 rsa-sha3-224 id-rsassa-pkcs1-v1_5-with-sha3-224 2.16.840.1.101.3.4.2.7",
    ),
    (
        Algorithm::Sha3To256,
        "sha3-256 rsa-sha3-256 id-rsassa-pkcs1-v1_5-with-sha3-256 2.16.840.1.101.3.4.2.8",
    ),
    (
        Algorithm::Sha3To384,
        "sha3-384 rsa-sha3-384 id-rsassa-pkcs1-v1_5-with-sha3-384 2.16.840.1.101.3.4.2.9",
    ),
    (
        Algorithm::Sha3To512,
        "sha3-512 rsa-sha3-512 id-rsassa-pkcs1-v1_5-with-sha3-512 2.16.840.1.101.3.4.2.10",
    ),
    (
        Algorithm::Ripemd160,
        "ripemd160 ripemd-160 ripemd rmd160 rsa-ripemd160 ripemd160withrsa 1.3.36.3.2.1",
    ),
    (Algorithm::Blake2b512, "blake2b512 blake2b-512 1.3.6.1.4.1.1722.12.2.1.16"),
    (Algorithm::Blake2s256, "blake2s256 blake2s-256 1.3.6.1.4.1.1722.12.2.2.8"),
    (Algorithm::Sm3, "sm3 rsa-sm3 sm3withrsaencryption 1.2.156.10197.1.401"),
];

/// Those that the library knows and does not offer unless it is told to.
const LEGACY: &str = "md4 rsa-md4 md4withrsaencryption mdc2 rsa-mdc2 mdc2withrsa whirlpool";

/// Those whose digest has no size of its own.
const EXTENDABLE: &str =
    "shake128 shake-128 2.16.840.1.101.3.4.2.11 shake256 shake-256 2.16.840.1.101.3.4.2.12";

impl Algorithm {
    /// The digest of a name in lower case.
    pub(super) fn find(name: &str) -> PxResult<Algorithm> {
        let among = |names: &str| names.split(' ').any(|n| n == name);
        if let Some((algorithm, _)) = NAMES.iter().find(|(_, names)| among(names)) {
            return Ok(*algorithm);
        }
        Err(if among(LEGACY) {
            Px::CipherInit
        } else if among(EXTENDABLE) {
            Px::NoSize
        } else {
            Px::NoHash
        })
    }

    /// The bytes of a block.
    fn block(self) -> usize {
        match self {
            Algorithm::Sha384
            | Algorithm::Sha512
            | Algorithm::Sha512To224
            | Algorithm::Sha512To256
            | Algorithm::Blake2b512 => 128,
            Algorithm::Sha3To224 => 144,
            Algorithm::Sha3To256 => 136,
            Algorithm::Sha3To384 => 104,
            Algorithm::Sha3To512 => 72,
            _ => 64,
        }
    }

    /// The digest of some data.
    pub(super) fn digest(self, data: &[u8]) -> Output {
        self.digest_parts(&[data])
    }

    /// The digest of several pieces of data, one after another.
    pub(super) fn digest_parts(self, parts: &[&[u8]]) -> Output {
        let mut md = Md::new(self);
        parts.iter().for_each(|part| md.update(part));
        md.finish()
    }

    /// The code of authentication of some data by a key.
    pub(super) fn hmac(self, key: &[u8], data: &[u8]) -> Output {
        let mut pad = vec![0; self.block()];
        if key.len() > pad.len() {
            let short = self.digest(key);
            pad[..short.as_ref().len()].copy_from_slice(short.as_ref());
        } else {
            pad[..key.len()].copy_from_slice(key);
        }
        let masked = |mask: u8| pad.iter().map(|b| b ^ mask).collect::<Vec<u8>>();
        let inner = self.digest_parts(&[&masked(0x36), data]);
        self.digest_parts(&[&masked(0x5c), inner.as_ref()])
    }
}

/// A digest being worked out.
#[derive(Clone)]
pub(super) enum Md {
    Md5(Md5),
    Sha1(Sha1),
    Sha224(Sha224),
    Sha256(Sha256),
    Sha384(Sha384),
    Sha512(Sha512),
    /// The others keep their data until the end.
    Whole(Algorithm, Vec<u8>),
}

impl Md {
    pub(super) fn new(algorithm: Algorithm) -> Md {
        match algorithm {
            Algorithm::Md5 => Md::Md5(Md5::new()),
            Algorithm::Sha1 => Md::Sha1(Sha1::new()),
            Algorithm::Sha224 => Md::Sha224(Sha224::new()),
            Algorithm::Sha256 => Md::Sha256(Sha256::new()),
            Algorithm::Sha384 => Md::Sha384(Sha384::new()),
            Algorithm::Sha512 => Md::Sha512(Sha512::new()),
            other => Md::Whole(other, Vec::new()),
        }
    }

    pub(super) fn update(&mut self, data: &[u8]) {
        match self {
            Md::Md5(md) => md.update(data),
            Md::Sha1(md) => md.update(data),
            Md::Sha224(md) => md.update(data),
            Md::Sha256(md) => md.update(data),
            Md::Sha384(md) => md.update(data),
            Md::Sha512(md) => md.update(data),
            Md::Whole(_, whole) => whole.extend_from_slice(data),
        }
    }

    pub(super) fn finish(self) -> Output {
        match self {
            Md::Md5(md) => Output::from_slice(&md.finalize()),
            Md::Sha1(md) => md.finish(),
            Md::Sha224(md) => md.finish(),
            Md::Sha256(md) => md.finish(),
            Md::Sha384(md) => md.finish(),
            Md::Sha512(md) => md.finish(),
            Md::Whole(algorithm, data) => whole(algorithm, &data),
        }
    }
}

/// The digests that are worked out at once.
fn whole(algorithm: Algorithm, data: &[u8]) -> Output {
    match algorithm {
        Algorithm::Md5Sha1 => Output::from_slice(&[&md5(data)[..], &sha1(data)[..]].concat()),
        Algorithm::Sha512To224 => Output::from_slice(&sha512_224(data)),
        Algorithm::Sha512To256 => Output::from_slice(&sha512_256(data)),
        Algorithm::Sha3To224 => Output::from_slice(&sha3::<28>(data)),
        Algorithm::Sha3To256 => Output::from_slice(&sha3::<32>(data)),
        Algorithm::Sha3To384 => Output::from_slice(&sha3::<48>(data)),
        Algorithm::Sha3To512 => Output::from_slice(&sha3::<64>(data)),
        Algorithm::Ripemd160 => Output::from_slice(&ripemd160(data)),
        Algorithm::Blake2b512 => Output::from_slice(&blake2b512(data)),
        Algorithm::Blake2s256 => Output::from_slice(&blake2s256(data)),
        Algorithm::Sm3 => Output::from_slice(&sm3(data)),
        by_parts => {
            let mut md = Md::new(by_parts);
            md.update(data);
            md.finish()
        }
    }
}
