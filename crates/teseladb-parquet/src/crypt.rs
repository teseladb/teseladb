//! Archived objects encrypted at rest (025 FR-066): by chunks of 1 MiB, each sealed with the object's data
//! key, which the object keeps wrapped with the collection's key hierarchy, so that a range of the object is
//! read by opening only the chunks it touches. No I/O: the caller reads the ranges this module names.
//!
//! ```text
//! object := header · chunk(0) · … · chunk(n-1) · tail
//! header := magic "TSA1" · version(1) · mode(u8: 1 CBC, 2 GCM) · key id(u16 LE) · chunk bytes(u32 LE) · wrapped key(64)
//! chunk  := ciphertext · trailer(32)          sealed with aad := id · index(u64 LE) · last(u8) [· plain length(u64 LE) when last]
//! tail   := plain length(u64 LE) · magic "TSA1"
//! ```
//!
//! Every chunk but the last holds 1 MiB of the plain object; the last holds the rest (none for an empty
//! object). The chunk's index and whether it is the last are part of what each chunk authenticates, and the
//! last one authenticates the length too: a changed byte, a chunk moved or dropped, or a cut object is refused.

use std::ops::Range;

use teseladb_crypto::at_rest::{CipherMode, FileKey, KeyRing, TRAILER_LEN, WRAPPED_KEY_LEN};

use crate::bytes::Bytes;
use crate::format::errors::{ParquetError, Result};

/// The plain bytes of every chunk but the last.
pub const CHUNK_BYTES: usize = 1 << 20;

/// The bytes of the header.
pub const HEADER_LEN: usize = 4 + 1 + 1 + 2 + 4 + WRAPPED_KEY_LEN;

/// The bytes of the tail.
pub const TAIL_LEN: usize = 8 + 4;

const MAGIC: [u8; 4] = *b"TSA1";
const VERSION: u8 = 1;
/// The CBC mode pads to whole blocks of this size.
const CBC_BLOCK: usize = 16;

fn crypt_err(text: impl std::fmt::Display) -> ParquetError {
    ParquetError::General(format!("archive encryption: {text}"))
}

fn mode_byte(mode: CipherMode) -> u8 {
    match mode {
        CipherMode::Cbc => 1,
        CipherMode::Gcm => 2,
    }
}

/// The ciphertext bytes of `plain` plain bytes in `mode`.
fn ciphertext_len(mode: CipherMode, plain: usize) -> usize {
    match mode {
        CipherMode::Gcm => plain,
        CipherMode::Cbc => (plain / CBC_BLOCK + 1) * CBC_BLOCK,
    }
}

/// What chunk `index` authenticates besides its bytes.
fn aad(id: &[u8], index: u64, last: Option<u64>) -> Vec<u8> {
    let mut aad = Vec::with_capacity(id.len() + 17);
    aad.extend_from_slice(id);
    aad.extend_from_slice(&index.to_le_bytes());
    match last {
        Some(plain_len) => {
            aad.push(1);
            aad.extend_from_slice(&plain_len.to_le_bytes());
        }
        None => aad.push(0),
    }
    aad
}

/// The geometry of an object: where each chunk is and how much it holds.
#[derive(Debug, Clone, Copy)]
struct Layout {
    mode: CipherMode,
    chunk_bytes: usize,
    plain_len: u64,
}

impl Layout {
    fn chunks(&self) -> u64 {
        if self.plain_len == 0 { 1 } else { self.plain_len.div_ceil(self.chunk_bytes as u64) }
    }

    fn plain_of(&self, index: u64) -> usize {
        let start = index * self.chunk_bytes as u64;
        (self.plain_len - start).min(self.chunk_bytes as u64) as usize
    }

    fn stride(&self) -> u64 {
        (ciphertext_len(self.mode, self.chunk_bytes) + TRAILER_LEN) as u64
    }

    fn offset_of(&self, index: u64) -> u64 {
        HEADER_LEN as u64 + index * self.stride()
    }

    fn sealed_of(&self, index: u64) -> u64 {
        (ciphertext_len(self.mode, self.plain_of(index)) + TRAILER_LEN) as u64
    }

    /// The bytes of the whole object; `None` past what a length holds (a tail and a header that name a plain length
    /// and a chunk size no object has).
    fn object_len(&self) -> Option<u64> {
        let last = self.chunks() - 1;
        last.checked_mul(self.stride())?
            .checked_add(HEADER_LEN as u64)?
            .checked_add(self.sealed_of(last))?
            .checked_add(TAIL_LEN as u64)
    }

    /// The chunks a plain range touches, first to last.
    fn chunks_of(&self, range: &Range<u64>) -> (u64, u64) {
        let last_chunk = self.chunks() - 1;
        let first = (range.start / self.chunk_bytes as u64).min(last_chunk);
        let last = if range.end > range.start {
            ((range.end - 1) / self.chunk_bytes as u64).min(last_chunk)
        } else {
            first
        };
        (first, last)
    }
}

/// Seals an object handed in pieces.
pub struct Sealer {
    key: FileKey,
    id: Vec<u8>,
    header: Option<[u8; HEADER_LEN]>,
    buffer: Vec<u8>,
    index: u64,
    plain_len: u64,
}

impl std::fmt::Debug for Sealer {
    /// Without the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sealer").field("index", &self.index).finish_non_exhaustive()
    }
}

impl Sealer {
    /// A sealer of the object named `id` with a new data key of `ring`.
    ///
    /// # Errors
    ///
    /// When the ring cannot make a key.
    pub fn new(ring: &KeyRing, id: &[u8]) -> Result<Self> {
        Self::keyed(ring, 0, id)
    }

    /// A sealer of the object named `id` with a new data key of `ring`, whose header names
    /// `key_id`: the key of the cluster's archive keys `ring` was made from (0: a node's own ring),
    /// which a reader takes with [`key_id`] before it opens the object.
    ///
    /// # Errors
    ///
    /// When the ring cannot make a key.
    pub fn keyed(ring: &KeyRing, key_id: u16, id: &[u8]) -> Result<Self> {
        let (key, wrapped) = ring.new_file_key().map_err(crypt_err)?;
        let mut header = [0u8; HEADER_LEN];
        header[..4].copy_from_slice(&MAGIC);
        header[4] = VERSION;
        header[5] = mode_byte(key.mode());
        header[6..8].copy_from_slice(&key_id.to_le_bytes());
        header[8..12].copy_from_slice(&(CHUNK_BYTES as u32).to_le_bytes());
        header[12..].copy_from_slice(&wrapped);
        Ok(Self {
            key,
            id: id.to_vec(),
            header: Some(header),
            buffer: Vec::with_capacity(CHUNK_BYTES),
            index: 0,
            plain_len: 0,
        })
    }

    fn seal_chunk(&mut self, plain: &[u8], last: Option<u64>, out: &mut Vec<u8>) -> Result<()> {
        let (ciphertext, trailer) =
            self.key.seal(&aad(&self.id, self.index, last), plain).map_err(crypt_err)?;
        out.extend_from_slice(&ciphertext);
        out.extend_from_slice(&trailer);
        self.index += 1;
        Ok(())
    }

    /// Takes `plain`; returns the sealed bytes that follow what it returned before (the header first).
    ///
    /// # Errors
    ///
    /// When the data key sealed its last chunk.
    pub fn push(&mut self, mut plain: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if let Some(header) = self.header.take() {
            out.extend_from_slice(&header);
        }
        self.plain_len += plain.len() as u64;
        // A full chunk is sealed once more bytes follow it: the last chunk is sealed by `finish`.
        while self.buffer.len() + plain.len() > CHUNK_BYTES {
            let take = CHUNK_BYTES - self.buffer.len();
            if self.buffer.is_empty() {
                let (chunk, rest) = plain.split_at(take);
                self.seal_chunk(chunk, None, &mut out)?;
                plain = rest;
            } else {
                self.buffer.extend_from_slice(&plain[..take]);
                plain = &plain[take..];
                let chunk = std::mem::take(&mut self.buffer);
                self.seal_chunk(&chunk, None, &mut out)?;
                self.buffer = chunk;
                self.buffer.clear();
            }
        }
        self.buffer.extend_from_slice(plain);
        Ok(out)
    }

    /// Seals the last chunk; returns the last sealed bytes, the tail included.
    ///
    /// # Errors
    ///
    /// When the data key sealed its last chunk.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if let Some(header) = self.header.take() {
            out.extend_from_slice(&header);
        }
        let chunk = std::mem::take(&mut self.buffer);
        let plain_len = self.plain_len;
        self.seal_chunk(&chunk, Some(plain_len), &mut out)?;
        out.extend_from_slice(&plain_len.to_le_bytes());
        out.extend_from_slice(&MAGIC);
        Ok(out)
    }
}

/// The key id the `header` of an object names ([`Sealer::keyed`]): the archive key whose ring opens it.
///
/// # Errors
///
/// When `header` is not an archived object's.
pub fn key_id(header: &[u8]) -> Result<u16> {
    if header.len() < HEADER_LEN || header[..4] != MAGIC || header[4] != VERSION {
        return Err(crypt_err("not an encrypted archive object"));
    }
    Ok(u16::from_le_bytes([header[6], header[7]]))
}

/// The ranges of an object of `object_len` bytes to read before opening it: its header and its tail.
///
/// # Errors
///
/// When the object is shorter than a header and a tail.
pub fn edges(object_len: u64) -> Result<(Range<u64>, Range<u64>)> {
    if object_len < (HEADER_LEN + TAIL_LEN) as u64 {
        return Err(crypt_err(format!("an object of {object_len} bytes")));
    }
    Ok((0..HEADER_LEN as u64, object_len - TAIL_LEN as u64..object_len))
}

/// An object whose header and tail were read: it names the encrypted range of any plain range and opens it.
pub struct Opened {
    key: FileKey,
    id: Vec<u8>,
    layout: Layout,
}

impl std::fmt::Debug for Opened {
    /// Without the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opened").field("plain_len", &self.layout.plain_len).finish_non_exhaustive()
    }
}

impl Opened {
    /// Opens the object named `id` of `object_len` bytes from its `header` and `tail` (see [`edges`]).
    ///
    /// # Errors
    ///
    /// When they are not an archived object's, the key does not open with `ring`, or the object's length is
    /// not the one its tail implies.
    pub fn new(
        ring: &KeyRing,
        id: &[u8],
        object_len: u64,
        header: &[u8],
        tail: &[u8],
    ) -> Result<Self> {
        if header.len() != HEADER_LEN || tail.len() != TAIL_LEN {
            return Err(crypt_err("a header or tail of the wrong length"));
        }
        if header[..4] != MAGIC || tail[8..] != MAGIC || header[4] != VERSION {
            return Err(crypt_err("not an encrypted archive object"));
        }
        let chunk_bytes =
            u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
        if chunk_bytes == 0 || chunk_bytes > crate::format::file::MAX_VALUE_BYTES {
            return Err(crypt_err(format!("chunks of {chunk_bytes} bytes")));
        }
        let key = ring.open_file_key(&header[12..]).map_err(crypt_err)?;
        if header[5] != mode_byte(key.mode()) {
            return Err(crypt_err("the header's mode is not its key's"));
        }
        let mut length = [0u8; 8];
        length.copy_from_slice(&tail[..8]);
        let layout =
            Layout { mode: key.mode(), chunk_bytes, plain_len: u64::from_le_bytes(length) };
        if layout.plain_len > object_len || layout.object_len() != Some(object_len) {
            return Err(crypt_err("the object was cut or extended"));
        }
        Ok(Self { key, id: id.to_vec(), layout })
    }

    /// The bytes of the plain object.
    pub fn plain_len(&self) -> u64 {
        self.layout.plain_len
    }

    /// The range of the object to read for the plain bytes of `range`: the chunks it touches.
    pub fn encrypted_range(&self, range: Range<u64>) -> Range<u64> {
        let (first, last) = self.layout.chunks_of(&range);
        self.layout.offset_of(first)..self.layout.offset_of(last) + self.layout.sealed_of(last)
    }

    /// The plain bytes of `range`, from `bytes`, the object's bytes from `start` that
    /// [`Opened::encrypted_range`] named for it.
    ///
    /// # Errors
    ///
    /// When the range is past the end, `bytes` are not the named range, or a chunk does not authenticate.
    pub fn read(&self, range: Range<u64>, start: u64, bytes: &[u8]) -> Result<Bytes> {
        if range.start > range.end || range.end > self.layout.plain_len {
            return Err(crypt_err(format!("{range:?} of an object of {}", self.layout.plain_len)));
        }
        let expected = self.encrypted_range(range.clone());
        if start != expected.start || bytes.len() as u64 != expected.end - expected.start {
            return Err(crypt_err("the bytes are not the range named for the read"));
        }
        let (first, last) = self.layout.chunks_of(&range);
        // The plain bytes are fewer than the sealed ones: the header's chunk size is not authenticated, and an object
        // of one short chunk opens whatever size it names, so the chunks' size never sizes what is held.
        let mut plain = Vec::with_capacity(bytes.len());
        let mut at = 0usize;
        for index in first..=last {
            let sealed = self.layout.sealed_of(index) as usize;
            // A sealed chunk is its ciphertext and then a trailer (`sealed_of` adds it), so it always ends in one.
            let (ciphertext, trailer) = bytes[at..at + sealed]
                .split_last_chunk::<TRAILER_LEN>()
                .expect("a sealed chunk ends in its trailer");
            let is_last = index + 1 == self.layout.chunks();
            let aad = aad(&self.id, index, is_last.then_some(self.layout.plain_len));
            let opened = self.key.open(&aad, ciphertext, trailer).map_err(crypt_err)?;
            if opened.len() != self.layout.plain_of(index) {
                return Err(crypt_err("a chunk of the wrong length"));
            }
            plain.extend_from_slice(&opened);
            at += sealed;
        }
        let skip = (range.start - first * self.layout.chunk_bytes as u64) as usize;
        let len = (range.end - range.start) as usize;
        Ok(Bytes::from(plain).slice(skip..skip + len))
    }
}
