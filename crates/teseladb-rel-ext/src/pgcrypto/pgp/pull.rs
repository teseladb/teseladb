//! What a message is read through: each layer asks the one below for some bytes, which gives those that it has at hand.
//! Translated from contrib/pgcrypto/mbuf.c and the filters of contrib/pgcrypto/pgp-decrypt.c and
//! contrib/pgcrypto/pgp-compress.c of the reference (see NOTICE).

use teseladb_deflate::zlib::ZlibDecoder;
use teseladb_deflate::{Inflater, Status};

use super::super::digest::{Algorithm, Md};
use super::super::error::{Px, PxResult};
use super::cfb::Cfb;
use super::{CHECK_HEADER, Context};

/// The most that a packet reads in one step.
pub(super) const STEP: usize = 32 * 1024;
/// The most that is decrypted in one step.
const DECRYPT_STEP: usize = 4096;
/// What the layers that keep some data keep.
const BUFFER: usize = 8192;
/// The largest packet, or piece of one.
const MAX_CHUNK: i32 = 16 * 1024 * 1024;
/// The bytes of the packet with the check of the others.
const CHECK: usize = CHECK_HEADER.len() + 20;

/// A layer.
pub(super) trait Pull {
    /// Some bytes, up to a number of them; none at the end.
    fn read(&mut self, ctx: &mut Context, len: usize) -> PxResult<Vec<u8>>;
}

/// Reads until it has all the bytes or there are no more.
pub(super) fn read_max(ctx: &mut Context, src: &mut dyn Pull, len: usize) -> PxResult<Vec<u8>> {
    let mut out = Vec::new();
    while out.len() < len {
        let more = src.read(ctx, len - out.len())?;
        if more.is_empty() {
            break;
        }
        out.extend(more);
    }
    Ok(out)
}

/// Reads all the bytes; fewer are an error.
pub(super) fn read_exact(ctx: &mut Context, src: &mut dyn Pull, len: usize) -> PxResult<Vec<u8>> {
    let out = read_max(ctx, src, len)?;
    if out.len() != len {
        return Err(ctx.corrupt(format!("pullf_read_fixed: need={len} got={}", out.len())));
    }
    Ok(out)
}

pub(super) fn read_byte(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<u8> {
    Ok(read_exact(ctx, src, 1)?[0])
}

/// Reads what is left of a packet, for nothing.
pub(super) fn skip(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<()> {
    while !src.read(ctx, STEP)?.is_empty() {}
    Ok(())
}

/// Nothing can be left of a packet.
pub(super) fn expect_end(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<()> {
    if src.read(ctx, STEP)?.is_empty() {
        return Ok(());
    }
    Err(ctx.corrupt("pgp_expect_packet_end: got data"))
}

/// The bytes of a value.
pub(super) struct Bytes<'a>(pub(super) &'a [u8]);

impl Pull for Bytes<'_> {
    fn read(&mut self, _: &mut Context, len: usize) -> PxResult<Vec<u8>> {
        let (now, rest) = self.0.split_at(len.min(self.0.len()));
        self.0 = rest;
        Ok(now.to_vec())
    }
}

/// How the end of a packet is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Extent {
    /// By its length.
    Whole(usize),
    /// By the length of a piece, after which there is another.
    Piece(usize),
    /// It has all that there is.
    Open,
}

/// What a packet starts with.
#[derive(Clone, Copy, Debug)]
pub(super) struct Header {
    pub(super) tag: u8,
    pub(super) extent: Extent,
}

fn read_number(ctx: &mut Context, src: &mut dyn Pull, bytes: usize) -> PxResult<i32> {
    let mut number = 0;
    for _ in 0..bytes {
        number = number << 8 | i32::from(read_byte(ctx, src)?);
    }
    Ok(number)
}

fn check_length(ctx: &mut Context, len: i32, reader: &str) -> PxResult<usize> {
    if (0..=MAX_CHUNK).contains(&len) {
        return Ok(len as usize);
    }
    Err(ctx.corrupt(format!("{reader}: weird length")))
}

fn read_new_length(ctx: &mut Context, src: &mut dyn Pull) -> PxResult<Extent> {
    let first = read_byte(ctx, src)?;
    let len = match first {
        0..=191 => i32::from(first),
        192..=223 => (i32::from(first - 192) << 8) + 192 + i32::from(read_byte(ctx, src)?),
        255 => read_number(ctx, src, 4)?,
        _ => 1 << (first & 0x1f),
    };
    let len = check_length(ctx, len, "parse_new_len")?;
    Ok(if (224..255).contains(&first) { Extent::Piece(len) } else { Extent::Whole(len) })
}

/// Reads the start of a packet; `None` at the end. Only some packets can have all that there is.
pub(super) fn read_header(
    ctx: &mut Context,
    src: &mut dyn Pull,
    open: bool,
) -> PxResult<Option<Header>> {
    let Some(first) = src.read(ctx, 1)?.first().copied() else { return Ok(None) };
    if first & 0x80 == 0 {
        return Err(ctx.corrupt("pgp_parse_pkt_hdr: not pkt hdr"));
    }
    if first & 0x40 != 0 {
        let extent = read_new_length(ctx, src)?;
        return Ok(Some(Header { tag: first & 0x3f, extent }));
    }
    let extent = match first & 3 {
        3 if open => Extent::Open,
        3 => return Err(Px::CorruptData),
        kind => {
            let len = read_number(ctx, src, 1 << kind)?;
            Extent::Whole(check_length(ctx, len, "parse_old_len")?)
        }
    };
    Ok(Some(Header { tag: first >> 2 & 0x0f, extent }))
}

/// The contents of a packet.
pub(super) struct Packet<'a> {
    pub(super) src: &'a mut dyn Pull,
    pub(super) extent: Extent,
}

impl Pull for Packet<'_> {
    fn read(&mut self, ctx: &mut Context, len: usize) -> PxResult<Vec<u8>> {
        while self.extent == Extent::Piece(0) {
            self.extent = read_new_length(ctx, self.src)?;
        }
        let (Extent::Whole(left) | Extent::Piece(left)) = &mut self.extent else {
            return self.src.read(ctx, len);
        };
        if *left == 0 {
            return Ok(Vec::new());
        }
        let out = self.src.read(ctx, len.min(*left))?;
        *left -= out.len();
        Ok(out)
    }
}

/// What is encrypted below.
pub(super) struct Decrypt<'a> {
    pub(super) src: &'a mut dyn Pull,
    pub(super) cfb: Cfb,
}

impl Pull for Decrypt<'_> {
    fn read(&mut self, ctx: &mut Context, len: usize) -> PxResult<Vec<u8>> {
        let read = self.src.read(ctx, len.min(DECRYPT_STEP))?;
        Ok(self.cfb.decrypt(&read))
    }
}

/// Who works out the check of what is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checking {
    /// The layer of the check, with all that goes through it.
    Here,
    /// Nobody: it is the packet with the check itself.
    Done,
    /// A layer above.
    Above,
}

/// Works out the check of what goes through it.
pub(super) struct Checked<'a> {
    src: &'a mut dyn Pull,
    md: Md,
    checking: Checking,
}

impl<'a> Checked<'a> {
    pub(super) fn new(src: &'a mut dyn Pull) -> Checked<'a> {
        Checked { src, md: Md::new(Algorithm::Sha1), checking: Checking::Here }
    }

    /// Whether the check has to come in a packet of its own.
    pub(super) fn by_packet(&self) -> bool {
        self.checking != Checking::Above
    }

    /// Reads the packet with the check, which has to be that of all before.
    pub(super) fn finish(&mut self, ctx: &mut Context, extent: Extent) -> PxResult<()> {
        if self.checking == Checking::Above {
            return Err(Px::Bug);
        }
        if !matches!(extent, Extent::Whole(20) | Extent::Piece(20)) {
            return Err(Px::CorruptData);
        }
        self.checking = Checking::Done;
        let got = read_max(ctx, &mut Packet { src: self, extent }, 20)?;
        if got.is_empty() {
            return Err(ctx.corrupt("no mdc"));
        }
        if got.len() != 20 {
            return Err(ctx.corrupt(format!("mdc_finish: read failed, res={}", got.len())));
        }
        if self.md.clone().finish().as_ref() != got {
            return Err(ctx.corrupt("mdc_finish: mdc failed"));
        }
        Ok(())
    }
}

impl Pull for Checked<'_> {
    fn read(&mut self, ctx: &mut Context, len: usize) -> PxResult<Vec<u8>> {
        let out = self.src.read(ctx, len)?;
        if self.checking == Checking::Here {
            if out.is_empty() {
                return Err(ctx.corrupt("mdc_read: unexpected eof"));
            }
            self.md.update(&out);
        }
        Ok(out)
    }
}

/// The contents of a packet that has all that there is, but for the check at the end, which it has to tell from the data.
pub(super) struct OpenChecked<'a, 'b> {
    src: &'a mut Checked<'b>,
    data: Vec<u8>,
    /// The last bytes read, which may be the check.
    held: Vec<u8>,
    ended: bool,
}

impl<'a, 'b> OpenChecked<'a, 'b> {
    pub(super) fn new(src: &'a mut Checked<'b>) -> OpenChecked<'a, 'b> {
        src.checking = Checking::Above;
        OpenChecked { src, data: Vec::new(), held: Vec::new(), ended: false }
    }

    fn fill(&mut self, ctx: &mut Context) -> PxResult<()> {
        let need = BUFFER + CHECK - self.data.len() - self.held.len();
        let read = self.src.read(ctx, need)?;
        if read.is_empty() {
            return self.finish(ctx);
        }
        self.held.extend(read);
        let sure = self.held.len().saturating_sub(CHECK);
        self.src.md.update(&self.held[..sure]);
        self.data.extend(self.held.drain(..sure));
        Ok(())
    }

    fn finish(&mut self, ctx: &mut Context) -> PxResult<()> {
        self.ended = true;
        let Some(hash) = self.held.strip_prefix(&CHECK_HEADER) else {
            return Err(ctx.corrupt("mdcbuf_finish: bad MDC pkt hdr"));
        };
        self.src.md.update(&CHECK_HEADER);
        if self.src.md.clone().finish().as_ref() != hash {
            return Err(ctx.corrupt("mdcbuf_finish: MDC does not match"));
        }
        Ok(())
    }
}

impl Pull for OpenChecked<'_, '_> {
    fn read(&mut self, ctx: &mut Context, len: usize) -> PxResult<Vec<u8>> {
        if !self.ended && len > self.data.len() {
            self.fill(ctx)?;
        }
        Ok(self.data.drain(..len.min(self.data.len())).collect())
    }
}

enum Format {
    Zip(Box<Inflater>),
    Zlib(Box<ZlibDecoder>),
}

/// What is compressed below.
pub(super) struct Decompress<'a> {
    src: &'a mut dyn Pull,
    format: Format,
    data: Vec<u8>,
    given: usize,
    ended: bool,
}

/// The errors of the library of compression of the reference, for the notes.
const DATA_ERROR: i32 = -3;
const BUFFER_ERROR: i32 = -5;

impl<'a> Decompress<'a> {
    pub(super) fn new(src: &'a mut dyn Pull, zlib: bool) -> Decompress<'a> {
        let format = if zlib {
            Format::Zlib(Box::new(ZlibDecoder::new()))
        } else {
            Format::Zip(Box::new(Inflater::new()))
        };
        Decompress { src, format, data: Vec::new(), given: 0, ended: false }
    }

    fn fill(&mut self, ctx: &mut Context) -> PxResult<()> {
        (self.data, self.given) = (Vec::new(), 0);
        let input = self.src.read(ctx, BUFFER)?;
        let status = match &mut self.format {
            _ if input.is_empty() => Err(BUFFER_ERROR),
            Format::Zip(zip) => zip.feed(&input, &mut self.data).map_err(|_| DATA_ERROR),
            Format::Zlib(zlib) => zlib.feed(&input, &mut self.data).map_err(|_| DATA_ERROR),
        };
        let status = status
            .map_err(|code| ctx.corrupt(format!("decompress_read: inflate error: {code}")))?;
        if status.1 == Status::Done {
            // The packets below may still have an empty one at the end, which has to be read.
            if !self.src.read(ctx, 1)?.is_empty() {
                return Err(ctx.corrupt("decompress_read: extra bytes after end of stream"));
            }
            self.ended = true;
        }
        Ok(())
    }
}

impl Pull for Decompress<'_> {
    fn read(&mut self, ctx: &mut Context, len: usize) -> PxResult<Vec<u8>> {
        while self.given == self.data.len() && !self.ended {
            self.fill(ctx)?;
        }
        let end = self.data.len().min(self.given + len);
        let out = self.data[self.given..end].to_vec();
        self.given = end;
        Ok(out)
    }
}
