//! An ordered map of keys whose pages go to the disk when they do not fit in memory. Only the first key of each page
//! always stays in it.

use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound;
use std::rc::Rc;

use teseladb_keys::rel::{put_varint, take_varint};
use teseladb_rel_core::SqlResult;
use teseladb_rel_core::usage::BlockUsage;

use super::disk::{BLOCK, DiskFile, TempDisk};
use crate::heap::VERSION_LEN;
use crate::key::corrupted;
use crate::kv::Span;

/// The most a page has, unless it is of one key.
const PAGE: usize = 4 * BLOCK;
/// What a key and a write take besides their bytes.
const KEY_COST: usize = 48;
const WRITE_COST: usize = 48;

/// A write of a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Write {
    /// Its place among all those of the session.
    pub seq: u64,
    /// The transaction.
    pub txn: u64,
    /// Its order in it.
    pub order: u32,
    /// `None` is a removal.
    pub value: Option<Rc<[u8]>>,
}

/// A key with its writes, the oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub key: Vec<u8>,
    pub writes: Vec<Write>,
}

impl Entry {
    fn cost(&self) -> usize {
        let value = |w: &Write| WRITE_COST + w.value.as_ref().map_or(0, |v| v.len());
        KEY_COST + self.key.len() + self.writes.iter().map(value).sum::<usize>()
    }

    /// The bytes of the key, of its version and of its last value: what they take in the ranges, for a table to have the
    /// same size in both places.
    fn size(&self) -> usize {
        let value = self.writes.last().and_then(|w| w.value.as_ref());
        value.map_or(0, |v| self.key.len() + VERSION_LEN + v.len())
    }

    /// Forgets the committed writes that others came after, and says whether something is left.
    fn settle(&mut self, settled: u64) -> bool {
        if let Some(last) = self.writes.iter().rposition(|w| w.seq < settled) {
            self.writes.drain(..last);
        }
        !matches!(&self.writes[..], [] | [Write { value: None, .. }])
            || self.writes.iter().any(|w| w.seq >= settled)
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_varint(self.key.len() as u64, out);
        out.extend_from_slice(&self.key);
        put_varint(self.writes.len() as u64, out);
        for w in &self.writes {
            put_varint(w.seq, out);
            put_varint(w.txn, out);
            put_varint(u64::from(w.order), out);
            // The length plus one, 0 for a removal.
            put_varint(w.value.as_ref().map_or(0, |v| v.len() as u64 + 1), out);
            out.extend_from_slice(w.value.as_deref().unwrap_or_default());
        }
    }

    fn read(from: &mut &[u8]) -> Option<Entry> {
        fn bytes<'a>(from: &mut &'a [u8], len: u64) -> Option<&'a [u8]> {
            let (found, rest) = from.split_at_checked(usize::try_from(len).ok()?)?;
            *from = rest;
            Some(found)
        }
        let len = take_varint(from)?;
        let key = bytes(from, len)?.to_vec();
        let mut writes = Vec::new();
        for _ in 0..take_varint(from)? {
            let (seq, txn) = (take_varint(from)?, take_varint(from)?);
            let order = u32::try_from(take_varint(from)?).ok()?;
            let value = match take_varint(from)? {
                0 => None,
                len => Some(Rc::from(bytes(from, len - 1)?)),
            };
            writes.push(Write { seq, txn, order, value });
        }
        Some(Entry { key, writes })
    }
}

/// A place of the file: its first block, and how many it has, a power of two.
#[derive(Clone, Copy, Debug)]
struct Extent {
    block: u64,
    size: u32,
    /// The bytes in use.
    len: usize,
}

#[derive(Default)]
struct Page {
    /// `None` while it is only in the disk.
    entries: Option<Vec<Entry>>,
    /// Where it is in the disk as it is now.
    extent: Option<Extent>,
    /// What it takes in memory.
    bytes: usize,
    /// What its keys and their last values take in a table.
    size: usize,
    count: usize,
    /// The last write it has.
    newest: u64,
    /// Whether it was used since the last time a page was looked for to take away.
    used: bool,
}

impl Page {
    fn new(entries: Vec<Entry>) -> Page {
        let mut page = Page { entries: Some(entries), used: true, ..Page::default() };
        page.measure();
        page
    }

    fn measure(&mut self) {
        let entries = self.entries.as_deref().unwrap_or_default();
        self.bytes = entries.iter().map(Entry::cost).sum();
        self.size = entries.iter().map(Entry::size).sum();
        self.count = entries.len();
        let writes = entries.iter().flat_map(|e| &e.writes);
        self.newest = writes.map(|w| w.seq).max().unwrap_or(0);
    }
}

/// The file and its free places, by their size.
#[derive(Default)]
struct Room {
    disk: Option<Rc<dyn TempDisk>>,
    file: Option<Box<dyn DiskFile>>,
    blocks: u64,
    free: Vec<Vec<u64>>,
}

impl Room {
    fn take(&mut self, len: usize) -> Extent {
        let size = len.div_ceil(BLOCK).max(1).next_power_of_two().trailing_zeros();
        if let Some(block) = self.free.get_mut(size as usize).and_then(Vec::pop) {
            return Extent { block, size, len };
        }
        let block = self.blocks;
        self.blocks += 1 << size;
        Extent { block, size, len }
    }

    fn write(&mut self, disk: &dyn TempDisk, at: Extent, bytes: &[u8]) -> SqlResult<()> {
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(disk.create()?),
        };
        file.write(at.block * BLOCK as u64, bytes)
    }

    fn give_back(&mut self, extent: Extent) {
        let size = extent.size as usize;
        if self.free.len() <= size {
            self.free.resize_with(size + 1, Vec::new);
        }
        self.free[size].push(extent.block);
    }
}

/// The map.
#[derive(Default)]
pub(super) struct Pages {
    /// By their first possible key. The first one is that of no bytes.
    pages: BTreeMap<Vec<u8>, Page>,
    /// The pages in memory, the one that was looked at the longest ago first. Some may no longer be there.
    ring: VecDeque<Vec<u8>>,
    /// The bytes in memory.
    held: usize,
    room: Room,
    /// The most bytes in memory.
    pub budget: usize,
    /// The writes before this one are committed.
    pub settled: u64,
    pub used: BlockUsage,
}

impl Pages {
    /// An empty map that takes nothing to the disk until it has another budget.
    pub fn all_in_memory() -> Pages {
        Pages { settled: 1, budget: usize::MAX, ..Pages::default() }
    }

    /// The disk of the node. Without one, everything stays in memory.
    pub fn set_disk(&mut self, disk: &Rc<dyn TempDisk>) {
        self.room.disk.get_or_insert_with(|| disk.clone());
    }

    /// The first key of the page of a key.
    fn home(&self, key: &[u8]) -> Option<Vec<u8>> {
        let to = (Bound::Unbounded, Bound::Included(key));
        self.pages.range::<[u8], _>(to).next_back().map(|(home, _)| home.clone())
    }

    /// The entries of a page, brought from the disk if they are there.
    fn load(&mut self, home: &[u8]) -> SqlResult<&mut Page> {
        let bad = || corrupted("a page of the temporary tables");
        let page = self.pages.get_mut(home).ok_or_else(bad)?;
        page.used = true;
        if page.entries.is_some() {
            self.used.hit += 1;
            return Ok(page);
        }
        let (Some(extent), Some(file)) = (page.extent, &mut self.room.file) else {
            return Err(bad());
        };
        let mut bytes = vec![0; extent.len];
        file.read(extent.block * BLOCK as u64, &mut bytes)?;
        self.used.read += extent.len.div_ceil(BLOCK) as u64;
        let mut rest = bytes.as_slice();
        let mut entries = Vec::with_capacity(page.count);
        while !rest.is_empty() {
            entries.push(Entry::read(&mut rest).ok_or_else(bad)?);
        }
        page.entries = Some(entries);
        self.held += page.bytes;
        self.ring.push_back(home.to_vec());
        Ok(page)
    }

    /// Takes pages to the disk until the rest fits in memory.
    fn shrink(&mut self) -> SqlResult<()> {
        let Some(disk) = self.room.disk.clone() else { return Ok(()) };
        while self.held > self.budget && self.ring.len() > 1 {
            let Some(home) = self.ring.pop_front() else { return Ok(()) };
            let Some(page) = self.pages.get_mut(&home) else { continue };
            let Some(entries) = &page.entries else { continue };
            if std::mem::take(&mut page.used) {
                self.ring.push_back(home);
                continue;
            }
            if page.extent.is_none() {
                let mut bytes = Vec::with_capacity(page.bytes);
                entries.iter().for_each(|e| e.write(&mut bytes));
                let extent = self.room.take(bytes.len());
                // The page has its place once it is written: an error leaves it in memory.
                if let Err(e) = self.room.write(&*disk, extent, &bytes) {
                    self.room.give_back(extent);
                    self.ring.push_back(home);
                    return Err(e);
                }
                self.used.written += bytes.len().div_ceil(BLOCK) as u64;
                page.extent = Some(extent);
            }
            page.entries = None;
            self.held -= page.bytes;
        }
        Ok(())
    }

    /// A key with its writes.
    pub fn get(&mut self, key: &[u8]) -> SqlResult<Option<Entry>> {
        let Some(home) = self.home(key) else { return Ok(None) };
        let entries = self.load(&home)?.entries.as_deref().unwrap_or_default();
        let found = entries.binary_search_by(|e| e.key.as_slice().cmp(key));
        let found = found.ok().map(|at| entries[at].clone());
        self.shrink()?;
        Ok(found)
    }

    /// Changes the writes of a key. A key left without them goes.
    pub fn change(&mut self, key: &[u8], run: impl FnOnce(&mut Vec<Write>)) -> SqlResult<()> {
        let settled = self.settled;
        let home = match self.home(key) {
            Some(home) => home,
            None => {
                self.pages.insert(Vec::new(), Page::new(Vec::new()));
                self.ring.push_back(Vec::new());
                Vec::new()
            }
        };
        let page = self.load(&home)?;
        let before = page.bytes;
        let entries = page.entries.get_or_insert_default();
        let at = entries.binary_search_by(|e| e.key.as_slice().cmp(key));
        let at = at.unwrap_or_else(|at| {
            entries.insert(at, Entry { key: key.to_vec(), writes: Vec::new() });
            page.bytes += KEY_COST + key.len();
            page.count += 1;
            at
        });
        let entry = &mut entries[at];
        let (cost, size) = (entry.cost(), entry.size());
        run(&mut entry.writes);
        let stays = entry.settle(settled);
        page.newest = entry.writes.iter().map(|w| w.seq).fold(page.newest, u64::max);
        page.bytes = page.bytes + entry.cost() - cost;
        page.size = page.size + entry.size() - size;
        if !stays {
            page.bytes -= entry.cost();
            page.size -= entry.size();
            page.count -= 1;
            entries.remove(at);
        }
        let old = page.extent.take();
        if page.bytes > PAGE {
            entries.retain_mut(|e| e.settle(settled));
            page.measure();
        }
        let after = page.bytes;
        let is_empty = page.count == 0;
        let grows = at + 1 >= page.count;
        self.used.dirtied += 1;
        self.held = self.held + after - before;
        old.into_iter().for_each(|extent| self.room.give_back(extent));
        if is_empty {
            self.pages.remove(&home);
            self.merge_first();
        } else if after > PAGE {
            self.split(&home, grows);
        }
        self.shrink()
    }

    /// Leaves the first page with the name of no bytes, where the keys before all the others go.
    fn merge_first(&mut self) {
        match self.pages.pop_first() {
            Some((home, page)) => {
                if !home.is_empty() && page.entries.is_some() {
                    self.ring.push_back(Vec::new());
                }
                self.pages.insert(Vec::new(), page);
            }
            // Nothing is left, so neither is the file.
            None => {
                let disk = self.room.disk.take();
                self.room = Room { disk, ..Room::default() };
                self.ring.clear();
            }
        }
    }

    /// Splits a page in two. One that grows by its end stays full, as the next keys go after it.
    fn split(&mut self, home: &[u8], grows: bool) {
        let Some(page) = self.pages.get_mut(home) else { return };
        let Some(entries) = &mut page.entries else { return };
        if entries.len() < 2 {
            return;
        }
        let half = if grows { page.bytes } else { page.bytes / 2 };
        let mut sum = 0;
        let middle = entries.iter().position(|e| {
            sum += e.cost();
            sum > half
        });
        let at = middle.unwrap_or(entries.len()).clamp(1, entries.len() - 1);
        let new = Page::new(entries.split_off(at));
        page.measure();
        let Some(first) = new.entries.as_ref().and_then(|e| e.first()) else { return };
        let first = first.key.clone();
        self.ring.push_back(first.clone());
        self.pages.insert(first, new);
    }

    /// The next key of a span that `see` sees, from its start or from its end.
    pub fn next<T>(
        &mut self,
        span: &Span,
        backward: bool,
        see: impl Fn(&Entry) -> Option<T>,
    ) -> SqlResult<Option<(Vec<u8>, T)>> {
        if span.is_empty() {
            return Ok(None);
        }
        let (start, end) = (span.start.as_slice(), span.end.as_slice());
        // The page of the last key is that of the end, or the one before when the end is its first key.
        let mut home = match backward {
            false => self.home(start),
            true => self.before(end),
        };
        while let Some(at) = home {
            let entries = self.load(&at)?.entries.as_deref().unwrap_or_default();
            let from = entries.partition_point(|e| e.key.as_slice() < start);
            let to = entries.partition_point(|e| e.key.as_slice() < end);
            let look = |e: &Entry| see(e).map(|seen| (e.key.clone(), seen));
            let found = match backward {
                false => entries[from..to].iter().find_map(look),
                true => entries[from..to].iter().rev().find_map(look),
            };
            self.shrink()?;
            if found.is_some() {
                return Ok(found);
            }
            home = match backward {
                false => self.after(&at).filter(|next| next.as_slice() < end),
                true if at.as_slice() <= start => None,
                true => self.before(&at),
            };
        }
        Ok(None)
    }

    fn before(&self, key: &[u8]) -> Option<Vec<u8>> {
        let to = (Bound::Unbounded, Bound::Excluded(key));
        self.pages.range::<[u8], _>(to).next_back().map(|(home, _)| home.clone())
    }

    fn after(&self, key: &[u8]) -> Option<Vec<u8>> {
        let from = (Bound::Excluded(key), Bound::Unbounded);
        self.pages.range::<[u8], _>(from).next().map(|(home, _)| home.clone())
    }

    /// The pages that may have keys of a span, and whether each one is all inside it.
    fn homes(&self, span: &Span) -> Vec<(Vec<u8>, bool)> {
        if span.is_empty() {
            return Vec::new();
        }
        let first = self.home(&span.start).unwrap_or_default();
        let range = (Bound::Included(first.as_slice()), Bound::Excluded(span.end.as_slice()));
        let mut homes: Vec<(Vec<u8>, bool)> = Vec::new();
        for home in self.pages.range::<[u8], _>(range).map(|(home, _)| home) {
            // The one before ends where this one starts.
            if let Some((last, inside)) = homes.last_mut() {
                *inside = *last >= span.start;
            }
            homes.push((home.clone(), false));
        }
        homes
    }

    /// Removes the keys of a span with all their writes.
    pub fn clear(&mut self, span: &Span) -> SqlResult<()> {
        for (home, inside) in self.homes(span) {
            if inside {
                if let Some(page) = self.pages.remove(&home) {
                    self.held -= if page.entries.is_some() { page.bytes } else { 0 };
                    page.extent.into_iter().for_each(|extent| self.room.give_back(extent));
                }
                continue;
            }
            self.keep(&home, |e| !span.contains(&e.key))?;
        }
        if !self.pages.contains_key(&Vec::new()[..]) {
            self.merge_first();
        }
        self.shrink()
    }

    /// Leaves in a page what `stays` says.
    fn keep(&mut self, home: &[u8], stays: impl FnMut(&mut Entry) -> bool) -> SqlResult<()> {
        let page = self.load(home)?;
        let before = page.bytes;
        page.entries.get_or_insert_default().retain_mut(stays);
        page.measure();
        let (after, is_empty, old) = (page.bytes, page.count == 0, page.extent.take());
        self.used.dirtied += 1;
        self.held = self.held + after - before;
        old.into_iter().for_each(|extent| self.room.give_back(extent));
        if is_empty {
            self.pages.remove(home);
        }
        Ok(())
    }

    /// Undoes every write from one on, looking for them.
    pub fn undo(&mut self, from: u64) -> SqlResult<()> {
        let recent = self.pages.iter().filter(|(_, p)| p.newest >= from);
        let homes: Vec<Vec<u8>> = recent.map(|(home, _)| home.clone()).collect();
        for home in homes {
            self.keep(&home, |e| {
                e.writes.retain(|w| w.seq < from);
                !e.writes.is_empty()
            })?;
            self.shrink()?;
        }
        if !self.pages.contains_key(&Vec::new()[..]) {
            self.merge_first();
        }
        Ok(())
    }

    /// How many keys a span has and how much they take, without reading the pages that are all inside it.
    pub fn measure(&mut self, span: &Span) -> SqlResult<(u64, u64)> {
        let (mut keys, mut bytes) = (0, 0);
        for (home, inside) in self.homes(span) {
            let (more, size) = match self.pages.get(&home) {
                Some(page) if inside => (page.count, page.size),
                _ => {
                    let entries = self.load(&home)?.entries.as_deref().unwrap_or_default();
                    let mine = entries.iter().filter(|e| span.contains(&e.key));
                    mine.fold((0, 0), |(n, size), e| (n + 1, size + e.size()))
                }
            };
            keys += more as u64;
            bytes += size as u64;
            self.shrink()?;
        }
        Ok((keys, bytes))
    }

    /// The bytes in memory.
    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.held
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp::MemoryDisk;

    fn write(seq: u64, value: &[u8]) -> Write {
        Write { seq, txn: 7, order: seq as u32, value: Some(Rc::from(value)) }
    }

    fn span(start: &str, end: &str) -> Span {
        Span { start: start.into(), end: end.into() }
    }

    fn all(pages: &mut Pages, mut span: Span, backward: bool) -> Vec<(Vec<u8>, u64)> {
        let mut out = Vec::new();
        while let Some((key, seq)) =
            pages.next(&span, backward, |e| e.writes.last().map(|w| w.seq)).unwrap()
        {
            match backward {
                true => span.end.clone_from(&key),
                false => span.start = [&key[..], &[0]].concat(),
            }
            out.push((key, seq));
        }
        out
    }

    /// Against a map of the library, with a memory of a few pages and with keys that come, change and go.
    #[test]
    fn it_does_as_a_map_with_most_of_it_in_the_disk() {
        let disk = MemoryDisk::default();
        let mut pages = Pages { budget: 3 * PAGE, ..Pages::default() };
        pages.set_disk(&(Rc::new(disk.clone()) as Rc<dyn TempDisk>));
        let mut model: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
        let mut seed = 42u64;
        let mut chance = |most: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % most
        };
        for seq in 1..=12_000u64 {
            let key = format!("k{:05}", chance(4_000)).into_bytes();
            pages.settled = seq;
            if chance(3) == 0 {
                pages.change(&key, |w| w.clear()).unwrap();
                model.remove(&key);
            } else {
                let value = vec![seq as u8; chance(400) as usize];
                pages.change(&key, |w| w.push(write(seq, &value))).unwrap();
                model.insert(key, seq);
            }
            if seq % 4_000 == 0 {
                let at = chance(3_000);
                let gone = span(&format!("k{at:05}"), &format!("k{:05}", at + 700));
                pages.clear(&gone).unwrap();
                model.retain(|k, _| !gone.contains(k));
            }
            assert!(pages.held() <= 4 * PAGE + 1024, "{}", pages.held());
        }
        assert!(disk.held() > 0 && pages.used.read > 0 && pages.used.written > 0);
        let known: Vec<_> = model.iter().map(|(k, v)| (k.clone(), *v)).collect();
        assert_eq!(all(&mut pages, span("", "z"), false), known);
        let mut back = all(&mut pages, span("", "z"), true);
        back.reverse();
        assert_eq!(back, known);
        let part = span("k01000", "k02000");
        let inside = known.iter().filter(|(k, _)| part.contains(k)).count();
        assert_eq!(all(&mut pages, part.clone(), true).len(), inside);
        assert_eq!(pages.measure(&part).unwrap().0, inside as u64);
        for (key, seq) in known.iter().step_by(37) {
            assert_eq!(pages.get(key).unwrap().unwrap().writes.last().unwrap().seq, *seq);
        }
        pages.clear(&span("", "z")).unwrap();
        assert_eq!((pages.held(), disk.held(), pages.pages.len()), (0, 0, 0));
    }

    #[test]
    fn what_was_written_from_one_on_is_undone_in_the_disk_too() {
        let mut pages = Pages { budget: PAGE, ..Pages::default() };
        pages.set_disk(&(Rc::new(MemoryDisk::default()) as Rc<dyn TempDisk>));
        for n in 1..=600u64 {
            let key = format!("{:04}", n % 400).into_bytes();
            pages.change(&key, |w| w.push(write(n, &[1; 300]))).unwrap();
        }
        pages.undo(401).unwrap();
        let left = all(&mut pages, span("", "z"), false);
        assert_eq!((left.len(), left.iter().map(|(_, seq)| *seq).max()), (400, Some(400)));
        pages.undo(0).unwrap();
        assert_eq!((pages.pages.len(), pages.held()), (0, 0));
    }

    #[test]
    fn a_page_is_the_same_after_the_disk() {
        let entry = Entry {
            key: b"key".to_vec(),
            writes: vec![
                write(1, b"one"),
                Write { value: None, ..write(300, b"") },
                write(301, b""),
            ],
        };
        let mut bytes = Vec::new();
        entry.write(&mut bytes);
        assert_eq!(Entry::read(&mut bytes.as_slice()), Some(entry));
        for cut in 0..bytes.len() {
            assert_eq!(Entry::read(&mut &bytes[..cut]), None, "{cut}");
        }
    }
}
