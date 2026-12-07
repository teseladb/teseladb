//! The vocabulary of a tokenizer (026 FR-013, FR-019): a double-array trie built when the model is converted, stored
//! in the model file and queried over the file's borrowed bytes, without copying or allocating.
//!
//! Why a double array. A query walks the text once, one unit of four bytes per byte of text, and meets every piece
//! that is a prefix of it on the way: WordPiece keeps the longest (after its `##` continuation prefix) and Unigram
//! all of them. A sorted table of the pieces with an index of offsets takes about the same room (the pieces' bytes
//! plus four bytes each) but needs a binary search of some twenty string comparisons per candidate length, and
//! WordPiece tries up to a hundred lengths per word. The double array takes four bytes per trie node and per piece.
//! Measured on the vocabularies of the list at hand (4-12-2026, release build): 8.0 MB for the 500,353 Unigram pieces
//! (5.9 MB of bytes in the pieces alone), 4.1 MB for 250,002 and 2.5 MB for the 179,934 BPE pieces, with 99.9 % of
//! the units in use, built in 140 ms at most, and about 5 ns per byte looked up.
//!
//! Layout, little-endian: the magic `TVOC`, the format (1), the number of pieces and the number of units, then the
//! units, a whole number of blocks of 256. A unit packs, as the precompiled normalizer's tries do, a label byte, a
//! bit saying that the node ends a piece, and the offset to the block of its children, which are found by XOR of
//! that offset with the next byte; a piece's id sits in the unit at label 0 of the children of its last node, with
//! the top bit set so that no byte matches it. Every base is used by one node only, so a label match is enough.
//!
//! The builder keeps the last 16 blocks open and fills their free units first, as the trie's original builder does;
//! the sizes above come from that.

use std::fmt;

/// The first four bytes of a vocabulary.
pub const MAGIC: [u8; 4] = *b"TVOC";
/// The format this code reads and writes.
pub const FORMAT: u32 = 1;
/// Bytes of the header: magic, format, pieces, units.
pub const HEADER: usize = 16;
/// The most pieces of a vocabulary, the limit of a level-1 model (`contracts/model-catalog.md`).
pub const MAX_ENTRIES: usize = 1_000_000;

/// Units of a block: the children of a node, one per label byte, are in one block.
const BLOCK: usize = 256;
/// Blocks the builder keeps open to place nodes in.
const OPEN_BLOCKS: usize = 16;
/// The most units: the farthest offset a unit holds.
const MAX_UNITS: usize = 1 << 29;
/// Offsets below this are held as they are; longer ones in multiples of 256.
const NEAR_OFFSET: u32 = 1 << 21;
/// Bit of a unit that holds a piece's id.
const VALUE_BIT: u32 = 1 << 31;
/// Bit of a node's unit: the node ends a piece.
const HAS_VALUE: u32 = 1 << 8;
/// Bit of a unit: its offset is in multiples of 256.
const FAR_OFFSET: u32 = 1 << 9;
/// Shift of the offset in a unit.
const OFFSET_SHIFT: u32 = 10;
/// A unit no node uses.
const FREE: u32 = u32::MAX;

/// Why a set of pieces is not a vocabulary, or bytes are not one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VocabError {
    /// More than [`MAX_ENTRIES`] pieces.
    TooManyEntries,
    /// The piece at `index` is empty.
    EmptyKey {
        /// Its position in the input.
        index: usize,
    },
    /// The piece at `index` holds a NUL byte, which ends a key.
    NulInKey {
        /// Its position in the input.
        index: usize,
    },
    /// The piece at `index` is already in the vocabulary.
    DuplicateKey {
        /// Its position in the input.
        index: usize,
    },
    /// The id of the piece at `index` does not fit in 31 bits.
    IdTooLarge {
        /// Its position in the input.
        index: usize,
    },
    /// The trie needs more units than an offset reaches.
    TooLarge,
    /// The bytes end before the header or the units it announces.
    Truncated,
    /// The bytes do not start with [`MAGIC`].
    BadMagic,
    /// A format this code does not read.
    UnknownFormat(u32),
    /// The number of units is not a whole number of blocks.
    BadLength,
}

impl fmt::Display for VocabError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyEntries => write!(f, "a vocabulary holds at most {MAX_ENTRIES} pieces"),
            Self::EmptyKey { index } => write!(f, "piece {index} is empty"),
            Self::NulInKey { index } => write!(f, "piece {index} holds a NUL byte"),
            Self::DuplicateKey { index } => write!(f, "piece {index} is repeated"),
            Self::IdTooLarge { index } => {
                write!(f, "the id of piece {index} does not fit in 31 bits")
            }
            Self::TooLarge => write!(f, "the vocabulary's trie needs more than {MAX_UNITS} units"),
            Self::Truncated => write!(f, "the vocabulary's bytes are cut short"),
            Self::BadMagic => write!(f, "the bytes are not a vocabulary"),
            Self::UnknownFormat(v) => write!(f, "vocabulary format {v} is not one this node reads"),
            Self::BadLength => write!(f, "the vocabulary's units are not a whole number of blocks"),
        }
    }
}

impl std::error::Error for VocabError {}

/// A piece found at the start of a text: its length in bytes of the text and its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    /// Bytes of the text the piece covers (after any prefix the query adds).
    pub len: usize,
    /// The piece's id.
    pub id: u32,
}

fn label(unit: u32) -> u32 {
    unit & (VALUE_BIT | 0xFF)
}

fn offset(unit: u32) -> u32 {
    (unit >> OFFSET_SHIFT) << ((unit & FAR_OFFSET) >> 6)
}

fn encode_offset(offset: u32) -> Option<u32> {
    if offset < NEAR_OFFSET {
        Some(offset << OFFSET_SHIFT)
    } else if offset & 0xFF == 0 && (offset as usize) < MAX_UNITS {
        Some(((offset >> 8) << OFFSET_SHIFT) | FAR_OFFSET)
    } else {
        None
    }
}

/// A vocabulary over borrowed bytes.
#[derive(Debug, Clone, Copy)]
pub struct Vocab<'a> {
    units: &'a [u8],
    entries: usize,
}

impl<'a> Vocab<'a> {
    /// The vocabulary at the start of `bytes`; bytes after its units are left alone.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, VocabError> {
        let word = |at: usize| -> Result<u32, VocabError> {
            let b = bytes.get(at..at + 4).ok_or(VocabError::Truncated)?;
            Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let (format, entries, units) = (word(4)?, word(8)?, word(12)?);
        if bytes[..4] != MAGIC {
            return Err(VocabError::BadMagic);
        }
        if format != FORMAT {
            return Err(VocabError::UnknownFormat(format));
        }
        let units = units as usize;
        if units == 0 || !units.is_multiple_of(BLOCK) {
            return Err(VocabError::BadLength);
        }
        let end = HEADER + units * 4;
        let units = bytes.get(HEADER..end).ok_or(VocabError::BadLength)?;
        Ok(Self { units, entries: entries as usize })
    }

    /// The number of pieces.
    pub fn len(&self) -> usize {
        self.entries
    }

    /// Whether there are no pieces.
    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }

    /// Bytes of the vocabulary, header included.
    pub fn byte_len(&self) -> usize {
        HEADER + self.units.len()
    }

    fn unit(&self, at: u32) -> Option<u32> {
        let at = at as usize * 4;
        let b = self.units.get(at..at + 4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn root(&self) -> Option<u32> {
        self.unit(0).map(offset)
    }

    /// From the node whose children's block is at `base`, the child of `byte`: its children's base and the id of the
    /// piece it ends, if any. NUL never matches: no piece holds it, and free units carry label 0.
    fn step(&self, base: u32, byte: u8) -> Option<(u32, Option<u32>)> {
        if byte == 0 {
            return None;
        }
        let child = base ^ u32::from(byte);
        let unit = self.unit(child)?;
        if label(unit) != u32::from(byte) {
            return None;
        }
        let next = child ^ offset(unit);
        let id = if unit & HAS_VALUE != 0 {
            self.unit(next).filter(|v| v & VALUE_BIT != 0).map(|v| v & !VALUE_BIT)
        } else {
            None
        };
        Some((next, id))
    }

    /// The id of `key`, if it is a piece.
    pub fn get(&self, key: &[u8]) -> Option<u32> {
        let mut base = self.root()?;
        let mut id = None;
        for &b in key {
            (base, id) = self.step(base, b)?;
        }
        id
    }

    /// The longest piece that is `prefix` followed by a non-empty start of `text`, as WordPiece looks for one with
    /// `##` after the first piece of a word. The length is in bytes of `text`.
    pub fn longest_prefix(&self, prefix: &[u8], text: &[u8]) -> Option<Match> {
        let mut base = self.root()?;
        for &b in prefix {
            base = self.step(base, b)?.0;
        }
        let mut found = None;
        for (i, &b) in text.iter().enumerate() {
            let Some((next, id)) = self.step(base, b) else { break };
            if let Some(id) = id {
                found = Some(Match { len: i + 1, id });
            }
            base = next;
        }
        found
    }

    /// Every piece that starts `text`, from the shortest, as Unigram's lattice takes them.
    pub fn prefixes<'t>(&self, text: &'t [u8]) -> Prefixes<'a, 't> {
        Prefixes { vocab: *self, base: self.root(), text, at: 0 }
    }
}

/// The pieces that start a text, from the shortest; see [`Vocab::prefixes`].
#[derive(Debug, Clone)]
pub struct Prefixes<'a, 't> {
    vocab: Vocab<'a>,
    base: Option<u32>,
    text: &'t [u8],
    at: usize,
}

impl Iterator for Prefixes<'_, '_> {
    type Item = Match;

    fn next(&mut self) -> Option<Match> {
        while let Some(base) = self.base {
            let &b = self.text.get(self.at)?;
            self.at += 1;
            match self.vocab.step(base, b) {
                Some((next, id)) => {
                    self.base = Some(next);
                    if let Some(id) = id {
                        return Some(Match { len: self.at, id });
                    }
                }
                None => self.base = None,
            }
        }
        None
    }
}

/// The units under construction, with the free units of the open blocks in a ring.
struct Builder {
    units: Vec<u32>,
    used_base: Vec<bool>,
    next_free: Vec<u32>,
    prev_free: Vec<u32>,
    /// A free unit of the open blocks, or [`FREE`] when there is none.
    head: u32,
    /// The first open block.
    first_open: usize,
}

impl Builder {
    fn new() -> Self {
        let mut b = Self {
            units: Vec::new(),
            used_base: Vec::new(),
            next_free: Vec::new(),
            prev_free: Vec::new(),
            head: FREE,
            first_open: 0,
        };
        b.open_block();
        b.take(0);
        b
    }

    fn is_free(&self, at: u32) -> bool {
        let at = at as usize;
        at < self.units.len() && at / BLOCK >= self.first_open && self.next_free[at] != FREE
    }

    fn open_block(&mut self) {
        let start = self.units.len();
        self.units.resize(start + BLOCK, 0);
        self.used_base.resize(start + BLOCK, false);
        self.next_free.resize(start + BLOCK, FREE);
        self.prev_free.resize(start + BLOCK, FREE);
        for at in start..start + BLOCK {
            self.link(at as u32);
        }
        if self.units.len() / BLOCK - self.first_open > OPEN_BLOCKS {
            let closing = self.first_open * BLOCK;
            for at in closing..closing + BLOCK {
                if self.next_free[at] != FREE {
                    self.unlink(at as u32);
                }
            }
            self.first_open += 1;
        }
    }

    fn link(&mut self, at: u32) {
        let i = at as usize;
        if self.head == FREE {
            self.next_free[i] = at;
            self.prev_free[i] = at;
            self.head = at;
            return;
        }
        let last = self.prev_free[self.head as usize];
        self.next_free[i] = self.head;
        self.prev_free[i] = last;
        self.next_free[last as usize] = at;
        self.prev_free[self.head as usize] = at;
    }

    fn unlink(&mut self, at: u32) {
        let i = at as usize;
        let (next, prev) = (self.next_free[i], self.prev_free[i]);
        if next == at {
            self.head = FREE;
        } else {
            self.next_free[prev as usize] = next;
            self.prev_free[next as usize] = prev;
            if self.head == at {
                self.head = next;
            }
        }
        self.next_free[i] = FREE;
        self.prev_free[i] = FREE;
    }

    fn take(&mut self, at: u32) {
        self.unlink(at);
    }

    /// Whether the children of the node at `node`, of `labels`, fit at `base`.
    fn fits(&self, node: u32, base: u32, labels: &[u8]) -> bool {
        !self.used_base.get(base as usize).copied().unwrap_or(true)
            && encode_offset(node ^ base).is_some()
            && labels.iter().all(|&l| self.is_free(base ^ u32::from(l)))
    }

    /// A base for the children of the node at `node`: from the free units of the open blocks, else in a new block.
    fn find_base(&mut self, node: u32, labels: &[u8]) -> Result<u32, VocabError> {
        if self.head != FREE {
            let mut at = self.head;
            loop {
                let base = at ^ u32::from(labels[0]);
                if self.fits(node, base, labels) {
                    return Ok(base);
                }
                at = self.next_free[at as usize];
                if at == self.head {
                    break;
                }
            }
        }
        if self.units.len() + BLOCK > MAX_UNITS {
            return Err(VocabError::TooLarge);
        }
        let start = self.units.len() as u32;
        self.open_block();
        // In a new block every unit is free; the base shares the node's low byte, so the offset is a multiple of 256.
        Ok(start | (node & 0xFF))
    }

    /// Places the children of the node at `node` and returns their base.
    fn place(&mut self, node: u32, labels: &[u8]) -> Result<u32, VocabError> {
        let base = self.find_base(node, labels)?;
        let offset = encode_offset(node ^ base).ok_or(VocabError::TooLarge)?;
        self.used_base[base as usize] = true;
        self.units[node as usize] |= offset;
        for &l in labels {
            let at = base ^ u32::from(l);
            self.take(at);
            self.units[at as usize] = u32::from(l);
        }
        Ok(base)
    }
}

/// The node of the trie over `keys[lo..hi]`, whose keys share their first `depth` bytes, placed at `at`.
struct Pending {
    lo: usize,
    hi: usize,
    depth: usize,
    at: u32,
}

fn check(entries: &[(&[u8], u32)]) -> Result<Vec<usize>, VocabError> {
    if entries.len() > MAX_ENTRIES {
        return Err(VocabError::TooManyEntries);
    }
    for (index, (key, id)) in entries.iter().enumerate() {
        if key.is_empty() {
            return Err(VocabError::EmptyKey { index });
        }
        if key.contains(&0) {
            return Err(VocabError::NulInKey { index });
        }
        if id & VALUE_BIT != 0 {
            return Err(VocabError::IdTooLarge { index });
        }
    }
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|&a, &b| entries[a].0.cmp(entries[b].0).then(a.cmp(&b)));
    if let Some(w) = order.windows(2).find(|w| entries[w[0]].0 == entries[w[1]].0) {
        return Err(VocabError::DuplicateKey { index: w[1] });
    }
    Ok(order)
}

/// The vocabulary of `entries` (piece, id) as bytes, for the model file; [`Vocab::from_bytes`] reads them.
pub fn build(entries: &[(&[u8], u32)]) -> Result<Vec<u8>, VocabError> {
    let order = check(entries)?;
    let keys: Vec<(&[u8], u32)> = order.iter().map(|&i| entries[i]).collect();
    let mut b = Builder::new();
    let mut stack = vec![Pending { lo: 0, hi: keys.len(), depth: 0, at: 0 }];
    let mut labels = Vec::with_capacity(BLOCK);
    let mut children = Vec::with_capacity(BLOCK);
    while let Some(Pending { lo, hi, depth, at }) = stack.pop() {
        labels.clear();
        children.clear();
        // Sorted, the piece that ends at this node comes first.
        let ends = lo < hi && keys[lo].0.len() == depth;
        if ends {
            labels.push(0);
        }
        let mut i = if ends { lo + 1 } else { lo };
        while i < hi {
            let byte = keys[i].0[depth];
            let end = i + keys[i..hi].partition_point(|k| k.0[depth] == byte);
            labels.push(byte);
            children.push((byte, i, end));
            i = end;
        }
        if labels.is_empty() {
            continue;
        }
        let base = b.place(at, &labels)?;
        if ends {
            b.units[base as usize] = VALUE_BIT | keys[lo].1;
            b.units[at as usize] |= HAS_VALUE;
        }
        for &(byte, lo, hi) in children.iter().rev() {
            stack.push(Pending { lo, hi, depth: depth + 1, at: base ^ u32::from(byte) });
        }
    }
    let mut out = Vec::with_capacity(HEADER + b.units.len() * 4);
    out.extend_from_slice(&MAGIC);
    for word in [FORMAT, keys.len() as u32, b.units.len() as u32] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for unit in &b.units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(out)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
