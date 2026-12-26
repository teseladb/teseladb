//! The bytes of a file kept in memory: blocks taken when something is written in them, and zeros where nothing was.
//!
//! A log reserves its files whole and a table grows write after write. In one buffer a reservation took and zeroed all
//! its bytes at once, and a file that grew was copied every time it outgrew the buffer.

use std::ops::Range;

/// Bytes of a block, what a file takes at a time.
const BLOCK: usize = 64 << 10;

/// What a block that is not there reads as.
static ZEROS: [u8; BLOCK] = [0; BLOCK];

/// The contents of a file (see the module documentation).
#[derive(Clone, Debug, Default)]
pub(crate) struct Sparse {
    /// Its blocks in order, as many as its length asks for; one nothing was written in is not there.
    blocks: Vec<Option<Box<[u8]>>>,
    /// Its length in bytes. What its last block holds past it is zeros.
    len: usize,
}

/// The parts of `range` that lie in each block: the block, and where in it.
fn parts(range: Range<usize>) -> impl Iterator<Item = (usize, Range<usize>)> {
    let mut at = range.start;
    std::iter::from_fn(move || {
        if at >= range.end {
            return None;
        }
        let from = at % BLOCK;
        let to = BLOCK.min(from + range.end - at);
        let block = at / BLOCK;
        at += to - from;
        Some((block, from..to))
    })
}

impl Sparse {
    /// `len` zeros.
    pub(crate) fn zeros(len: usize) -> Sparse {
        Sparse { blocks: vec![None; len.div_ceil(BLOCK)], len }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Cuts the contents to `len`, or grows them to it with zeros.
    pub(crate) fn set_len(&mut self, len: usize) {
        self.blocks.resize(len.div_ceil(BLOCK), None);
        // Zeros, should it grow again.
        if let Some(Some(last)) = self.blocks.last_mut()
            && len < self.len
            && !len.is_multiple_of(BLOCK)
        {
            last[len % BLOCK..].fill(0);
        }
        self.len = len;
    }

    /// Writes `bytes` at `at`, growing the contents when they end past them.
    pub(crate) fn write(&mut self, at: usize, bytes: &[u8]) {
        let end = at + bytes.len();
        if end > self.len {
            self.set_len(end);
        }
        let mut rest = bytes;
        for (block, part) in parts(at..end) {
            let (now, later) = rest.split_at(part.len());
            rest = later;
            // A log writes zeros over the whole of a file it makes ahead: they are there already.
            if self.blocks[block].is_some() || *now != ZEROS[part.clone()] {
                self.taken(block)[part].copy_from_slice(now);
            }
        }
    }

    /// Puts zeros in `range`, which lies in the contents.
    pub(crate) fn write_zeros(&mut self, range: Range<usize>) {
        for (block, part) in parts(range) {
            if let Some(bytes) = &mut self.blocks[block] {
                bytes[part].fill(0);
            }
        }
    }

    /// The bytes of `range`, which lies in the contents.
    pub(crate) fn read(&self, range: Range<usize>) -> Vec<u8> {
        let mut out = Vec::with_capacity(range.len());
        for (block, part) in parts(range) {
            match &self.blocks[block] {
                Some(bytes) => out.extend_from_slice(&bytes[part]),
                None => out.extend_from_slice(&ZEROS[part]),
            }
        }
        out
    }

    /// Whether nothing was written in the blocks of `range`, whose bytes are then zeros.
    pub(crate) fn is_blank(&self, range: Range<usize>) -> bool {
        parts(range).all(|(block, _)| self.blocks[block].is_none())
    }

    /// Flips the bits of the byte at `at`, which lies in the contents.
    pub(crate) fn flip(&mut self, at: usize) {
        self.taken(at / BLOCK)[at % BLOCK] ^= 0xff;
    }

    /// Block `block`, taken now if nothing was written in it.
    fn taken(&mut self, block: usize) -> &mut [u8] {
        self.blocks[block].get_or_insert_with(|| vec![0; BLOCK].into_boxed_slice())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_types::Rng;

    /// A place from 0 to `most`, near a block's edge half of the time.
    fn place(rng: &mut Rng, most: usize) -> usize {
        let at = rng.below(most + 1);
        if rng.chance(0.5) {
            return at;
        }
        (at / BLOCK * BLOCK + rng.below(5)).saturating_sub(2).min(most)
    }

    #[test]
    fn it_holds_what_one_buffer_would() {
        let most = 5 * BLOCK;
        for seed in 0..20 {
            let mut rng = Rng::new(seed);
            let start = place(&mut rng, most);
            let (mut sparse, mut buffer) = (Sparse::zeros(start), vec![0_u8; start]);
            for step in 0..300_u32 {
                let (a, b) = (place(&mut rng, most), place(&mut rng, most));
                let (lo, hi) = (a.min(b), a.max(b));
                let inside = lo.min(buffer.len())..hi.min(buffer.len());
                match rng.below(6) {
                    0 | 1 => {
                        let byte = u8::try_from(step % 255).expect("a byte") + 1;
                        let bytes = vec![byte; hi - lo];
                        if buffer.len() < hi {
                            buffer.resize(hi, 0);
                        }
                        buffer[lo..hi].copy_from_slice(&bytes);
                        sparse.write(lo, &bytes);
                    }
                    2 => {
                        buffer.resize(lo, 0);
                        sparse.set_len(lo);
                    }
                    3 => {
                        buffer[inside.clone()].fill(0);
                        sparse.write_zeros(inside);
                    }
                    4 if !buffer.is_empty() => {
                        let at = lo.min(buffer.len() - 1);
                        buffer[at] ^= 0xff;
                        sparse.flip(at);
                    }
                    _ => {
                        assert_eq!(sparse.read(inside.clone()), buffer[inside.clone()]);
                        if sparse.is_blank(inside.clone()) {
                            assert!(buffer[inside].iter().all(|b| *b == 0));
                        }
                    }
                }
                assert_eq!(sparse.len(), buffer.len());
            }
            assert_eq!(sparse.read(0..sparse.len()), buffer, "seed {seed}");
        }
    }

    #[test]
    fn a_block_is_taken_when_it_is_written() {
        let mut s = Sparse::zeros(3 * BLOCK);
        assert!(s.is_blank(0..3 * BLOCK));
        s.write(BLOCK + 1, b"x");
        assert!(s.is_blank(0..BLOCK) && s.is_blank(2 * BLOCK..3 * BLOCK));
        assert!(!s.is_blank(BLOCK..BLOCK + 1));
        // Zeros over blocks that are not there take none.
        s.write_zeros(0..3 * BLOCK);
        s.write(0, &vec![0; 3 * BLOCK]);
        assert!(s.is_blank(0..BLOCK) && !s.is_blank(BLOCK..BLOCK + 1));
        assert_eq!(s.read(BLOCK..BLOCK + 3), [0; 3]);
    }
}
