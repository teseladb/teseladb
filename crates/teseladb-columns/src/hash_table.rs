//! The hash table of the SQL (025 FR-011): the one the aggregation, the join and the builders of dictionaries
//! keep their entries in.
//!
//! It keeps small values, such as the number of a group, under a 64-bit hash its user computes with the seed of
//! the statement (`teseladb_hash::Keyed`). Whether a kept value is the one looked for is also said by its user,
//! whose keys live in columns. Nothing is ever taken out of it.
//!
//! The slots are in blocks of eight, each block with a control word of one byte for each slot: zero for an empty
//! slot, and for a taken one its high bit and seven bits of the hash. A search compares the whole word at once and
//! looks only at the slots whose byte agrees; a block with an empty slot ends it. Memory that comes zeroed is
//! therefore an empty table.
//!
//! When it fills, a table of twice the blocks is reserved and each insertion moves a stretch of blocks from the
//! old one to it, so no step of an operator moves the whole table (FR-027). Until the old one is moved a search
//! looks in both.

use std::cell::Cell;
use std::fmt;
use std::mem::MaybeUninit;
use std::ops::Range;

use teseladb_hash::Keyed;

/// The seed of a thread that was given none: that of every thread of the node, whose plans, errors and results must
/// be the same at every run (025 FR-007).
const DEFAULT_SEED: u64 = 0x7e5e_1adb_c01a_55ed;

thread_local! {
    /// The seed of the tables of this thread that no statement owns.
    static THREAD_SEED: Cell<u64> = const { Cell::new(DEFAULT_SEED) };
}

/// Gives this thread the seed of its tables that no statement owns: those a builder of a dictionary keeps while
/// it builds, and the standard maps and sets of the SQL crates ([`DefaultHashBuilder`]). The node never calls it:
/// every thread keeps the same fixed seed, so a map whose order reaches a plan, an error or a result walks the same
/// on every node, shard and run (025 FR-007). A test calls it to check that nothing depends on the seed; giving the
/// shards different seeds would first need every walk of such a map that reaches output to be made independent of
/// its order.
pub fn set_thread_seed(seed: u64) {
    THREAD_SEED.set(seed);
}

/// The hash of the tables of this thread that no statement owns.
#[must_use]
pub fn thread_keyed() -> Keyed {
    Keyed::new(THREAD_SEED.get())
}

/// The hasher a standard map or set of the SQL crates has when it names no other (025 FR-007, FR-011, D-201): the
/// node's hash with the seed of its thread, never the standard library's randomly seeded one, so that nothing
/// depends on a seed drawn at random and whoever writes a statement cannot choose keys that land together.
#[derive(Debug, Clone, Copy)]
pub struct DefaultHashBuilder(Keyed);

impl Default for DefaultHashBuilder {
    fn default() -> Self {
        Self(thread_keyed())
    }
}

impl std::hash::BuildHasher for DefaultHashBuilder {
    type Hasher = teseladb_hash::KeyedHasher;

    #[inline]
    fn build_hasher(&self) -> teseladb_hash::KeyedHasher {
        std::hash::BuildHasher::build_hasher(&self.0)
    }
}

/// The standard map with the hasher of the node.
pub type HashMap<K, V, S = DefaultHashBuilder> = std::collections::HashMap<K, V, S>;
/// The standard set with the hasher of the node.
pub type HashSet<T, S = DefaultHashBuilder> = std::collections::HashSet<T, S>;

/// The blocks an insertion moves from a table that is being left to the one that replaces it.
pub const GROWTH_STRETCH: usize = 8;

/// The slots of a block, one for each byte of its control word.
const BLOCK_SLOTS: usize = 8;
/// The slots of a block that may be taken before the table grows, on average: seven of eight, so that a search
/// meets an empty slot soon.
const BLOCK_LOAD: usize = 7;
/// The bits of a hash that go into the control byte of its slot; the bits above them say where its search starts.
const MARK_BITS: u32 = 7;
/// The low and the high bit of each byte of a control word.
const LOW_BITS: u64 = 0x0101_0101_0101_0101;
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;

/// The control byte of a taken slot, in the low byte of a word: seven bits of its hash under the bit that says
/// it is taken.
#[inline]
fn mark(hash: u64) -> u64 {
    (hash & ((1 << MARK_BITS) - 1)) | (1 << MARK_BITS)
}

/// The slots of a control word whose byte may be `mark`, as the high bit of each such byte. Every slot with that
/// byte is among them, and the only other bytes that can be are those that differ from it in their low bit: an
/// empty slot never is, because zero differs from a mark in its high bit.
#[inline]
fn candidates(control: u64, mark: u64) -> u64 {
    let differences = control ^ (LOW_BITS * mark);
    differences.wrapping_sub(LOW_BITS) & !differences & HIGH_BITS
}

/// The empty slots of a control word, as the high bit of each of their bytes.
#[inline]
fn empties(control: u64) -> u64 {
    !control & HIGH_BITS
}

/// The slots a word of high bits names, the lowest first.
#[inline]
fn slots_of(mut bits: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        (bits != 0).then(|| {
            let slot = bits.trailing_zeros() as usize / BLOCK_SLOTS;
            bits &= bits - 1;
            slot
        })
    })
}

/// The bytes of a line of the processor's cache.
const CACHE_LINE: usize = 64;

/// Asks the processor to bring the line of memory at `place` to its cache, without waiting for it: `_mm_prefetch`
/// on x86_64 and `prfm pldl1keep` on aarch64, as `teseladb_keys::prefetch` does for the walks over keys, and
/// nothing on other targets nor under Miri, which runs no assembly.
#[inline(always)]
pub fn prefetch<P>(place: *const P) {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        // SAFETY: a prefetch reads nothing the program sees and never faults, whatever the address. SSE, which
        // has the instruction, is part of every x86_64 target.
        unsafe { _mm_prefetch::<{ _MM_HINT_T0 }>(place.cast::<i8>()) }
    }
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    {
        // SAFETY: `prfm` is a hint: it loads a line of the cache, writes no register, memory or flag and never
        // faults, whatever the address. The options say so to the compiler: no stack, flags kept, memory only
        // read.
        unsafe {
            std::arch::asm!(
                "prfm pldl1keep, [{0}]",
                in(reg) place,
                options(nostack, preserves_flags, readonly)
            );
        }
    }
    #[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    let _ = place;
}

/// One allocation of the table: a power of two of blocks.
struct Blocks<T> {
    /// The control word of each block.
    control: Vec<u64>,
    /// The slots, eight for each block: the hash of an entry and its value. A slot is written when its control
    /// byte is.
    slots: Box<[MaybeUninit<(u64, T)>]>,
}

impl<T: Copy> Blocks<T> {
    fn new(blocks: usize) -> Self {
        debug_assert!(blocks.is_power_of_two());
        Self { control: vec![0; blocks], slots: Box::new_uninit_slice(blocks * BLOCK_SLOTS) }
    }

    /// The entries the blocks hold before the table grows.
    fn limit(&self) -> usize {
        self.control.len() * BLOCK_LOAD
    }

    fn bytes(&self) -> usize {
        size_of_val(self.control.as_slice()) + size_of_val(&*self.slots)
    }

    /// The block the search of a hash starts at.
    #[inline]
    fn home(&self, hash: u64) -> usize {
        (hash >> MARK_BITS) as usize & (self.control.len() - 1)
    }

    /// The entry of a slot whose control byte says it is taken.
    #[inline]
    fn entry(&self, slot: usize) -> &(u64, T) {
        debug_assert!(
            self.control[slot / BLOCK_SLOTS] >> (slot % BLOCK_SLOTS * 8) & (1 << MARK_BITS) != 0
        );
        // SAFETY: every caller takes the slot from the control words, among those whose byte has its high bit
        // set, and `place` sets that bit only as it writes the slot.
        unsafe { self.slots[slot].assume_init_ref() }
    }

    /// As [`Self::entry`], to change the value.
    #[inline]
    fn entry_mut(&mut self, slot: usize) -> &mut (u64, T) {
        debug_assert!(
            self.control[slot / BLOCK_SLOTS] >> (slot % BLOCK_SLOTS * 8) & (1 << MARK_BITS) != 0
        );
        // SAFETY: as in `entry`.
        unsafe { self.slots[slot].assume_init_mut() }
    }

    /// The slot of the entry with this hash that `is_match` accepts.
    #[inline]
    fn locate(&self, hash: u64, is_match: &mut impl FnMut(&T) -> bool) -> Option<usize> {
        let mark = mark(hash);
        let mut block = self.home(hash);
        loop {
            let control = self.control[block];
            for within in slots_of(candidates(control, mark)) {
                let slot = block * BLOCK_SLOTS + within;
                let (kept, value) = self.entry(slot);
                if *kept == hash && is_match(value) {
                    return Some(slot);
                }
            }
            // Nothing is ever taken out, so an entry is never past an empty slot of the blocks its search
            // crosses; and the load leaves an empty slot somewhere, so the search ends.
            if empties(control) != 0 {
                return None;
            }
            block = (block + 1) & (self.control.len() - 1);
        }
    }

    /// Writes an entry in the first empty slot from the block of its hash, and gives the slot.
    #[inline]
    fn place(&mut self, hash: u64, value: T) -> usize {
        let mut block = self.home(hash);
        loop {
            if let Some(within) = slots_of(empties(self.control[block])).next() {
                let slot = block * BLOCK_SLOTS + within;
                self.slots[slot].write((hash, value));
                self.control[block] |= mark(hash) << (within * 8);
                return slot;
            }
            block = (block + 1) & (self.control.len() - 1);
        }
    }

    /// The entries of a range of blocks.
    fn entries(&self, blocks: Range<usize>) -> impl Iterator<Item = (u64, &T)> {
        blocks
            .flat_map(|block| {
                slots_of(self.control[block] & HIGH_BITS)
                    .map(move |within| block * BLOCK_SLOTS + within)
            })
            .map(|slot| {
                let (hash, value) = self.entry(slot);
                (*hash, value)
            })
    }
}

/// A table of values kept under the hash their user gives. See the module for how it is laid out and grows.
pub struct HashTable<T> {
    /// Where an insertion goes.
    current: Blocks<T>,
    /// The table being left while it grows: its blocks from `moved` on are still to move.
    old: Option<Blocks<T>>,
    moved: usize,
    /// The entries of the table, in either allocation.
    len: usize,
}

/// What a table has under a hash for a key: the value kept for it, or the place to keep one.
pub enum Entry<'a, T> {
    /// The value kept.
    Occupied(&'a mut T),
    /// The place for a value.
    Vacant(VacantEntry<'a, T>),
}

/// The place of a table for a value that is not in it.
pub struct VacantEntry<'a, T> {
    table: &'a mut HashTable<T>,
    hash: u64,
}

impl<'a, T: Copy> VacantEntry<'a, T> {
    /// Keeps a value in the place.
    #[inline]
    pub fn insert(self, value: T) -> &'a mut T {
        self.table.insert(self.hash, value)
    }
}

impl<'a, T: Copy> Entry<'a, T> {
    /// The value kept, or `value`, kept now.
    #[inline]
    pub fn or_insert(self, value: T) -> &'a mut T {
        self.or_insert_with(|| value)
    }

    /// The value kept, or the one `make` gives, kept now.
    #[inline]
    pub fn or_insert_with(self, make: impl FnOnce() -> T) -> &'a mut T {
        match self {
            Self::Occupied(value) => value,
            Self::Vacant(place) => place.insert(make()),
        }
    }
}

impl<T: Copy> Default for HashTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> fmt::Debug for HashTable<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HashTable")
            .field("len", &self.len)
            .field("blocks", &self.current.control.len())
            .field("pending_blocks", &self.pending_blocks())
            .finish()
    }
}

impl<T: Copy> HashTable<T> {
    /// An empty table, of one block.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    /// An empty table that holds `entries` without growing.
    #[must_use]
    pub fn with_capacity(entries: usize) -> Self {
        let blocks = entries.div_ceil(BLOCK_LOAD).max(1).next_power_of_two();
        Self { current: Blocks::new(blocks), old: None, moved: 0, len: 0 }
    }

    /// The entries of the table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the table has no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The entries the table holds before it grows again.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.current.limit()
    }

    /// Leaves the table with no entry and with the room it has. It writes every control word: it is for a table
    /// that is done with, as a builder's when it is finished, and not for a step of an operator.
    pub fn clear(&mut self) {
        self.old = None;
        self.moved = 0;
        self.len = 0;
        self.current.control.fill(0);
    }

    /// The bytes the table has reserved: while it grows, those of the two allocations.
    #[must_use]
    pub fn allocated_bytes(&self) -> usize {
        self.current.bytes() + self.old.as_ref().map_or(0, Blocks::bytes)
    }

    /// Whether the table is moving its entries to a larger allocation.
    #[must_use]
    pub fn is_growing(&self) -> bool {
        self.old.is_some()
    }

    /// The blocks of the allocation being left that are still to move.
    #[must_use]
    pub fn pending_blocks(&self) -> usize {
        self.old.as_ref().map_or(0, |old| old.control.len() - self.moved)
    }

    /// Asks the processor for what a search of `hash` reads first, the control word of the block of the hash and
    /// the first slots of the block, without waiting for them. Whoever knows the hashes of the rows to come asks
    /// for the places of a row some rows before it searches it: in a table of a million entries every search
    /// waited for places of its own, the control word and then the slot, and the table of groups was 44 % of the
    /// CPU of an aggregation of a million groups (025 campaign, profiled pass `p2-all`).
    #[inline]
    pub fn prefetch(&self, hash: u64) {
        let block = self.current.home(hash);
        let slots = self.current.slots.as_ptr().wrapping_add(block * BLOCK_SLOTS);
        prefetch(self.current.control.as_ptr().wrapping_add(block));
        prefetch(slots);
        prefetch(slots.cast::<u8>().wrapping_add(CACHE_LINE));
    }

    /// The value kept under `hash` that `is_match` accepts.
    #[inline]
    pub fn find(&self, hash: u64, mut is_match: impl FnMut(&T) -> bool) -> Option<&T> {
        if let Some(slot) = self.current.locate(hash, &mut is_match) {
            return Some(&self.current.entry(slot).1);
        }
        let old = self.old.as_ref()?;
        // What already moved is found above, so a block that moved may be read here again without harm.
        old.locate(hash, &mut is_match).map(|slot| &old.entry(slot).1)
    }

    /// As [`Self::find`], to change the value.
    #[inline]
    pub fn find_mut(&mut self, hash: u64, mut is_match: impl FnMut(&T) -> bool) -> Option<&mut T> {
        if let Some(slot) = self.current.locate(hash, &mut is_match) {
            return Some(&mut self.current.entry_mut(slot).1);
        }
        let old = self.old.as_mut()?;
        // A value changed here is one that has not moved: when its block moves, it moves as it is then.
        old.locate(hash, &mut is_match).map(|slot| &mut old.entry_mut(slot).1)
    }

    /// Keeps a value under `hash`. Its user answers for it not being there already: this does not look.
    #[inline]
    pub fn insert(&mut self, hash: u64, value: T) -> &mut T {
        self.make_room();
        self.len += 1;
        let slot = self.current.place(hash, value);
        &mut self.current.entry_mut(slot).1
    }

    /// The value kept under `hash` that `is_match` accepts, or the one `make` gives, kept now. The second of the
    /// pair says whether it was kept now.
    #[inline]
    pub fn find_or_insert_with(
        &mut self,
        hash: u64,
        is_match: impl FnMut(&T) -> bool,
        make: impl FnOnce() -> T,
    ) -> (&mut T, bool) {
        match self.entry(hash, is_match) {
            Entry::Occupied(value) => (value, false),
            Entry::Vacant(place) => (place.insert(make()), true),
        }
    }

    /// The value kept under `hash` that `is_match` accepts, or the place to keep one. `is_match` is done with
    /// when this returns, so what it reads may be written before the place is filled: a dictionary searches its
    /// list of values and then adds to it.
    #[inline]
    pub fn entry(&mut self, hash: u64, mut is_match: impl FnMut(&T) -> bool) -> Entry<'_, T> {
        if let Some(slot) = self.current.locate(hash, &mut is_match) {
            return Entry::Occupied(&mut self.current.entry_mut(slot).1);
        }
        if let Some(slot) = self.old.as_ref().and_then(|old| old.locate(hash, &mut is_match)) {
            let old = self.old.as_mut().expect("it was there to look in");
            return Entry::Occupied(&mut old.entry_mut(slot).1);
        }
        Entry::Vacant(VacantEntry { table: self, hash })
    }

    /// The entries of the table, each with its hash, in no order.
    pub fn iter(&self) -> impl Iterator<Item = (u64, &T)> {
        // A block of the old allocation that has not moved holds entries that are nowhere else.
        let moving = self.old.iter().flat_map(|old| old.entries(self.moved..old.control.len()));
        self.current.entries(0..self.current.control.len()).chain(moving)
    }

    /// Moves up to `blocks` blocks of the allocation being left, and says whether more are left. An insertion
    /// does it by itself with a stretch; an operator with work to spare may hurry it.
    pub fn grow(&mut self, blocks: usize) -> bool {
        let Self { current, old, moved, .. } = self;
        let Some(leaving) = old.as_ref() else {
            return false;
        };
        let end = leaving.control.len().min(moved.saturating_add(blocks));
        for (hash, value) in leaving.entries(*moved..end) {
            current.place(hash, *value);
        }
        *moved = end;
        if end < leaving.control.len() {
            return true;
        }
        *old = None;
        *moved = 0;
        false
    }

    /// Starts a growth when the table is full, and moves a stretch of one that is under way.
    #[inline]
    fn make_room(&mut self) {
        if self.old.is_none() && self.len >= self.current.limit() {
            // A growth is over long before the larger allocation fills: it takes an insertion for each stretch
            // of the old blocks, and the new ones hold seven more entries for each old block.
            let larger = Blocks::new(self.current.control.len() * 2);
            self.old = Some(std::mem::replace(&mut self.current, larger));
            self.moved = 0;
        }
        self.grow(GROWTH_STRETCH);
    }
}
