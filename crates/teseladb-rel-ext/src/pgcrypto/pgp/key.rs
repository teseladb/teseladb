//! Public and secret keys, and the keys of messages that they encrypt. Translated from contrib/pgcrypto/pgp-pubkey.c,
//! contrib/pgcrypto/pgp-pubenc.c and contrib/pgcrypto/pgp-pubdec.c of the reference (see NOTICE).

use super::super::digest::Algorithm;
use super::super::error::{Px, PxResult};
use super::cfb::Cfb;
use super::encrypt::packet_in_pieces;
use super::mpi::{Mpi, elgamal_decrypt, elgamal_encrypt, power};
use super::pull::{
    Bytes, Decrypt, Packet, Pull, expect_end, read_byte, read_exact, read_header, skip,
};
use super::s2k::S2k;
use super::{Context, MAX_KEY, SessionKey, cipher, tag};

const RSA: u8 = 1;
const RSA_ENCRYPT: u8 = 2;
const RSA_SIGN: u8 = 3;
const ELGAMAL: u8 = 16;
const DSA: u8 = 17;

/// A key. Its numbers go in the order of the packets: `n`, `e` and `d`, `p`, `q`, `u` for RSA; `p`, `g`, `y` and `x` for
/// `ElGamal`; `p`, `q`, `g`, `y` and `x` for DSA.
pub(super) struct Key {
    algorithm: u8,
    public: Vec<Mpi>,
    secret: Vec<Mpi>,
    /// The name of the key in the messages for it.
    pub(super) id: Vec<u8>,
}

fn write_all(numbers: &[Mpi]) -> Vec<u8> {
    let mut out = Vec::new();
    numbers.iter().for_each(|number| number.write(&mut out));
    out
}

fn read_all(ctx: &mut Context, src: &mut dyn Pull, count: usize) -> PxResult<Vec<Mpi>> {
    (0..count).map(|_| Mpi::read(ctx, src)).collect()
}

fn sum(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |sum: u16, b| sum.wrapping_add(u16::from(*b)))
}

impl Key {
    /// Whether it is for messages, and not only for signing.
    pub(super) fn encrypts(&self) -> bool {
        matches!(self.algorithm, RSA | RSA_ENCRYPT | ELGAMAL)
    }

    /// Reads the public part of a key.
    pub(super) fn read_public(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<Key> {
        const VERSION: u8 = 4;
        if read_byte(ctx, src)? != VERSION {
            return Err(Px::NotVersion4);
        }
        let time = read_exact(ctx, src, 4)?;
        let algorithm = read_byte(ctx, src)?;
        let count = match algorithm {
            RSA | RSA_ENCRYPT | RSA_SIGN => 2,
            ELGAMAL => 3,
            DSA => 4,
            _ => {
                ctx.note(format!("unknown public algo: {algorithm}"));
                return Err(Px::UnknownPublicAlgorithm);
            }
        };
        let public = read_all(ctx, src, count)?;
        let mut body = vec![VERSION];
        body.extend(time);
        body.push(algorithm);
        body.extend(write_all(&public));
        let head = [&[0x99], &(body.len() as u16).to_be_bytes()[..]].concat();
        let digest = Algorithm::Sha1.digest_parts(&[&head, &body]);
        Ok(Key { algorithm, public, secret: Vec::new(), id: digest.as_ref()[12..].to_vec() })
    }

    /// Reads a key with its secret part, which may be encrypted by a password.
    fn read_secret(
        ctx: &mut Context,
        src: &mut dyn Pull,
        password: Option<&[u8]>,
    ) -> PxResult<Key> {
        const CLEAR: u8 = 0;
        const DIGESTED: u8 = 254;
        const SUMMED: u8 = 255;
        let mut key = Key::read_public(ctx, src)?;
        let hiding = read_byte(ctx, src)?;
        match hiding {
            CLEAR => key.read_numbers(ctx, src, false)?,
            DIGESTED | SUMMED => {
                let password = password.ok_or(Px::NeedPassword)?;
                let code = i32::from(read_byte(ctx, src)?);
                let made = S2k::read(ctx, src)?.key(code, password)?;
                let block = cipher(code).ok_or(Px::UnsupportedCipher)?.block;
                let iv = read_exact(ctx, src, block)?;
                let cfb = Cfb::new(&made, false, Some(iv))?;
                key.read_numbers(ctx, &mut Decrypt { src, cfb }, hiding == DIGESTED)?;
            }
            _ => {
                ctx.note("unknown hide type");
                return Err(Px::CorruptKey);
            }
        }
        Ok(key)
    }

    /// Reads the secret numbers and what checks them.
    fn read_numbers(
        &mut self,
        ctx: &mut Context,
        src: &mut dyn Pull,
        digested: bool,
    ) -> PxResult<()> {
        let count = if matches!(self.algorithm, RSA | RSA_ENCRYPT | RSA_SIGN) { 4 } else { 1 };
        self.secret = read_all(ctx, src, count)?;
        let written = write_all(&self.secret);
        let (right, wrong) = if digested {
            let got = read_exact(ctx, src, 20)?;
            (got == Algorithm::Sha1.digest(&written).as_ref(), "key sha1 check failed")
        } else {
            let got = read_exact(ctx, src, 2)?;
            (got == sum(&written).to_be_bytes(), "key cksum check failed")
        };
        if !right {
            ctx.note(wrong);
            return Err(Px::CorruptKey);
        }
        expect_end(ctx, src)
    }

    /// Finds the key for messages in a ring of one key: its secret part if it is to decrypt.
    pub(super) fn find(
        ctx: &mut Context,
        ring: &[u8],
        secret: bool,
        password: Option<&[u8]>,
    ) -> PxResult<Key> {
        let mut src = Bytes(ring);
        let (mut found, mut main) = (None, false);
        while let Some(header) = read_header(ctx, &mut src, false)? {
            let mut packet = Packet { src: &mut src, extent: header.extent };
            let key = match header.tag {
                tag::PUBLIC_KEY | tag::SECRET_KEY if main => return Err(Px::MultipleKeys),
                tag::PUBLIC_KEY | tag::SECRET_KEY => {
                    // The main key is for signing.
                    main = true;
                    skip(ctx, &mut packet)?;
                    continue;
                }
                tag::PUBLIC_SUBKEY if secret => return Err(Px::ExpectSecretKey),
                tag::PUBLIC_SUBKEY => Key::read_public(ctx, &mut packet)?,
                tag::SECRET_SUBKEY if !secret => return Err(Px::ExpectPublicKey),
                tag::SECRET_SUBKEY => Key::read_secret(ctx, &mut packet, password)?,
                tag::SIGNATURE
                | tag::MARKER
                | tag::TRUST
                | tag::USER_ID
                | tag::USER_ATTRIBUTE
                | tag::PRIVATE_61 => {
                    skip(ctx, &mut packet)?;
                    continue;
                }
                tag => {
                    ctx.note(format!("unknown/unexpected packet: {tag}"));
                    return Err(Px::UnexpectedPacket);
                }
            };
            if key.encrypts() && found.replace(key).is_some() {
                return Err(Px::MultipleSubkeys);
            }
        }
        found.ok_or(Px::NoUsableKey)
    }

    /// The packet with the key of a message for the holder of this one.
    pub(super) fn write_session_key(&self, ctx: &mut Context) -> PxResult<Vec<u8>> {
        let mut out = vec![3];
        out.extend(&self.id);
        out.push(self.algorithm);
        let message = pad(ctx, self.public[0].bytes.len())?;
        if let [n, e] = &self.public[..] {
            power(ctx, &message, e, n)?.write(&mut out);
        } else if let [p, g, y] = &self.public[..] {
            out.extend(write_all(&elgamal_encrypt(ctx, [p, g, y], &message)?));
        }
        Ok(packet_in_pieces(tag::PUBLIC_SESSION_KEY, &out))
    }

    /// Reads the key of a message, from after the name of this one.
    pub(super) fn read_session_key(
        &self,
        ctx: &mut Context,
        src: &mut dyn Pull,
    ) -> PxResult<SessionKey> {
        let message = match (read_byte(ctx, src)?, &self.public[..], &self.secret[..]) {
            (ELGAMAL, [p, _, _], [x]) => {
                let numbers = read_all(ctx, src, 2)?;
                elgamal_decrypt(ctx, (p, x), [&numbers[0], &numbers[1]])?
            }
            (RSA | RSA_ENCRYPT, [n, _], [d, ..]) => {
                let number = Mpi::read(ctx, src)?;
                power(ctx, &number, d, n)?
            }
            (ELGAMAL | RSA | RSA_ENCRYPT, ..) => return Err(Px::WrongKey),
            _ => return Err(Px::UnknownPublicAlgorithm),
        };
        let key = unpad(ctx, &message.bytes)?;
        expect_end(ctx, src)?;
        Ok(key)
    }
}

/// The number of the key of a message: a two, bytes by chance that are not zero, a zero, the cipher, the key and its sum.
/// It has a byte less than the modulus.
fn pad(ctx: &Context, size: usize) -> PxResult<Mpi> {
    let key = &ctx.session_key.bytes;
    let chance = size.checked_sub(key.len() + 6).filter(|n| *n >= 8).ok_or(Px::Bug)?;
    let mut out = vec![2];
    while out.len() <= chance {
        let more = ctx.random(chance + 1 - out.len());
        out.extend(more.iter().filter(|b| **b != 0));
    }
    out.extend([0, ctx.session_key.cipher as u8]);
    out.extend(key);
    out.extend(sum(key).to_be_bytes());
    Ok(Mpi::new(&out))
}

/// The key of a message from its number.
fn unpad(ctx: &mut Context, bytes: &[u8]) -> PxResult<SessionKey> {
    let chance = bytes.get(1..).and_then(|rest| rest.iter().position(|b| *b == 0));
    let Some(chance) = chance.filter(|n| *n >= 8 && bytes[0] == 2) else {
        ctx.note("check_eme_pkcs1_v15 failed");
        return Err(Px::WrongKey);
    };
    let [cipher, rest @ ..] = &bytes[chance + 2..] else { return Err(Px::WrongKey) };
    let Some((key, got)) = rest.split_last_chunk::<2>() else { return Err(Px::WrongKey) };
    if sum(key).to_be_bytes() != *got {
        ctx.note("pubenc cksum failed");
        return Err(Px::WrongKey);
    }
    if key.len() > MAX_KEY {
        ctx.note(format!("incorrect session key length={}", key.len()));
        return Err(Px::SessionKeyTooBig);
    }
    Ok(SessionKey { cipher: i32::from(*cipher), bytes: key.to_vec() })
}
