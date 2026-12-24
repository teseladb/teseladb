//! CAST-128 (RFC 2144).

use super::cast5_tables::BOXES;

/// The longest key.
pub(super) const KEY: usize = 16;
/// The longest key that makes only twelve rounds.
const SHORT_KEY: usize = 10;

/// The subkeys of a key: what masks each round, and what turns it.
#[derive(Clone)]
pub(super) struct Cast5 {
    masks: [u32; 16],
    turns: [u32; 16],
    rounds: usize,
}

type Bytes = [u8; 16];

/// A step of the mixes of the schedule: the word it starts from, the bytes that choose in the boxes 5 to 8, and the box and
/// the byte of the last choice, which is always of the half that the mix reads.
struct Step(usize, [usize; 4], usize, usize);

const FORWARD: [Step; 4] = [
    Step(0, [0xD, 0xF, 0xC, 0xE], 7, 0x8),
    Step(2, [0x0, 0x2, 0x1, 0x3], 8, 0xA),
    Step(3, [0x7, 0x6, 0x5, 0x4], 5, 0x9),
    Step(1, [0xA, 0x9, 0xB, 0x8], 6, 0xB),
];

const BACK: [Step; 4] = [
    Step(2, [0x5, 0x7, 0x4, 0x6], 7, 0x0),
    Step(0, [0x0, 0x2, 0x1, 0x3], 8, 0x2),
    Step(1, [0x7, 0x6, 0x5, 0x4], 5, 0x1),
    Step(3, [0xA, 0x9, 0xB, 0x8], 6, 0x3),
];

/// The bytes that choose each group of four subkeys; the last one of each is in the boxes 5, 6, 7 and 8.
const CHOICES: [[[usize; 5]; 4]; 4] = [
    [[8, 9, 7, 6, 2], [0xA, 0xB, 5, 4, 6], [0xC, 0xD, 3, 2, 9], [0xE, 0xF, 1, 0, 0xC]],
    [[3, 2, 0xC, 0xD, 8], [1, 0, 0xE, 0xF, 0xD], [7, 6, 8, 9, 3], [5, 4, 0xA, 0xB, 7]],
    [[3, 2, 0xC, 0xD, 9], [1, 0, 0xE, 0xF, 0xC], [7, 6, 8, 9, 2], [5, 4, 0xA, 0xB, 6]],
    [[8, 9, 7, 6, 3], [0xA, 0xB, 5, 4, 7], [0xC, 0xD, 3, 2, 8], [0xE, 0xF, 1, 0, 0xD]],
];

/// What a byte chooses in a box, counted from 1.
fn pick(number: usize, byte: u8) -> u32 {
    BOXES[number - 1][usize::from(byte)]
}

/// What four bytes choose in the boxes 5 to 8.
fn choose(from: &Bytes, at: [usize; 4]) -> u32 {
    at.iter().zip(5..).fold(0, |word, (i, number)| word ^ pick(number, from[*i]))
}

fn mix(from: &Bytes, steps: &[Step; 4]) -> Bytes {
    let mut to = [0; 16];
    for (i, Step(word, at, last, byte)) in steps.iter().enumerate() {
        // The first word is made of the half that is read, and the others of the one being made.
        let chosen = choose(if i == 0 { from } else { &to }, *at) ^ pick(*last, from[*byte]);
        let word = from.as_chunks::<4>().0[*word];
        to.as_chunks_mut::<4>().0[i] = (u32::from_be_bytes(word) ^ chosen).to_be_bytes();
    }
    to
}

impl Cast5 {
    /// The subkeys of a key of up to 16 bytes.
    pub(super) fn new(key: &[u8]) -> Cast5 {
        let mut x = [0; KEY];
        x[..key.len()].copy_from_slice(key);
        let mut made = [0; 32];
        for (i, group) in made.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            x = mix(&x, if i % 2 == 0 { &FORWARD } else { &BACK });
            for (j, [a, b, c, d, e]) in CHOICES[i % 4].into_iter().enumerate() {
                group[j] = choose(&x, [a, b, c, d]) ^ pick(5 + j, x[e]);
            }
        }
        let (mut masks, mut turns) = ([0; 16], [0; 16]);
        masks.copy_from_slice(&made[..16]);
        turns.copy_from_slice(&made[16..]);
        Cast5 { masks, turns, rounds: if key.len() <= SHORT_KEY { 12 } else { 16 } }
    }

    fn round(&self, i: usize, half: u32) -> u32 {
        let (mask, turn) = (self.masks[i], self.turns[i] & 31);
        let mixed = match i % 3 {
            0 => mask.wrapping_add(half),
            1 => mask ^ half,
            _ => mask.wrapping_sub(half),
        };
        let [a, b, c, d] = mixed.rotate_left(turn).to_be_bytes();
        let (a, b, c, d) = (pick(1, a), pick(2, b), pick(3, c), pick(4, d));
        match i % 3 {
            0 => (a ^ b).wrapping_sub(c).wrapping_add(d),
            1 => a.wrapping_sub(b).wrapping_add(c) ^ d,
            _ => (a.wrapping_add(b) ^ c).wrapping_sub(d),
        }
    }

    /// Encrypts the halves of a block.
    pub(super) fn encrypt(&self, l: u32, r: u32) -> (u32, u32) {
        let step = |(l, r), i| (r, l ^ self.round(i, r));
        let (l, r) = (0..self.rounds).fold((l, r), step);
        (r, l)
    }

    /// Decrypts them.
    pub(super) fn decrypt(&self, l: u32, r: u32) -> (u32, u32) {
        let step = |(l, r), i| (r, l ^ self.round(i, r));
        let (l, r) = (0..self.rounds).rev().fold((l, r), step);
        (r, l)
    }
}
