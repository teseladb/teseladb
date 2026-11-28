//! Content cache with a byte budget and CLOCK eviction (data-model §8, `ContentCache`).
//!
//! Each slot holds a value (for example, a block of a file) and its owner key `K`. Pinned slots are
//! not evicted. The caller keeps the slot number next to its own record of the key; the cache
//! returns the owners of the slots it evicts so the caller can forget them.

use teseladb_types::Bytes;

/// Empty slot.
pub const NO_SLOT: u32 = u32::MAX;

#[derive(Debug, Clone)]
struct Slot<K> {
    owner: K,
    data: Bytes,
    referenced: bool,
    pinned: bool,
}

/// Slots of one piece of a cache's table. The table grows a piece at a time, so taking a slot
/// never copies the slots there are: as one vector that doubled, a table of some hundred thousand
/// slots was copied whole into fresh memory when it grew, 49 ms of a core in one step.
const PIECE: usize = 1024;

/// Content cache.
#[derive(Debug, Clone)]
pub struct ContentCache<K> {
    /// The table, in pieces of [`PIECE`] slots.
    slots: Vec<Box<[Option<Slot<K>>]>>,
    /// Slots of the table handed out so far: those of its last piece beyond them were never used.
    len: usize,
    free: Vec<u32>,
    hand: usize,
    used: u64,
    budget: u64,
}

impl<K> ContentCache<K> {
    /// Empty cache with a budget of `budget` bytes.
    #[must_use]
    pub fn new(budget: u64) -> ContentCache<K> {
        ContentCache { slots: Vec::new(), len: 0, free: Vec::new(), hand: 0, used: 0, budget }
    }

    /// Slot `i` of the table, if it was handed out.
    fn slot(&self, i: usize) -> Option<&Option<Slot<K>>> {
        (i < self.len).then(|| &self.slots[i / PIECE][i % PIECE])
    }

    /// Slot `i` of the table, if it was handed out.
    fn slot_mut(&mut self, i: usize) -> Option<&mut Option<Slot<K>>> {
        (i < self.len).then(|| &mut self.slots[i / PIECE][i % PIECE])
    }

    /// Bytes used.
    #[must_use]
    pub fn used(&self) -> u64 {
        self.used
    }

    /// Budget.
    #[must_use]
    pub fn budget(&self) -> u64 {
        self.budget
    }

    /// Inserts contents and returns its slot and the owners of the slots evicted to make room, so
    /// the caller forgets them. A pinned slot is never evicted, so the cache may exceed
    /// the budget if everything in it is pinned.
    ///
    /// # Panics
    ///
    /// When it would hold 2³² slots.
    pub fn insert(&mut self, owner: K, data: Bytes, pinned: bool) -> (u32, Vec<K>) {
        let size = data.len() as u64;
        let evicted = self.make_room(size);
        let slot = Slot { owner, data, referenced: true, pinned };
        self.used += size;
        let id = if let Some(id) = self.free.pop() {
            self.slots[id as usize / PIECE][id as usize % PIECE] = Some(slot);
            id
        } else {
            let id = u32::try_from(self.len).expect("a cache holds fewer than 2^32 slots");
            if self.len == self.slots.len() * PIECE {
                self.slots.push((0..PIECE).map(|_| None).collect());
            }
            self.slots[self.len / PIECE][self.len % PIECE] = Some(slot);
            self.len += 1;
            id
        };
        (id, evicted)
    }

    fn make_room(&mut self, incoming: u64) -> Vec<K> {
        let mut evicted = Vec::new();
        // At most two rounds: the first one clears the reference bits.
        let mut budget_steps = 2 * self.len;
        while self.used + incoming > self.budget && budget_steps > 0 {
            budget_steps -= 1;
            let i = self.hand;
            self.hand = (self.hand + 1) % self.len;
            let Some(s) = self.slots[i / PIECE][i % PIECE].as_mut() else {
                continue;
            };
            if s.pinned {
                continue;
            }
            if s.referenced {
                s.referenced = false;
                continue;
            }
            let s = self.slots[i / PIECE][i % PIECE].take().expect("occupied slot");
            self.used -= s.data.len() as u64;
            self.free.push(u32::try_from(i).expect("a slot that was handed out as a u32"));
            evicted.push(s.owner);
        }
        evicted
    }

    /// Goes over the next `steps` slots of the table as an eviction does, whatever room the
    /// budget has, for the slots whose owner `ages`: one read since it was gone over last is
    /// left for the next time, and one nobody read is evicted. Pinned slots stay. The owners of
    /// the slots evicted, for the caller to forget. With it a caller lets go of what nobody
    /// reads while the budget still has room.
    pub fn age(&mut self, steps: usize, ages: impl Fn(&K) -> bool) -> Vec<K> {
        let mut evicted = Vec::new();
        for _ in 0..steps.min(self.len) {
            let i = self.hand;
            self.hand = (self.hand + 1) % self.len;
            let slot = &mut self.slots[i / PIECE][i % PIECE];
            let Some(s) = slot.as_mut() else {
                continue;
            };
            if s.pinned || !ages(&s.owner) {
                continue;
            }
            if s.referenced {
                s.referenced = false;
                continue;
            }
            // A slot number came from a `u32` when it was handed out.
            let (Some(s), Ok(id)) = (slot.take(), u32::try_from(i)) else {
                continue;
            };
            self.used -= s.data.len() as u64;
            self.free.push(id);
            evicted.push(s.owner);
        }
        evicted
    }

    /// Slots of the table handed out so far, free ones included: what [`ContentCache::age`]
    /// goes over in one round.
    #[must_use]
    pub fn slots(&self) -> usize {
        self.len
    }

    /// Contents of a slot (marks the reference for CLOCK).
    pub fn get(&mut self, slot: u32) -> Option<Bytes> {
        let s = self.slot_mut(slot as usize)?.as_mut()?;
        s.referenced = true;
        Some(s.data.clone())
    }

    /// Bytes a slot holds, without marking its reference (0 for a free slot).
    #[must_use]
    pub fn len_of(&self, slot: u32) -> u64 {
        match self.slot(slot as usize) {
            Some(Some(s)) => s.data.len() as u64,
            _ => 0,
        }
    }

    /// Pins or unpins a slot.
    pub fn set_pinned(&mut self, slot: u32, pinned: bool) {
        if let Some(Some(s)) = self.slot_mut(slot as usize) {
            s.pinned = pinned;
        }
    }

    /// Frees a slot.
    pub fn remove(&mut self, slot: u32) {
        if let Some(entry) = self.slot_mut(slot as usize)
            && let Some(s) = entry.take()
        {
            self.used -= s.data.len() as u64;
            self.free.push(slot);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn owner(i: u8) -> (u64, u8) {
        (1, i)
    }

    #[test]
    fn evicts_unreferenced_first_and_respects_pins() {
        let mut c = ContentCache::new(300);
        assert_eq!(c.budget(), 300);
        let (a, _) = c.insert(owner(1), Bytes::from_vec(vec![0; 100]), false);
        let (b, _) = c.insert(owner(2), Bytes::from_vec(vec![0; 100]), true);
        let (_c3, _) = c.insert(owner(3), Bytes::from_vec(vec![0; 100]), false);
        assert_eq!(c.used(), 300);
        // An access to `a` gives it another round; the next insert evicts slot 3.
        assert!(c.get(a).is_some());
        let (_d, ev) = c.insert(owner(4), Bytes::from_vec(vec![0; 100]), false);
        assert_eq!(ev.len(), 1);
        assert!(ev[0] != owner(2), "the pinned one is not evicted");
        assert!(c.used() <= 300);
        // If everything is pinned, the budget is exceeded instead of evicting.
        let mut p = ContentCache::new(100);
        p.insert(owner(1), Bytes::from_vec(vec![0; 100]), true);
        let (_, ev) = p.insert(owner(2), Bytes::from_vec(vec![0; 100]), true);
        assert!(ev.is_empty());
        assert_eq!(p.used(), 200);
        // Unpin and remove.
        c.set_pinned(b, false);
        c.remove(b);
        assert!(c.get(b).is_none());
        c.remove(b);
        c.set_pinned(999, true);
        assert!(c.get(999).is_none());
        c.remove(999);
    }

    #[test]
    fn a_slot_nobody_read_between_two_sweeps_goes() {
        let mut c = ContentCache::new(1000);
        let block = || Bytes::from_vec(vec![0; 100]);
        let (read, _) = c.insert(owner(1), block(), false);
        let (unread, _) = c.insert(owner(2), block(), false);
        c.insert(owner(3), block(), true);
        c.insert(owner(4), block(), false);
        let ages = |o: &(u64, u8)| o.1 != 4;
        // Every slot was written since the sweep before: the first one takes none.
        assert!(c.age(c.slots(), ages).is_empty());
        // One is read and the other is not: the second sweep takes the one nobody read, though
        // the budget has room.
        assert!(c.get(read).is_some());
        assert_eq!(c.age(c.slots(), ages), vec![owner(2)]);
        assert!(c.get(unread).is_none());
        assert_eq!(c.used(), 300);
        // A part of the table at a time goes over it all: the one read goes two sweeps after
        // its read. The pinned slot and the one whose owner does not age stay.
        let mut gone = Vec::new();
        for _ in 0..2 * c.slots() {
            gone.extend(c.age(1, ages));
        }
        assert_eq!(gone, vec![owner(1)]);
        assert_eq!(c.used(), 200);
        assert!(c.age(c.slots(), ages).is_empty());
        // An empty cache has nothing to go over.
        assert!(ContentCache::<(u64, u8)>::new(10).age(8, ages).is_empty());
    }

    #[test]
    fn gives_the_length_of_a_slot() {
        let mut c = ContentCache::new(200);
        let (a, _) = c.insert(owner(1), Bytes::from_vec(vec![0; 100]), false);
        let (b, _) = c.insert(owner(2), Bytes::from_vec(vec![0; 60]), false);
        assert_eq!((c.len_of(a), c.len_of(b), c.len_of(77)), (100, 60, 0));
        c.remove(a);
        assert_eq!((c.len_of(a), c.used()), (0, 60));
    }

    #[test]
    #[expect(clippy::many_single_char_names, reason = "a, b and c are the slots of the case")]
    fn reuses_free_slots() {
        let mut c = ContentCache::new(1000);
        let (a, _) = c.insert(owner(1), Bytes::from("x"), false);
        c.remove(a);
        let (b, _) = c.insert(owner(2), Bytes::from("y"), false);
        assert_eq!(a, b);
        assert_eq!(c.get(b).expect("get succeeds"), Bytes::from("y"));
        // Cache with a 0 budget and empty slots in between: it does not get stuck.
        let mut z = ContentCache::new(0);
        let (s, _) = z.insert(owner(1), Bytes::from("a"), false);
        z.remove(s);
        z.insert(owner(2), Bytes::from("b"), false);
        z.insert(owner(3), Bytes::from("c"), false);
        assert!(z.used() <= 2);
    }
}
