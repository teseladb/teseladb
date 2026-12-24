//! Reading a message. Translated from contrib/pgcrypto/pgp-decrypt.c of the reference (see NOTICE).
//!
//! The data that is being decrypted can only give one error, that of wrong data, and the rest wait for the end: who sends
//! messages to see how they fail would learn of the key by the differences.

use super::super::error::{Px, PxResult};
use super::cfb::Cfb;
use super::pull::{
    Bytes, Checked, Decompress, Decrypt, Extent, OpenChecked, Packet, Pull, STEP, read_byte,
    read_exact, read_header, read_max, skip,
};
use super::s2k::S2k;
use super::{Context, MAX_KEY, SessionKey, cipher, compression, tag};

/// Reads the packet with the key of the message, which is that of the password or is encrypted by it.
fn read_session_key(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<()> {
    let version = read_byte(ctx, src)?;
    let code = i32::from(read_byte(ctx, src)?);
    ctx.s2k_cipher = Some(code);
    if version != 4 {
        return Err(ctx.corrupt("bad key pkt ver"));
    }
    ctx.s2k = S2k::read(ctx, src)?;
    ctx.s2k_mode = i32::from(ctx.s2k.mode);
    ctx.s2k_count = Some(ctx.s2k.bytes());
    ctx.s2k_digest = i32::from(ctx.s2k.digest);
    let key = ctx.s2k.key(code, &ctx.password)?;

    let own = read_max(ctx, src, MAX_KEY + 2)?;
    ctx.own_session_key = !own.is_empty();
    if own.is_empty() {
        ctx.cipher = code;
        ctx.session_key = key;
        return Ok(());
    }
    if !(17..=MAX_KEY + 1).contains(&own.len()) {
        return Err(ctx.corrupt("expect key, but bad data"));
    }
    let bytes = Cfb::new(&key, false, None)?.decrypt(&own);
    ctx.cipher = i32::from(bytes[0]);
    ctx.session_key = SessionKey { cipher: ctx.cipher, bytes: bytes[1..].to_vec() };
    let (expected, got) = (cipher(ctx.cipher).map_or(0, |c| c.key), own.len() - 1);
    if expected != got {
        let algorithm = ctx.cipher;
        return Err(ctx.corrupt(format!(
            "sesskey bad len: algo={algorithm}, expected={expected}, got={got}"
        )));
    }
    Ok(())
}

fn read_literal(ctx: &mut Context, dst: &mut Vec<u8>, src: &mut dyn Pull) -> PxResult<()> {
    const DATE: usize = 4;
    let kind = read_byte(ctx, src)?;
    let name = usize::from(read_byte(ctx, src)?);
    if read_max(ctx, src, name)?.len() != name {
        return Err(ctx.corrupt("parse_literal_data: unexpected eof"));
    }
    if !read_max(ctx, src, DATE).is_ok_and(|date| date.len() == DATE) {
        return Err(ctx.corrupt("parse_literal_data: unexpected eof"));
    }
    if ctx.text && !matches!(kind, b't' | b'u') {
        let shown = if kind.is_ascii() { char::from(kind) } else { char::REPLACEMENT_CHARACTER };
        ctx.note(format!("parse_literal_data: data type={shown}"));
        ctx.unexpected_binary = true;
    }
    ctx.unicode = kind == b'u';

    let convert = ctx.text && ctx.convert_ends;
    let mut return_waits = false;
    loop {
        let data = src.read(ctx, STEP)?;
        if data.is_empty() {
            break;
        }
        if !convert {
            dst.extend(data);
            continue;
        }
        // A return goes away before the end of a line and stays anywhere else.
        for b in data {
            if return_waits && b != b'\n' {
                dst.push(b'\r');
            }
            return_waits = b == b'\r';
            if !return_waits {
                dst.push(b);
            }
        }
    }
    if return_waits {
        dst.push(b'\r');
    }
    Ok(())
}

fn read_compressed(ctx: &mut Context, dst: &mut Vec<u8>, src: &mut dyn Pull) -> PxResult<()> {
    ctx.compression = i32::from(read_byte(ctx, src)?);
    match ctx.compression {
        compression::NONE => read_data(ctx, dst, src, false),
        kind @ (compression::ZIP | compression::ZLIB) => {
            read_data(ctx, dst, &mut Decompress::new(src, kind == compression::ZLIB), false)
        }
        compression::BZIP2 => {
            ctx.note("parse_compressed_data: bzip2 unsupported");
            // It is told at the end, once the check has seen all.
            ctx.unsupported_compression = true;
            skip(ctx, src)
        }
        _ => Err(ctx.corrupt("parse_compressed_data: unknown compr type")),
    }
}

/// Reads a packet of those that have data. Says if there was one before.
fn read_one(
    ctx: &mut Context,
    dst: &mut Vec<u8>,
    src: &mut dyn Pull,
    tag: u8,
    (compressed, before): (bool, bool),
) -> PxResult<()> {
    match tag {
        tag::LITERAL => read_literal(ctx, dst, src),
        tag::COMPRESSED if !compressed => {
            Err(ctx.corrupt("process_data_packets: unexpected compression"))
        }
        tag::COMPRESSED if before => {
            Err(ctx.corrupt("process_data_packets: only one cmpr pkt allowed"))
        }
        tag::COMPRESSED => read_compressed(ctx, dst, src),
        tag::CHECK => Err(ctx.corrupt("process_data_packets: unexpected MDC")),
        _ => Err(ctx.corrupt(format!("process_data_packets: unexpected pkt tag={tag}"))),
    }
}

/// Reads the packets inside of another one that has no check.
fn read_data(
    ctx: &mut Context,
    dst: &mut Vec<u8>,
    src: &mut dyn Pull,
    compressed: bool,
) -> PxResult<()> {
    let mut got = false;
    while let Some(header) = read_header(ctx, src, true)? {
        let mut packet = Packet { src: &mut *src, extent: header.extent };
        read_one(ctx, dst, &mut packet, header.tag, (compressed, got))?;
        got = true;
    }
    if !got {
        return Err(ctx.corrupt("process_data_packets: no data"));
    }
    Ok(())
}

/// The same for those that end by a check.
fn read_checked_data(ctx: &mut Context, dst: &mut Vec<u8>, src: &mut Checked<'_>) -> PxResult<()> {
    let (mut got, mut checked) = (false, false);
    while let Some(header) = read_header(ctx, src, true)? {
        if checked {
            return Err(ctx.corrupt("process_data_packets: data after mdc"));
        }
        if header.tag == tag::CHECK {
            if header.extent == Extent::Open {
                return Err(Px::Bug);
            }
            src.finish(ctx, header.extent)?;
            checked = true;
            continue;
        }
        if header.extent == Extent::Open {
            read_one(ctx, dst, &mut OpenChecked::new(src), header.tag, (true, got))?;
        } else {
            let mut packet = Packet { src: &mut *src, extent: header.extent };
            read_one(ctx, dst, &mut packet, header.tag, (true, got))?;
        }
        got = true;
    }
    let mut result = Ok(());
    if !got {
        result = Err(ctx.corrupt("process_data_packets: no data"));
    }
    if !checked && src.by_packet() {
        result = Err(ctx.corrupt("process_data_packets: got no mdc"));
    }
    result
}

/// Reads the bytes by chance that a message starts with, whose last two are twice.
fn read_prefix(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<()> {
    let block = cipher(ctx.cipher).map_or(0, |c| c.block);
    let prefix = read_max(ctx, src, block + 2)?;
    if prefix.len() != block + 2 {
        return Err(ctx.corrupt("prefix_init: short read"));
    }
    if prefix[block - 2..block] != prefix[block..] {
        ctx.note("prefix_init: corrupt prefix");
        ctx.corrupt_prefix = true;
    }
    Ok(())
}

fn read_encrypted(ctx: &mut Context, dst: &mut Vec<u8>, src: &mut dyn Pull) -> PxResult<()> {
    ctx.without_check = true;
    let cfb = Cfb::new(&ctx.session_key, true, None)?;
    let mut decrypt = Decrypt { src, cfb };
    read_prefix(ctx, &mut decrypt)?;
    read_data(ctx, dst, &mut decrypt, true)
}

fn read_encrypted_checked(
    ctx: &mut Context,
    dst: &mut Vec<u8>,
    src: &mut dyn Pull,
) -> PxResult<()> {
    ctx.without_check = false;
    if read_byte(ctx, src)? != 1 {
        return Err(ctx.corrupt("parse_symenc_mdc_data: pkt ver != 1"));
    }
    let cfb = Cfb::new(&ctx.session_key, false, None)?;
    let mut decrypt = Decrypt { src, cfb };
    let mut checked = Checked::new(&mut decrypt);
    read_prefix(ctx, &mut checked)?;
    read_checked_data(ctx, dst, &mut checked)
}

/// Reads the packet with the key of the message for the holder of a secret key.
fn read_public_session_key(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<()> {
    const ANY: [u8; 8] = [0; 8];
    let Some(key) = ctx.key.take() else {
        ctx.note("no pubkey?");
        return Err(Px::Bug);
    };
    let version = read_byte(ctx, src)?;
    if version != 3 {
        return Err(ctx.corrupt(format!("unknown pubenc_sesskey pkt ver={version}")));
    }
    let id = read_exact(ctx, src, ANY.len())?;
    if id != ANY && id != key.id {
        ctx.note("key_id's does not match");
        return Err(Px::WrongKey);
    }
    ctx.session_key = key.read_session_key(ctx, src)?;
    ctx.cipher = ctx.session_key.cipher;
    ctx.key = Some(key);
    Ok(())
}

/// What a message says to who has the password or the secret key of the context.
pub(super) fn decrypt(ctx: &mut Context, message: &[u8]) -> PxResult<Vec<u8>> {
    let (mut src, mut dst) = (Bytes(message), Vec::new());
    let (mut key, mut data) = (false, false);
    while let Some(header) = read_header(ctx, &mut src, false)? {
        let mut packet = Packet { src: &mut src, extent: header.extent };
        match header.tag {
            tag::MARKER => skip(ctx, &mut packet)?,
            tag::PUBLIC_SESSION_KEY => {
                read_public_session_key(ctx, &mut packet)?;
                key = true;
            }
            tag::SESSION_KEY if key => {
                return Err(ctx.corrupt("pgp_decrypt: using first of several keys"));
            }
            tag::SESSION_KEY => {
                key = true;
                read_session_key(ctx, &mut packet)?;
            }
            tag::ENCRYPTED | tag::ENCRYPTED_CHECKED if !key => {
                return Err(ctx.corrupt("pgp_decrypt: have data but no key"));
            }
            tag::ENCRYPTED if data => {
                return Err(ctx.corrupt("pgp_decrypt: got second data packet"));
            }
            tag::ENCRYPTED_CHECKED if data => {
                return Err(ctx.corrupt("pgp_decrypt: several data pkts not supported"));
            }
            tag::ENCRYPTED => {
                data = true;
                read_encrypted(ctx, &mut dst, &mut packet)?;
            }
            tag::ENCRYPTED_CHECKED => {
                data = true;
                read_encrypted_checked(ctx, &mut dst, &mut packet)?;
            }
            tag => return Err(ctx.corrupt(format!("pgp_decrypt: unknown tag: 0x{tag:02x}"))),
        }
    }
    if !data || ctx.corrupt_prefix {
        return Err(Px::CorruptData);
    }
    if ctx.unsupported_compression {
        return Err(Px::UnsupportedCompression);
    }
    if ctx.unexpected_binary {
        return Err(Px::NotText);
    }
    Ok(dst)
}
