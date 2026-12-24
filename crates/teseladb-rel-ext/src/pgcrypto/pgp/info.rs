//! The name of the key of a message, or of a key. Translated from contrib/pgcrypto/pgp-info.c of the reference (see
//! NOTICE).

use std::fmt::Write;
use std::rc::Rc;

use teseladb_rel_core::services::Env;

use super::super::error::{Px, PxResult};
use super::key::Key;
use super::pull::{Bytes, Packet, read_byte, read_exact, read_header, skip};
use super::{Context, tag};

/// The name of the key that opens a message, or that a ring has for messages.
pub(in super::super) fn key_id(env: Rc<dyn Env>, data: &[u8]) -> PxResult<String> {
    let ctx = &mut Context::new(env);
    let mut src = Bytes(data);
    let (mut keys, mut sessions, mut main, mut password) = (0, 0, false, false);
    let mut id = Vec::new();
    while let Some(header) = read_header(ctx, &mut src, false)? {
        let mut packet = Packet { src: &mut src, extent: header.extent };
        match header.tag {
            tag::SECRET_KEY | tag::PUBLIC_KEY if main => return Err(Px::MultipleKeys),
            tag::SECRET_KEY | tag::PUBLIC_KEY => {
                main = true;
                skip(ctx, &mut packet)?;
            }
            tag::SECRET_SUBKEY | tag::PUBLIC_SUBKEY => {
                let key = Key::read_public(ctx, &mut packet)?;
                skip(ctx, &mut packet)?;
                if key.encrypts() {
                    id = key.id;
                    keys += 1;
                }
            }
            tag::PUBLIC_SESSION_KEY => {
                sessions += 1;
                if read_byte(ctx, &mut packet)? != 3 {
                    return Err(Px::Unknown);
                }
                id = read_exact(ctx, &mut packet, 8)?;
                skip(ctx, &mut packet)?;
            }
            tag::ENCRYPTED | tag::ENCRYPTED_CHECKED => break,
            tag @ (tag::SESSION_KEY
            | tag::SIGNATURE
            | tag::MARKER
            | tag::TRUST
            | tag::USER_ID
            | tag::USER_ATTRIBUTE
            | tag::PRIVATE_61) => {
                password |= tag == tag::SESSION_KEY;
                skip(ctx, &mut packet)?;
            }
            _ => return Err(Px::CorruptData),
        }
    }
    match (keys, sessions) {
        (2.., _) | (_, 2..) => Err(Px::MultipleKeys),
        (1, 1) => Err(Px::CorruptData),
        (0, 0) if password => Ok("SYMKEY".to_owned()),
        (0, 0) => Err(Px::NoUsableKey),
        _ if id.iter().all(|b| *b == 0) => Ok("ANYKEY".to_owned()),
        _ => Ok(id.iter().fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02X}");
            out
        })),
    }
}
