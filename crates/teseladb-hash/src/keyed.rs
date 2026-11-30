//! A 64-bit hash with a seed, for hash tables and for spreading rows over partitions (D-201).
//!
//! It is not cryptographic. What it gives is speed and a result that depends on a seed its caller keeps: whoever
//! sends the keys does not know the seed, so they cannot choose keys that land together.
//!
//! Each step multiplies two 64-bit words into 128 bits and joins the two halves of the product with XOR. One such
//! step lets the high bits of its input reach few of the low bits of its output, so every input goes through two.

/// The increment of the sequence the keys are derived with: the odd number nearest to 2^64 over the golden ratio.
const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;
/// The multipliers that finish each value of that sequence.
const FINISH: [u64; 2] = [0xbf58_476d_1ce4_e5b9, 0x94d0_49bb_1331_11eb];

/// A hash that depends on a seed. Two of the same seed give the same hash for the same input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keyed {
    keys: [u64; 4],
}

/// The 128-bit product of two words, its halves joined with XOR.
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the low and the high half of the product are taken apart on purpose"
)]
fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    (product as u64) ^ ((product >> u64::BITS) as u64)
}

/// The two halves of sixteen bytes, as words.
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the low and the high half of the sixteen bytes are taken apart on purpose"
)]
fn halves(bytes: [u8; 16]) -> (u64, u64) {
    let both = u128::from_le_bytes(bytes);
    (both as u64, (both >> u64::BITS) as u64)
}

/// The length of an input as a word. A length is never wider than the 64 bits of a word on the node's platforms.
#[inline]
fn length(data: &[u8]) -> u64 {
    data.len() as u64
}

impl Keyed {
    /// The hash of a seed.
    #[must_use]
    pub const fn new(seed: u64) -> Keyed {
        let mut state = seed;
        let mut keys = [0; 4];
        let mut place = 0;
        // A loop a constant can run: a table whose seed is fixed has its keys when the program is built.
        while place < keys.len() {
            state = state.wrapping_add(GOLDEN);
            let mut key = state;
            key = (key ^ (key >> 30)).wrapping_mul(FINISH[0]);
            key = (key ^ (key >> 27)).wrapping_mul(FINISH[1]);
            // A multiplier must be odd, or the low bit of what it multiplies would be lost.
            keys[place] = (key ^ (key >> 31)) | 1;
            place += 1;
        }
        Keyed { keys }
    }

    /// A hasher that starts from the hash of what came before: the columns of a key before the one it is fed.
    #[inline]
    #[must_use]
    pub const fn hasher_from(&self, before: u64) -> KeyedHasher {
        KeyedHasher { keyed: *self, state: before, waiting: 0, waiting_bits: 0 }
    }

    /// The hash of a word.
    #[inline]
    #[must_use]
    pub fn word(&self, value: u64) -> u64 {
        let [k0, k1, k2, k3] = self.keys;
        fold(fold(value ^ k0, k1) ^ k2, k3)
    }

    /// The hash of two words in their order: the way a key of several columns is hashed, the hash of the columns
    /// before as the first and the next column as the second.
    #[inline]
    #[must_use]
    pub fn pair(&self, first: u64, second: u64) -> u64 {
        let [k0, k1, k2, k3] = self.keys;
        fold(fold(first ^ k0, second ^ k1) ^ k2, k3)
    }

    /// The hash of a run of bytes. Its length is part of the hash.
    #[must_use]
    pub fn bytes(&self, data: &[u8]) -> u64 {
        let [k0, k1, k2, k3] = self.keys;
        let mut state = k2 ^ length(data);
        let mut rest = data;
        // Sixteen bytes at a time, and the last one to sixteen bytes apart, to end every input the same way.
        while let Some((chunk, after)) = rest.split_first_chunk::<16>() {
            if after.is_empty() {
                break;
            }
            let (low, high) = halves(*chunk);
            state = fold(low ^ k0, high ^ state);
            rest = after;
        }
        let (low, high) = Self::last(data);
        state = fold(low ^ k1, high ^ state);
        fold(state ^ length(data), k3)
    }

    /// The last bytes of an input as two words: its last sixteen bytes when it has them, which may repeat bytes
    /// already hashed, and otherwise every byte it has.
    #[inline]
    fn last(data: &[u8]) -> (u64, u64) {
        if let Some(chunk) = data.last_chunk::<16>() {
            return halves(*chunk);
        }
        if let (Some(first), Some(last)) = (data.first_chunk::<8>(), data.last_chunk::<8>()) {
            return (u64::from_le_bytes(*first), u64::from_le_bytes(*last));
        }
        if let (Some(first), Some(last)) = (data.first_chunk::<4>(), data.last_chunk::<4>()) {
            return (u64::from(u32::from_le_bytes(*first)), u64::from(u32::from_le_bytes(*last)));
        }
        match data {
            [] => (0, 0),
            [first, .., last] => {
                (u64::from(*first), u64::from(data[data.len() / 2]) << 8 | u64::from(*last))
            }
            [only] => (u64::from(*only), u64::from(*only) << 8 | u64::from(*only)),
        }
    }
}

/// The hash of a value fed piece by piece, as the standard collections and the hashing of a column feed theirs.
///
/// It is the hash of a table, which asks it for every row. The numbers a value feeds wait together, up to 128 bits
/// of them, and go through one step for each word when the hash is asked for or when the next would not fit. A run
/// of bytes goes through one step for each sixteen bytes, on two lanes when it is longer than that. How many bits
/// waited and how long a run was are in the hash. The hash ends with one step more, as the functions of [`Keyed`]
/// end: with one step, the hashes of keys that follow one another lie on a lattice, and a table's bucket and its
/// mark, or a sketch's register and its count of zeros, say much of each other.
#[derive(Debug, Clone, Copy)]
pub struct KeyedHasher {
    keyed: Keyed,
    state: u64,
    /// The numbers that wait for their step, the first in the low bits.
    waiting: u128,
    /// How many bits of `waiting` are numbers.
    waiting_bits: u32,
}

/// A run of up to sixteen bytes as two words, with reads of a fixed size and no shift that depends on the
/// length: a copy of as many bytes as the run has would cost a call for each run. A run of up to eight bytes is
/// one word, and the second is zero. The reads of a run share bytes when its length is not that of the reads, so
/// the same bytes may be in the words twice; with the length of the run, which goes into the step, the words
/// still say which run it is.
#[inline]
fn short_words(data: &[u8]) -> (u64, u64) {
    if let (Some(first), Some(last)) = (data.first_chunk::<8>(), data.last_chunk::<8>()) {
        // Eight bytes are one word: read twice they would be multiplied by themselves.
        let high = if data.len() > 8 { u64::from_le_bytes(*last) } else { 0 };
        return (u64::from_le_bytes(*first), high);
    }
    if let (Some(first), Some(last)) = (data.first_chunk::<4>(), data.last_chunk::<4>()) {
        return (
            u64::from(u32::from_le_bytes(*first)) | (u64::from(u32::from_le_bytes(*last)) << 32),
            0,
        );
    }
    match data {
        [] => (0, 0),
        [first, .., last] => (
            u64::from(*first) | (u64::from(data[data.len() / 2]) << 8) | (u64::from(*last) << 16),
            0,
        ),
        [only] => (u64::from(*only), 0),
    }
}

/// The state after a run of over sixteen bytes. Apart from the hasher: a function this long inside it would keep
/// the step of a short run, which is what most rows are, from being laid into the loop that hashes a column.
///
/// The keys come one by one, in registers: a reference to the hasher or an array of them would keep them in
/// memory, and with it every step of a short run would store its keys and read them back.
#[inline(never)]
fn long_run(k0: u64, k1: u64, k2: u64, k3: u64, state: u64, bytes: &[u8]) -> u64 {
    // Two lanes, thirty-two bytes a round: one multiplication does not wait for the other.
    let (mut first, mut second) = (state ^ k2, state.rotate_left(32) ^ k3 ^ length(bytes));
    let mut rest = bytes;
    while rest.len() > 32 {
        let (chunk, after) = rest.split_at(32);
        let (head, tail) = chunk.split_at(16);
        let (a, b) = halves(*head.first_chunk::<16>().unwrap_or(&[0; 16]));
        let (c, d) = halves(*tail.first_chunk::<16>().unwrap_or(&[0; 16]));
        first = fold(a ^ k0, b ^ first);
        second = fold(c ^ k1, d ^ second);
        rest = after;
    }
    // The end of the whole run: sixteen bytes that reach where the rounds stopped and its last sixteen. They
    // share bytes when under thirty-two were left, and repeat some the rounds took when under sixteen were.
    let end = &bytes[bytes.len().saturating_sub(32)..];
    let (a, b) = halves(*end.first_chunk::<16>().unwrap_or(&[0; 16]));
    let (c, d) = halves(*end.last_chunk::<16>().unwrap_or(&[0; 16]));
    first = fold(a ^ k0, b ^ first);
    second = fold(c ^ k1, d ^ second);
    first ^ second.rotate_left(29)
}

/// A count of bits or of bytes in the high byte of a word, where it meets no value of a short input.
#[inline]
const fn marked(count: u64) -> u64 {
    count << 56
}

/// The state after numbers that waited, under two keys. Each word of them goes through a step of its own,
/// multiplied by a key and never by the other word: two words that vary little would spread badly as the two
/// sides of one multiplication.
///
/// The last word goes through one step more, under the keys the other way round. A step multiplies what it is given
/// by a constant, and that puts words that follow one another on a lattice: the low bits of the hash say much of its
/// high bits, so a table's bucket depends on its mark and a sketch's register on its count of zeros (025, lane B:
/// 10,000 consecutive numbers under the seed 1 counted as 10,843). The hash of a step of the word is no longer on
/// a lattice, and its second step spreads it. A number of up to 64 bits takes two steps, more takes three.
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    reason = "the low and the high half of what waits are taken apart on purpose"
)]
fn stepped(state: u64, waiting: u128, bits: u32, low_key: u64, high_key: u64) -> u64 {
    let (low, high) = (waiting as u64, (waiting >> u64::BITS) as u64);
    let mut mixed = fold(low ^ state ^ low_key, high_key ^ marked(u64::from(bits)));
    if bits > u64::BITS {
        mixed = fold(high ^ mixed ^ high_key, low_key | 1);
    }
    fold(mixed ^ low_key, high_key | 1)
}

/// The state with the numbers that waited in it, before a run of bytes. Up to 64 bits of them go in as they are,
/// with their count, and the step of the run mixes them; more go through a step of their own.
///
/// Apart from the hasher, and given its parts and not the hasher: a run seldom comes after numbers, so the code
/// of this would only make the hasher longer to lay into its callers, and a function that took the hasher would
/// keep it in memory.
#[cold]
#[inline(never)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "at most 64 bits wait in that branch, so the high half is empty"
)]
fn settled(low_key: u64, high_key: u64, state: u64, waiting: u128, bits: u32) -> u64 {
    if bits > u64::BITS {
        return stepped(state, waiting, bits, low_key, high_key);
    }
    state ^ (waiting as u64) ^ GOLDEN.wrapping_mul(u64::from(bits))
}

/// The state after the numbers that waited, to make room for the next. Apart from the hasher as `settled` is: a
/// value seldom feeds more than 128 bits of numbers.
#[cold]
#[inline(never)]
fn made_room(low_key: u64, high_key: u64, state: u64, waiting: u128, bits: u32) -> u64 {
    stepped(state, waiting, bits, low_key, high_key)
}

impl KeyedHasher {
    /// Takes a number of so many bits. Always laid into its caller, as is everything else a value goes through
    /// here: a hasher made and fed at once lives in registers, where what waits is known when the code is built.
    #[expect(
        clippy::inline_always,
        reason = "measured: left to the compiler it stays apart where a column is hashed, and each row pays a call"
    )]
    #[inline(always)]
    fn number(&mut self, value: u128, bits: u32) {
        if self.waiting_bits + bits > u128::BITS {
            let [k0, k1, _, _] = self.keyed.keys;
            self.state = made_room(k0, k1, self.state, self.waiting, self.waiting_bits);
            self.waiting = value;
            self.waiting_bits = bits;
        } else {
            self.waiting |= value << self.waiting_bits;
            self.waiting_bits += bits;
        }
    }

    /// Puts the numbers that wait into the state before a run of bytes.
    #[expect(
        clippy::inline_always,
        reason = "measured: left to the compiler it stays apart where a column is hashed, and each row pays a call"
    )]
    #[inline(always)]
    fn settle(&mut self) {
        if self.waiting_bits != 0 {
            let [k0, k1, _, _] = self.keyed.keys;
            self.state = settled(k0, k1, self.state, self.waiting, self.waiting_bits);
            self.waiting = 0;
            self.waiting_bits = 0;
        }
    }
}

impl std::hash::BuildHasher for Keyed {
    type Hasher = KeyedHasher;

    #[inline]
    fn build_hasher(&self) -> KeyedHasher {
        self.hasher_from(0)
    }
}

impl std::hash::Hasher for KeyedHasher {
    #[expect(
        clippy::inline_always,
        reason = "measured: left to the compiler it stays apart where a column is hashed, and each row pays a call"
    )]
    #[inline(always)]
    fn finish(&self) -> u64 {
        let [_, _, k2, k3] = self.keyed.keys;
        if self.waiting_bits == 0 {
            // The state after a run of bytes is a step of its last word: one step more takes it off the lattice a
            // step puts words that follow one another on, as `stepped` does for numbers.
            return fold(self.state ^ k2, k3 | 1);
        }
        stepped(self.state, self.waiting, self.waiting_bits, k2, k3)
    }

    #[expect(
        clippy::inline_always,
        reason = "measured: left to the compiler it stays apart where a column is hashed, and each row pays a call"
    )]
    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        self.settle();
        let [k0, k1, _, _] = self.keyed.keys;
        let count = length(bytes);
        if bytes.len() <= 16 {
            // A run of up to eight bytes is one word, and a longer one is two that meet in one multiplication,
            // each against a key.
            let (low, high) = short_words(bytes);
            self.state = fold(low ^ self.state ^ k0, high ^ k1 ^ marked(count));
            return;
        }
        let [_, _, k2, k3] = self.keyed.keys;
        self.state = long_run(k0, k1, k2, k3, self.state, bytes);
    }

    #[expect(
        clippy::inline_always,
        reason = "measured: left to the compiler it stays apart where a column is hashed, and each row pays a call"
    )]
    #[inline(always)]
    fn write_u8(&mut self, value: u8) {
        self.number(u128::from(value), u8::BITS);
    }

    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.number(u128::from(value), u16::BITS);
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.number(u128::from(value), u32::BITS);
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.number(u128::from(value), u64::BITS);
    }

    /// A wide number is one value: its two halves meet in one multiplication, each against a key.
    #[inline]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the low and the high half of the wide number are taken apart on purpose"
    )]
    fn write_u128(&mut self, value: u128) {
        self.settle();
        let [k0, k1, _, _] = self.keyed.keys;
        let (low, high) = (value as u64, (value >> u64::BITS) as u64);
        self.state = fold(low ^ self.state ^ k0, high ^ k1 ^ marked(u64::from(u128::BITS)));
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        // A size is never wider than the 64 bits of a word on the node's platforms.
        self.number(value as u128, u64::BITS);
    }
}
