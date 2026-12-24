//! Writing a message. Translated from contrib/pgcrypto/pgp-encrypt.c of the reference (see NOTICE).

use teseladb_deflate::{deflate, zlib};

use super::super::digest::Algorithm;
use super::super::error::{Px, PxResult};
use super::cfb::Cfb;
use super::s2k::S2k;
use super::{CHECK_HEADER, Context, SessionKey, cipher, compression, tag};

/// Seconds from 1970, from which the dates of the format count, to 2000, from which those of the values do.
const EPOCH: i64 = 946_684_800;
/// The bytes of each piece of a packet that is written in pieces, as a power of two.
const PIECE: u8 = 14;

fn write_length(out: &mut Vec<u8>, len: usize) {
    match len {
        0..=191 => out.push(len as u8),
        192..=8383 => out.extend(((len - 192 + (192 << 8)) as u16).to_be_bytes()),
        _ => {
            out.push(255);
            out.extend((len as u32).to_be_bytes());
        }
    }
}

/// A packet of a length known from the start.
fn packet(tag: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0xc0 | tag];
    write_length(&mut out, data.len());
    out.extend(data);
    out
}

/// A packet in pieces; the last one is never of the size of the others, although it is empty.
pub(super) fn packet_in_pieces(tag: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0xc0 | tag];
    let (pieces, last) = data.as_chunks::<{ 1 << PIECE }>();
    for piece in pieces {
        out.push(0xe0 | PIECE);
        out.extend(piece);
    }
    write_length(&mut out, last.len());
    out.extend(last);
    out
}

fn session_key_packet(ctx: &Context, key: &SessionKey) -> PxResult<Vec<u8>> {
    let mut out = vec![4, key.cipher as u8];
    out.extend(ctx.s2k.write());
    if ctx.own_session_key {
        let mut own = vec![ctx.session_key.cipher as u8];
        own.extend(&ctx.session_key.bytes);
        out.extend(Cfb::new(key, false, None)?.encrypt(&own));
    }
    Ok(packet(tag::SESSION_KEY, &out))
}

fn literal(ctx: &Context, data: &[u8]) -> Vec<u8> {
    let kind = match (ctx.text, ctx.unicode) {
        (false, _) => b'b',
        (true, false) => b't',
        (true, true) => b'u',
    };
    let now = ctx.env.now().div_euclid(1_000_000) + EPOCH;
    let mut out = vec![kind, 0];
    out.extend((now as u32).to_be_bytes());
    if ctx.text && ctx.convert_ends {
        for b in data {
            if *b == b'\n' {
                out.push(b'\r');
            }
            out.push(*b);
        }
    } else {
        out.extend(data);
    }
    packet_in_pieces(tag::LITERAL, &out)
}

fn compress(ctx: &Context, data: Vec<u8>) -> PxResult<Vec<u8>> {
    if ctx.compression == compression::NONE || ctx.compression_level == 0 {
        return Ok(data);
    }
    let level = ctx.compression_level as u8;
    let made = match ctx.compression {
        compression::ZIP => deflate(&data, level),
        compression::ZLIB => zlib::compress(&data, level),
        _ => return Err(Px::UnsupportedCompression),
    };
    let mut out = vec![ctx.compression as u8];
    out.extend(made);
    Ok(packet_in_pieces(tag::COMPRESSED, &out))
}

/// The message for who has the password or the secret key of the context.
pub(super) fn encrypt(ctx: &mut Context, data: &[u8]) -> PxResult<Vec<u8>> {
    let random_key = |ctx: &Context| {
        let bytes = ctx.random(cipher(ctx.cipher).map_or(0, |c| c.key));
        SessionKey { cipher: ctx.cipher, bytes }
    };
    let mut out = if let Some(key) = ctx.key.take() {
        ctx.session_key = random_key(ctx);
        let packet = key.write_session_key(ctx);
        ctx.key = Some(key);
        packet?
    } else {
        ctx.s2k = S2k::choose(ctx);
        let key = ctx.s2k.key(ctx.s2k_cipher.unwrap_or(ctx.cipher), &ctx.password)?;
        ctx.session_key = if ctx.own_session_key {
            random_key(ctx)
        } else {
            SessionKey { cipher: ctx.cipher, bytes: key.bytes.clone() }
        };
        session_key_packet(ctx, &key)?
    };

    let mut cfb = Cfb::new(&ctx.session_key, ctx.without_check, None)?;
    let mut body = ctx.random(cipher(ctx.cipher).map_or(0, |c| c.block));
    body.extend_from_within(body.len() - 2..);
    body.extend(compress(ctx, literal(ctx, data))?);
    if ctx.without_check {
        out.extend(packet_in_pieces(tag::ENCRYPTED, &cfb.encrypt(&body)));
    } else {
        body.extend(CHECK_HEADER);
        let check = Algorithm::Sha1.digest(&body);
        body.extend(check.as_ref());
        let mut encrypted = vec![1];
        encrypted.extend(cfb.encrypt(&body));
        out.extend(packet_in_pieces(tag::ENCRYPTED_CHECKED, &encrypted));
    }
    Ok(out)
}
