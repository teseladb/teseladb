//! A sorted map of byte keys with one writer at a time and readers on any thread without a lock
//! (004 FR-038, FR-026): an adaptive radix tree. Inner nodes hold 4, 16, 48 or 256 children and
//! the bytes all their keys share (path compression); a leaf sits as high as the keys around it
//! let it (lazy expansion) and holds the whole key.
//!
//! The tree walks the bytes of a sort key that the map makes from each key with its [`Order`]:
//! the order of the sort keys is the order of the map, and no sort key may be the start of
//! another. A memtable's internal keys, whose order is not the order of their bytes, get a sort
//! key that is (`crate::entry::byte_order`). A leaf keeps only the key: the order compares a key
//! with a sort key without building the key's, and the writer and a walk build it in a buffer
//! they reuse.
//!
//! The map counts the bytes it takes from the allocator ([`Art::heap_bytes`]): its nodes, the
//! keys of its leaves, the boxes of its values, the lists of what it replaced and the writer's
//! buffers, all of which stay until it drops. The values' own heap is the caller's to count.
//!
//! Readers never see a node change under them except in ways they can follow:
//! - a node of 4 or 16 children gets a new child at the end of its arrays: the byte and the
//!   pointer are stored first and the count after, with `Release`, so a reader that loads the
//!   count with `Acquire` sees whole children; its bytes are not sorted, and readers sort them;
//! - a node of 48 children gets a new child in place: the child's pointer is stored first and
//!   its byte's slot number after, both with `Release`, so a reader that finds the slot finds
//!   the child; a node of 256 children stores the child's pointer in its byte's slot;
//! - a full node grows into a copy one size up, published in its place;
//! - the pointer to a child may be swapped for a copy of that child;
//! - a node whose shared bytes must be cut is replaced by a new node over a copy of it;
//! - a key written again swaps its leaf's value pointer.
//!
//! Loads of different nodes give a reader no common moment: it could find a key in one node
//! and miss one written before it in another. So each leaf carries its number in the order of
//! insertion, the writer raises the count of keys with `Release` once the leaf is in place, and
//! a read loads the count with `Acquire` first and passes over the leaves numbered above it:
//! every read sees the keys of one moment, and a later read sees at least those.
//!
//! Every replaced node and value is kept until the map drops, so a reader holding the map
//! (through the `Arc` of its memtable) never meets a freed one.
//!
//! This module is `unsafe` of the LSM (D-151): raw pointers between nodes, read on several
//! threads. Each block says why it holds; the invariants are:
//! 1. a node, once published, stays allocated until the map drops; it changes only by the child
//!    pointers and slot numbers above, and a leaf only by its value pointer;
//! 2. a value, once stored, stays allocated until the map drops (a replaced one is kept in the
//!    writer's retired list);
//! 3. only one thread writes at a time, which [`WriterCell`] checks without blocking, and a reader
//!    only loads.
//!
//! Miri runs this module's tests in the gates.

#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// State that only the writer touches, behind a flag that makes a second writer at the same
/// time fail at once instead of waiting: the core is the only writer of its memtables, so the
/// flag never sees a contender, and a hot-path crate holds no lock (constitution).
pub(crate) struct WriterCell<T> {
    busy: AtomicBool,
    state: UnsafeCell<T>,
}

// SAFETY: the state is only reached through `with`, which the `busy` flag makes exclusive across
// threads; moving the cell moves the state, which must be `Send`.
unsafe impl<T: Send> Send for WriterCell<T> {}
// SAFETY: `&WriterCell` gives no access to the state except through `with`, exclusive by the
// `busy` flag (an `Acquire` swap that a second caller sees set, and a `Release` store at the
// end), so sharing the cell never shares the state.
unsafe impl<T: Send> Sync for WriterCell<T> {}

impl<T> WriterCell<T> {
    pub(crate) fn new(state: T) -> WriterCell<T> {
        WriterCell { busy: AtomicBool::new(false), state: UnsafeCell::new(state) }
    }

    /// Runs `f` on the state; a second writer at the same time is a bug and panics.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        assert!(!self.busy.swap(true, Ordering::Acquire), "two writers of one memtable");
        // SAFETY: the swap above found the flag clear and set it, so no other `with` runs until
        // the store below: this is the only reference to the state.
        let out = f(unsafe { &mut *self.state.get() });
        self.busy.store(false, Ordering::Release);
        out
    }

    /// The state, with the cell owned.
    pub(crate) fn get_mut(&mut self) -> &mut T {
        self.state.get_mut()
    }
}

/// How a map makes the sort key of a key.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Order {
    /// Appends the sort key of a key to the buffer.
    pub(crate) encode: fn(&[u8], &mut Vec<u8>),
    /// The order of the sort key of a key (the first argument) against a sort key.
    pub(crate) compare: fn(&[u8], &[u8]) -> std::cmp::Ordering,
}

fn copy_bytes(key: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(key);
}

fn compare_bytes(key: &[u8], sort: &[u8]) -> std::cmp::Ordering {
    key.cmp(sort)
}

/// The order of keys whose bytes already sort in the map's order: a key is its sort key.
pub(crate) const BYTES_ORDER: Order = Order { encode: copy_bytes, compare: compare_bytes };

type Link<V> = AtomicPtr<Node<V>>;

fn empty<V>() -> Link<V> {
    AtomicPtr::new(ptr::null_mut())
}

struct Leaf<V> {
    key: Box<[u8]>,
    /// Its number in the order of insertion, from 1.
    seq: usize,
    value: AtomicPtr<V>,
}

impl<V> Leaf<V> {
    fn key(&self) -> &[u8] {
        &self.key
    }
}

enum Node<V> {
    Leaf(Leaf<V>),
    Inner(Inner<V>),
}

struct Inner<V> {
    /// The bytes every key below shares after those of the nodes above and their child bytes.
    prefix: Box<[u8]>,
    kids: Kids<V>,
}

/// A node of up to `N` children, in the order they were added.
struct Small<V, const N: usize> {
    bytes: [AtomicU8; N],
    /// Children published; only the writer raises it.
    len: AtomicU8,
    links: [Link<V>; N],
}

impl<V, const N: usize> Small<V, N> {
    /// The children a reader may look at: their bytes and links were stored before the count.
    fn held(&self) -> impl Iterator<Item = (u8, &Link<V>)> {
        let len = usize::from(self.len.load(Ordering::Acquire));
        self.bytes[..len].iter().map(|b| b.load(Ordering::Relaxed)).zip(&self.links)
    }

    /// Adds `child` at byte `b` when there is room.
    fn push(&self, b: u8, child: *mut Node<V>) -> bool {
        let len = self.len.load(Ordering::Relaxed);
        if usize::from(len) == N {
            return false;
        }
        // The byte and the child before the count: a reader that counts it sees both.
        self.bytes[usize::from(len)].store(b, Ordering::Relaxed);
        self.links[usize::from(len)].store(child, Ordering::Release);
        self.len.store(len + 1, Ordering::Release);
        true
    }
}

struct Node48<V> {
    /// By byte, the slot of its child plus one; 0 without one.
    slots: [AtomicU8; 256],
    /// Slots taken, the writer's.
    len: AtomicUsize,
    links: [Link<V>; 48],
}

enum Kids<V> {
    N4(Small<V, 4>),
    N16(Box<Small<V, 16>>),
    N48(Box<Node48<V>>),
    N256(Box<[Link<V>; 256]>),
}

/// A child byte and its node.
type Child<V> = (u8, *mut Node<V>);

fn small<V, const N: usize>(children: &[Child<V>]) -> Small<V, N> {
    Small {
        bytes: std::array::from_fn(|i| AtomicU8::new(children.get(i).map_or(0, |c| c.0))),
        len: AtomicU8::new(children.len() as u8),
        links: std::array::from_fn(|i| {
            AtomicPtr::new(children.get(i).map_or(ptr::null_mut(), |c| c.1))
        }),
    }
}

impl<V> Kids<V> {
    /// The smallest node for `children`, in ascending byte order.
    fn build(children: &[Child<V>]) -> Kids<V> {
        match children.len() {
            0..=4 => Kids::N4(small(children)),
            5..=16 => Kids::N16(Box::new(small(children))),
            17..=48 => {
                let n = Node48 {
                    slots: std::array::from_fn(|_| AtomicU8::new(0)),
                    len: AtomicUsize::new(children.len()),
                    links: std::array::from_fn(|i| {
                        AtomicPtr::new(children.get(i).map_or(ptr::null_mut(), |c| c.1))
                    }),
                };
                for (i, (b, _)) in children.iter().enumerate() {
                    n.slots[usize::from(*b)].store(i as u8 + 1, Ordering::Relaxed);
                }
                Kids::N48(Box::new(n))
            }
            _ => {
                let links: [Link<V>; 256] = std::array::from_fn(|_| empty());
                for (b, p) in children {
                    links[usize::from(*b)].store(*p, Ordering::Relaxed);
                }
                Kids::N256(Box::new(links))
            }
        }
    }

    /// The bytes it takes from the allocator besides its node.
    fn heap_bytes(&self) -> usize {
        match self {
            Kids::N4(_) => 0,
            Kids::N16(_) => size_of::<Small<V, 16>>(),
            Kids::N48(_) => size_of::<Node48<V>>(),
            Kids::N256(_) => size_of::<[Link<V>; 256]>(),
        }
    }

    /// The link of the child at byte `b`, if it has one.
    fn find(&self, b: u8) -> Option<&Link<V>> {
        fn in_small<V, const N: usize>(s: &Small<V, N>, b: u8) -> Option<&Link<V>> {
            s.held().find(|c| c.0 == b).map(|c| c.1)
        }
        match self {
            Kids::N4(s) => in_small(s, b),
            Kids::N16(s) => in_small(s, b),
            Kids::N48(n) => match n.slots[usize::from(b)].load(Ordering::Acquire) {
                0 => None,
                slot => Some(&n.links[usize::from(slot) - 1]),
            },
            Kids::N256(links) => {
                let l = &links[usize::from(b)];
                (!l.load(Ordering::Acquire).is_null()).then_some(l)
            }
        }
    }

    /// The first child whose byte is in `bytes` (ascending) or, with `back`, the last one.
    fn edge(&self, bytes: std::ops::Range<usize>, back: bool) -> Option<Child<V>> {
        fn in_small<V, const N: usize>(
            s: &Small<V, N>,
            bytes: &std::ops::Range<usize>,
            back: bool,
        ) -> Option<Child<V>> {
            let inside = s.held().filter(|c| bytes.contains(&usize::from(c.0)));
            let at = match back {
                false => inside.min_by_key(|c| c.0),
                true => inside.max_by_key(|c| c.0),
            };
            at.map(|c| (c.0, c.1.load(Ordering::Acquire)))
        }
        let link = |b: usize, l: &Link<V>| {
            let p = l.load(Ordering::Acquire);
            (!p.is_null()).then_some((b as u8, p))
        };
        match self {
            Kids::N4(s) => in_small(s, &bytes, back),
            Kids::N16(s) => in_small(s, &bytes, back),
            Kids::N48(n) => {
                let child = |b: usize| match n.slots[b].load(Ordering::Acquire) {
                    0 => None,
                    slot => link(b, &n.links[usize::from(slot) - 1]),
                };
                let mut bytes = bytes;
                match back {
                    false => bytes.find_map(child),
                    true => bytes.rev().find_map(child),
                }
            }
            Kids::N256(links) => {
                let mut bytes = bytes;
                match back {
                    false => bytes.find_map(|b| link(b, &links[b])),
                    true => bytes.rev().find_map(|b| link(b, &links[b])),
                }
            }
        }
    }

    /// Every child, in ascending byte order.
    fn children(&self) -> Vec<Child<V>> {
        fn of_small<V, const N: usize>(s: &Small<V, N>) -> Vec<Child<V>> {
            let mut all: Vec<Child<V>> =
                s.held().map(|(b, l)| (b, l.load(Ordering::Acquire))).collect();
            all.sort_unstable_by_key(|c| c.0);
            all
        }
        match self {
            Kids::N4(s) => of_small(s),
            Kids::N16(s) => of_small(s),
            Kids::N48(n) => (0..=255u8)
                .filter_map(|b| match n.slots[usize::from(b)].load(Ordering::Acquire) {
                    0 => None,
                    slot => Some((b, n.links[usize::from(slot) - 1].load(Ordering::Acquire))),
                })
                .collect(),
            Kids::N256(links) => (0..=255u8)
                .map(|b| (b, links[usize::from(b)].load(Ordering::Acquire)))
                .filter(|(_, p)| !p.is_null())
                .collect(),
        }
    }

    /// Adds `child` at byte `b`, which has none, in place when the node has room for it there:
    /// `false` when the node must be replaced by a copy with it.
    fn add_in_place(&self, b: u8, child: *mut Node<V>) -> bool {
        match self {
            Kids::N48(n) => {
                let len = n.len.load(Ordering::Relaxed);
                if len == n.links.len() {
                    return false;
                }
                // The child before its slot number: a reader that finds the slot finds it.
                n.links[len].store(child, Ordering::Release);
                n.slots[usize::from(b)].store(len as u8 + 1, Ordering::Release);
                n.len.store(len + 1, Ordering::Relaxed);
                true
            }
            Kids::N256(links) => {
                links[usize::from(b)].store(child, Ordering::Release);
                true
            }
            Kids::N4(s) => s.push(b, child),
            Kids::N16(s) => s.push(b, child),
        }
    }
}

/// What only the writer touches: the nodes and values it replaced, and the buffers it builds
/// sort keys in.
struct Writer<V> {
    nodes: Vec<*mut Node<V>>,
    values: Vec<*mut V>,
    ours: Vec<u8>,
    theirs: Vec<u8>,
}

// SAFETY: the retired pointers are owned nodes and values that only the map frees, in `drop`;
// sending the writer's state between threads moves that ownership with it.
unsafe impl<V: Send> Send for Writer<V> {}

/// The map.
pub(crate) struct Art<V> {
    root: Link<V>,
    len: AtomicUsize,
    /// Bytes taken from the allocator; only the writer raises it.
    heap: AtomicU64,
    writer: WriterCell<Writer<V>>,
    order: Order,
}

// SAFETY: the map owns its nodes and values (invariants 1 and 2); readers only load through
// `Acquire` pointers to nodes that are complete before they are published, and writers are
// serialized by the writer cell (invariant 3). With `V: Send + Sync`, sharing the map shares `&V`
// across threads and dropping it on another thread drops the values there.
unsafe impl<V: Send + Sync> Send for Art<V> {}
// SAFETY: as for `Send`: every access through `&Art` is a load of a published node or value, or
// a write inside the writer cell.
unsafe impl<V: Send + Sync> Sync for Art<V> {}

impl<V> std::fmt::Debug for Art<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Art").field("len", &self.len()).finish()
    }
}

/// A position in the map: a leaf, valid while the map lives.
pub(crate) struct Entry<'a, V> {
    leaf: &'a Leaf<V>,
}

impl<V> Clone for Entry<'_, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> Copy for Entry<'_, V> {}

impl<'a, V> Entry<'a, V> {
    /// Its key.
    pub(crate) fn key(&self) -> &'a [u8] {
        self.leaf.key()
    }

    /// Its value.
    pub(crate) fn value(&self) -> &'a V {
        let v = self.leaf.value.load(Ordering::Acquire);
        // SAFETY: a published leaf's value pointer is never null and points to a value that stays
        // allocated while the map lives (invariant 2), which the `'a` borrow of the map
        // guarantees.
        unsafe { &*v }
    }
}

/// A place in a map for a walk in order that keeps its way down the tree (FR-038): the inner
/// nodes from the root to the leaf it stands at, each with the byte of the child taken, so that
/// the next entry is found from the node above instead of from the root. It sees the keys of the
/// moment it was placed at, as any read does; the nodes of its way may have been replaced since,
/// and the ones it holds still lead to every key of that moment (invariant 1: a replaced node
/// stays as it was, and its children are either the same nodes or copies made after them).
///
/// A place belongs to the map it was placed in ([`Art::place`]) and is only moved and read
/// through that map, which checks it.
pub(crate) struct Place<V> {
    art: *const Art<V>,
    moment: usize,
    path: Vec<(*const Inner<V>, u8)>,
    leaf: *const Leaf<V>,
    /// The value its leaf had when the place got to it ([`Art::held`]); null at no leaf.
    value: *const V,
    /// The sort key of the last key it was placed at, kept for the next one.
    sort: Vec<u8>,
}

// SAFETY: a place holds pointers to nodes of a map, which it only reads through `&Art` (the map
// checks that it is its own); those nodes stay allocated while the map lives (invariant 1) and
// the map is `Sync`, so moving the place to another thread shares nothing the map does not
// already share.
unsafe impl<V: Send + Sync> Send for Place<V> {}

impl<V> Default for Place<V> {
    fn default() -> Place<V> {
        Place {
            art: ptr::null(),
            moment: 0,
            path: Vec::new(),
            leaf: ptr::null(),
            value: ptr::null(),
            sort: Vec::new(),
        }
    }
}

impl<V> std::fmt::Debug for Place<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Place").field("depth", &self.path.len()).finish()
    }
}

/// The entries from one on, in order, as the keys were when the walk began.
pub(crate) struct Walk<'a, V> {
    art: &'a Art<V>,
    place: Place<V>,
}

impl<'a, V> Iterator for Walk<'a, V> {
    type Item = Entry<'a, V>;

    fn next(&mut self) -> Option<Entry<'a, V>> {
        let e = self.art.at(&self.place)?;
        self.art.step(&mut self.place);
        Some(e)
    }
}

/// How many bytes `a` and `b` share at their start.
fn shared(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// What [`Art::weigh`] weighs with.
struct Scale<'a, V> {
    weight: &'a dyn Fn(&[u8], &V) -> u64,
    /// How many choices it has made.
    turn: std::cell::Cell<u64>,
}

impl<V> Scale<'_, V> {
    /// A number for the next choice, far from the one before it.
    fn next(&self) -> u64 {
        self.turn.set(self.turn.get() + 1);
        let mixed = self.turn.get().wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed ^ (mixed >> 31)
    }
}

impl<V> Art<V> {
    /// An empty map ordered by the sort keys `order` makes.
    pub(crate) fn new(order: Order) -> Art<V> {
        let writer =
            Writer { nodes: Vec::new(), values: Vec::new(), ours: Vec::new(), theirs: Vec::new() };
        Art {
            root: empty(),
            len: AtomicUsize::new(0),
            heap: AtomicU64::new(0),
            writer: WriterCell::new(writer),
            order,
        }
    }

    /// What a leaf and its value's box take from the allocator besides its key: the least a key
    /// adds to [`Art::heap_bytes`].
    pub(crate) const LEAF_BYTES: u64 = (size_of::<Node<V>>() + size_of::<V>()) as u64;

    /// Bytes the map holds from the allocator: its nodes, those it replaced, the keys, the boxes
    /// of the values, the lists of what it replaced and the writer's sort-key buffers. Not the
    /// values' own heap.
    pub(crate) fn heap_bytes(&self) -> u64 {
        self.heap.load(Ordering::Relaxed)
    }

    fn grow(&self, bytes: usize) {
        self.heap.store(self.heap.load(Ordering::Relaxed) + bytes as u64, Ordering::Relaxed);
    }

    /// Number of keys.
    pub(crate) fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }

    fn sort_key(&self, key: &[u8]) -> Vec<u8> {
        let mut s = Vec::with_capacity(key.len() + 4);
        (self.order.encode)(key, &mut s);
        s
    }

    /// The node a pointer loaded from a link of the map points to.
    fn node(&self, p: *mut Node<V>) -> Option<&Node<V>> {
        // SAFETY: every non-null pointer in a link of the map was published with `Release` after
        // its node was complete, and the node stays allocated while the map lives (invariant 1),
        // which the borrow of `&self` guarantees.
        (!p.is_null()).then(|| unsafe { &*p })
    }

    fn load(&self, link: &Link<V>) -> Option<&Node<V>> {
        self.node(link.load(Ordering::Acquire))
    }

    /// The keys a read starting now sees: those numbered up to the count.
    fn moment(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }

    /// The first (or, with `back`, the last) leaf under `n` that a read at `moment` sees.
    fn edge_leaf<'a>(&'a self, n: &'a Node<V>, back: bool, moment: usize) -> Option<&'a Leaf<V>> {
        match n {
            Node::Leaf(l) => (l.seq <= moment).then_some(l),
            Node::Inner(i) => self.scan(i, 0..256, back, moment),
        }
    }

    /// The first (or, with `back`, the last) leaf that a read at `moment` sees under the children
    /// of `inner` whose bytes are in `bytes`.
    fn scan<'a>(
        &'a self,
        inner: &'a Inner<V>,
        mut bytes: std::ops::Range<usize>,
        back: bool,
        moment: usize,
    ) -> Option<&'a Leaf<V>> {
        while !bytes.is_empty() {
            let (b, child) = inner.kids.edge(bytes.clone(), back)?;
            let found = self.node(child).and_then(|c| self.edge_leaf(c, back, moment));
            if found.is_some() {
                return found;
            }
            // Only leaves written after the read started: the children past it.
            match back {
                false => bytes.start = usize::from(b) + 1,
                true => bytes.end = usize::from(b),
            }
        }
        None
    }

    /// The first leaf whose sort key is at or after `s` (after it with `strict`), below `n` at
    /// `depth` bytes of `s`, that a read at `moment` sees.
    fn lower<'a>(
        &'a self,
        n: &'a Node<V>,
        s: &[u8],
        depth: usize,
        (strict, moment): (bool, usize),
    ) -> Option<&'a Leaf<V>> {
        let inner = match n {
            Node::Leaf(l) => {
                let at = (self.order.compare)(l.key(), s);
                let after = at.is_gt() || (!strict && at.is_eq());
                return (after && l.seq <= moment).then_some(l);
            }
            Node::Inner(inner) => inner,
        };
        let rest = &s[depth..];
        let k = inner.prefix.len().min(rest.len());
        match inner.prefix[..k].cmp(&rest[..k]) {
            std::cmp::Ordering::Less => return None,
            std::cmp::Ordering::Greater => return self.edge_leaf(n, false, moment),
            std::cmp::Ordering::Equal => {}
        }
        // `s` ends within the shared bytes: every key below is longer, so after it.
        if rest.len() <= inner.prefix.len() {
            return self.edge_leaf(n, false, moment);
        }
        let at = depth + inner.prefix.len();
        let b = s[at];
        let below = inner.kids.find(b).and_then(|l| self.load(l));
        if let Some(found) = below.and_then(|c| self.lower(c, s, at + 1, (strict, moment))) {
            return Some(found);
        }
        self.scan(inner, usize::from(b) + 1..256, false, moment)
    }

    /// The last leaf whose sort key is before `s`, below `n` at `depth` bytes of `s`, that a read
    /// at `moment` sees.
    fn upper<'a>(
        &'a self,
        n: &'a Node<V>,
        s: &[u8],
        depth: usize,
        moment: usize,
    ) -> Option<&'a Leaf<V>> {
        let inner = match n {
            Node::Leaf(l) => {
                let before = (self.order.compare)(l.key(), s).is_lt();
                return (before && l.seq <= moment).then_some(l);
            }
            Node::Inner(inner) => inner,
        };
        let rest = &s[depth..];
        let k = inner.prefix.len().min(rest.len());
        match inner.prefix[..k].cmp(&rest[..k]) {
            std::cmp::Ordering::Less => return self.edge_leaf(n, true, moment),
            std::cmp::Ordering::Greater => return None,
            std::cmp::Ordering::Equal => {}
        }
        if rest.len() <= inner.prefix.len() {
            return None;
        }
        let at = depth + inner.prefix.len();
        let b = s[at];
        let below = inner.kids.find(b).and_then(|l| self.load(l));
        if let Some(found) = below.and_then(|c| self.upper(c, s, at + 1, moment)) {
            return Some(found);
        }
        self.scan(inner, 0..usize::from(b), true, moment)
    }

    /// About how much what is in `[from, to)` weighs, without going over it: a node with more children than `looked` is
    /// known by some of them, one of each stretch, so that about `looked` leaves are read whatever the map holds. Which one
    /// of its stretch changes from one to the next: the versions of a key are always in the same order, and one in the
    /// middle would be of the same kind for every key.
    pub(crate) fn weigh(
        &self,
        (from, to): (&[u8], &[u8]),
        looked: usize,
        weight: &dyn Fn(&[u8], &V) -> u64,
    ) -> u64 {
        let (from, to) = (self.sort_key(from), self.sort_key(to));
        let Some(root) = self.load(&self.root) else { return 0 };
        let scale = Scale { weight, turn: std::cell::Cell::new(0) };
        self.weigh_node(root, 0, (Some(&from), Some(&to)), looked, &scale) as u64
    }

    /// [`Art::weigh`] under `n`, at `depth` bytes of the ends that still cut it.
    fn weigh_node(
        &self,
        n: &Node<V>,
        depth: usize,
        (mut from, mut to): (Option<&[u8]>, Option<&[u8]>),
        looked: usize,
        scale: &Scale<'_, V>,
    ) -> f64 {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let inner = match n {
            Node::Leaf(leaf) => {
                let before = |s: &[u8]| (self.order.compare)(leaf.key(), s).is_lt();
                let inside = !from.is_some_and(before) && to.is_none_or(before);
                let entry = Entry { leaf };
                return if inside {
                    (scale.weight)(entry.key(), entry.value()) as f64
                } else {
                    0.0
                };
            }
            Node::Inner(inner) => inner,
        };
        // Where all that is below stands against an end; `Equal` when it goes through it.
        let stands = |s: &[u8]| {
            let rest = &s[depth..];
            let k = inner.prefix.len().min(rest.len());
            match inner.prefix[..k].cmp(&rest[..k]) {
                // The end stops within the shared bytes: every key below is longer, so after it.
                Equal if rest.len() <= inner.prefix.len() => Greater,
                order => order,
            }
        };
        match from.map(stands) {
            Some(Less) => return 0.0,
            Some(Greater) => from = None,
            _ => {}
        }
        match to.map(stands) {
            Some(Greater) => return 0.0,
            Some(Less) => to = None,
            _ => {}
        }
        let at = depth + inner.prefix.len();
        let (first, last) = (from.map(|s| s[at]), to.map(|s| s[at]));
        let children = inner.kids.children();
        let inside = |b: u8| first.is_none_or(|f| b >= f) && last.is_none_or(|l| b <= l);
        let (cut, whole): (Vec<_>, Vec<_>) = children
            .into_iter()
            .filter(|(b, _)| inside(*b))
            .partition(|(b, _)| Some(*b) == first || Some(*b) == last);
        let below = |(b, child): &Child<V>, looked: usize| {
            let ends = (from.filter(|_| Some(*b) == first), to.filter(|_| Some(*b) == last));
            self.node(*child).map_or(0.0, |c| self.weigh_node(c, at + 1, ends, looked, scale))
        };
        let taken = whole.len().min(looked.max(1));
        let each = looked.checked_div(taken).unwrap_or(0).max(1);
        let chosen = (0..taken).map(|i| {
            let (start, end) = (i * whole.len() / taken, (i + 1) * whole.len() / taken);
            &whole[start + (scale.next() % (end - start) as u64) as usize]
        });
        let some: f64 = chosen.map(|child| below(child, each)).sum();
        let all = if taken == 0 { 0.0 } else { some * whole.len() as f64 / taken as f64 };
        all + cut.iter().map(|child| below(child, looked)).sum::<f64>()
    }

    fn entry<'a>(&'a self, leaf: Option<&'a Leaf<V>>) -> Option<Entry<'a, V>> {
        leaf.map(|leaf| Entry { leaf })
    }

    /// The first entry whose sort key is at or after `s` (after it with `strict`).
    fn bound(&self, s: &[u8], strict: bool) -> Option<Entry<'_, V>> {
        let moment = self.moment();
        let root = self.load(&self.root)?;
        self.entry(self.lower(root, s, 0, (strict, moment)))
    }

    /// The first entry at or after `key`.
    pub(crate) fn seek(&self, key: &[u8]) -> Option<Entry<'_, V>> {
        self.bound(&self.sort_key(key), false)
    }

    /// The first entry after `key`.
    pub(crate) fn after(&self, key: &[u8]) -> Option<Entry<'_, V>> {
        self.bound(&self.sort_key(key), true)
    }

    /// The last entry before `key`.
    pub(crate) fn before(&self, key: &[u8]) -> Option<Entry<'_, V>> {
        let moment = self.moment();
        let root = self.load(&self.root)?;
        self.entry(self.upper(root, &self.sort_key(key), 0, moment))
    }

    /// The first entry.
    #[cfg(test)]
    pub(crate) fn first(&self) -> Option<Entry<'_, V>> {
        let moment = self.moment();
        let root = self.load(&self.root)?;
        self.entry(self.edge_leaf(root, false, moment))
    }

    /// Every entry from the first.
    pub(crate) fn iter(&self) -> Walk<'_, V> {
        let mut place = Place::default();
        self.place_first(&mut place);
        Walk { art: self, place }
    }

    /// The entries after `key`.
    pub(crate) fn walk_after(&self, key: &[u8]) -> Walk<'_, V> {
        let mut place = Place::default();
        self.place(key, true, &mut place);
        Walk { art: self, place }
    }

    /// Puts `at` at the first entry at or after `key` (after it with `strict`), or at none.
    pub(crate) fn place(&self, key: &[u8], strict: bool, at: &mut Place<V>) {
        let mut sort = std::mem::take(&mut at.sort);
        sort.clear();
        (self.order.encode)(key, &mut sort);
        self.start(at);
        if let Some(root) = self.load(&self.root) {
            at.leaf = self.lower_placed(root, &sort, 0, strict, at).unwrap_or(ptr::null());
        }
        at.value = self.value_now(at.leaf);
        at.sort = sort;
    }

    /// Puts `at` at the first entry, or at none.
    pub(crate) fn place_first(&self, at: &mut Place<V>) {
        self.start(at);
        if let Some(root) = self.load(&self.root) {
            at.leaf = self.first_placed(root, at).unwrap_or(ptr::null());
        }
        at.value = self.value_now(at.leaf);
    }

    /// Moves `at` to the entry after the one it stands at, or to none: the next child of the
    /// node above, and of the nodes above that one once theirs are done.
    pub(crate) fn step(&self, at: &mut Place<V>) {
        assert!(ptr::eq(at.art, self), "a place of another map");
        at.leaf = ptr::null();
        at.value = ptr::null();
        while let Some((inner, b)) = at.path.pop() {
            // SAFETY: the pointer was taken from a node of this map (checked above), published
            // before the place saw it, and every node stays allocated while the map lives
            // (invariant 1), which `&self` guarantees.
            let inner = unsafe { &*inner };
            if let Some(found) = self.placed_from(inner, usize::from(b) + 1, at) {
                at.leaf = found;
                at.value = self.value_now(found);
                return;
            }
        }
    }

    /// Moves `at` to the first entry after those whose sort key starts as its own does for `shared` bytes, or to none: the
    /// nodes of its way that branch beyond those bytes hold nothing else, and the way above them leads on, so it costs the
    /// same whatever the number of entries it goes past.
    pub(crate) fn step_past(&self, at: &mut Place<V>, shared: usize) {
        assert!(ptr::eq(at.art, self), "a place of another map");
        let mut depth = 0;
        let inside = at.path.iter().position(|(inner, _)| {
            // SAFETY: as in `step`: a node of this map (checked above), which stays allocated while the map lives.
            let branch = depth + unsafe { &**inner }.prefix.len();
            depth = branch + 1;
            branch >= shared
        });
        at.path.truncate(inside.unwrap_or(at.path.len()));
        self.step(at);
    }

    /// The value `leaf` has now; null without a leaf.
    fn value_now(&self, leaf: *const Leaf<V>) -> *const V {
        if leaf.is_null() {
            return ptr::null();
        }
        // SAFETY: a leaf a walk of this map found is a published leaf, which stays allocated
        // while the map lives (invariant 1), which `&self` guarantees.
        unsafe { &*leaf }.value.load(Ordering::Acquire).cast_const()
    }

    /// The entry `at` stands at: its key and the value its leaf had when the place got there.
    /// A value written again at the key since then is not this one until the place moves or is
    /// placed again, so what a reader takes of the value at different moments is of one write,
    /// and it takes it without a copy.
    pub(crate) fn held<'a>(&'a self, at: &Place<V>) -> Option<(&'a [u8], &'a V)> {
        if at.leaf.is_null() {
            return None;
        }
        assert!(ptr::eq(at.art, self), "a place of another map");
        // SAFETY: a non-null leaf of a place of this map (checked above) is a published leaf,
        // which stays allocated while the map lives (invariant 1). The place took its value
        // pointer from that leaf: it is never null and points to a value that stays allocated
        // while the map lives, also once another replaces it (invariant 2). `'a` borrows the
        // map.
        Some(unsafe { ((*at.leaf).key(), &*at.value) })
    }

    /// The entry `at` stands at.
    pub(crate) fn at<'a>(&'a self, at: &Place<V>) -> Option<Entry<'a, V>> {
        if at.leaf.is_null() {
            return None;
        }
        assert!(ptr::eq(at.art, self), "a place of another map");
        // SAFETY: a non-null leaf of a place of this map (checked above) is a published leaf,
        // which stays allocated while the map lives (invariant 1); `'a` borrows the map.
        Some(Entry { leaf: unsafe { &*at.leaf } })
    }

    /// Empties `at` for a walk of this map that sees the keys there are now.
    fn start(&self, at: &mut Place<V>) {
        at.art = self;
        at.path.clear();
        at.leaf = ptr::null();
        at.value = ptr::null();
        at.moment = self.moment();
    }

    /// The first leaf under `n` that the walk of `at` sees, with the inner nodes down to it
    /// added to its way; without one, the way is left as it was.
    fn first_placed(&self, n: &Node<V>, at: &mut Place<V>) -> Option<*const Leaf<V>> {
        match n {
            Node::Leaf(l) => (l.seq <= at.moment).then_some(ptr::from_ref(l)),
            Node::Inner(inner) => self.placed_from(inner, 0, at),
        }
    }

    /// [`Art::first_placed`] under the children of `inner` whose bytes are `from` or more.
    fn placed_from(
        &self,
        inner: &Inner<V>,
        from: usize,
        at: &mut Place<V>,
    ) -> Option<*const Leaf<V>> {
        let mut bytes = from..256;
        while let Some((b, child)) = inner.kids.edge(bytes.clone(), false) {
            at.path.push((ptr::from_ref(inner), b));
            let found = self.node(child).and_then(|c| self.first_placed(c, at));
            if found.is_some() {
                return found;
            }
            // Only leaves written after the walk began: the children past it.
            at.path.pop();
            bytes.start = usize::from(b) + 1;
        }
        None
    }

    /// [`Art::lower`] for the walk of `at`, with the inner nodes down to the leaf found added
    /// to its way; without one, the way is left as it was.
    fn lower_placed(
        &self,
        n: &Node<V>,
        s: &[u8],
        depth: usize,
        strict: bool,
        at: &mut Place<V>,
    ) -> Option<*const Leaf<V>> {
        let inner = match n {
            Node::Leaf(l) => {
                let order = (self.order.compare)(l.key(), s);
                let after = order.is_gt() || (!strict && order.is_eq());
                return (after && l.seq <= at.moment).then_some(ptr::from_ref(l));
            }
            Node::Inner(inner) => inner,
        };
        let rest = &s[depth..];
        let k = inner.prefix.len().min(rest.len());
        match inner.prefix[..k].cmp(&rest[..k]) {
            std::cmp::Ordering::Less => return None,
            std::cmp::Ordering::Greater => return self.placed_from(inner, 0, at),
            std::cmp::Ordering::Equal => {}
        }
        // `s` ends within the shared bytes: every key below is longer, so after it.
        if rest.len() <= inner.prefix.len() {
            return self.placed_from(inner, 0, at);
        }
        let next = depth + inner.prefix.len();
        let b = s[next];
        if let Some(child) = inner.kids.find(b).and_then(|l| self.load(l)) {
            at.path.push((ptr::from_ref(inner), b));
            let found = self.lower_placed(child, s, next + 1, strict, at);
            if found.is_some() {
                return found;
            }
            at.path.pop();
        }
        self.placed_from(inner, usize::from(b) + 1, at)
    }

    /// Adds `value` at `key`; a value already there is replaced, and returned: it stays readable
    /// until the map drops, for readers that hold it. Panics when the sort key of `key` is the
    /// start of another's, or another's is the start of it.
    pub(crate) fn insert(&self, key: impl AsRef<[u8]>, value: V) -> Option<&V> {
        self.insert_owned(key.as_ref().into(), value)
    }

    /// [`Art::insert`] of a key the leaf can keep as it is.
    pub(crate) fn insert_owned(&self, key: Box<[u8]>, value: V) -> Option<&V> {
        self.writer.with(|w| {
            let buffers = w.ours.capacity() + w.theirs.capacity();
            let mut ours = std::mem::take(&mut w.ours);
            ours.clear();
            (self.order.encode)(&key, &mut ours);
            let out = self.insert_as_writer(w, &ours, key, value);
            w.ours = ours;
            // The buffers only grow, to the longest sort key.
            self.grow(w.ours.capacity() + w.theirs.capacity() - buffers);
            out
        })
    }

    fn insert_as_writer(
        &self,
        w: &mut Writer<V>,
        s: &[u8],
        key: Box<[u8]>,
        value: V,
    ) -> Option<&V> {
        // The value is boxed only where it goes in, after the checks that may panic.
        let mut link = &self.root;
        let mut depth = 0;
        loop {
            let at = link.load(Ordering::Acquire);
            let Some(n) = self.node(at) else {
                // The empty root.
                link.store(self.leaf(key, value), Ordering::Release);
                break;
            };
            match n {
                Node::Leaf(l) => {
                    w.theirs.clear();
                    (self.order.encode)(l.key(), &mut w.theirs);
                    let theirs_sort = &w.theirs;
                    if theirs_sort.as_slice() == s {
                        let old = l.value.swap(Box::into_raw(Box::new(value)), Ordering::AcqRel);
                        self.grow(size_of::<V>());
                        retire(self, &mut w.values, old);
                        // SAFETY: the old value stays allocated in the retired list until the
                        // map drops (invariant 2), and `&self` keeps the map alive for the
                        // returned borrow.
                        return Some(unsafe { &*old });
                    }
                    let common = shared(&theirs_sort[depth..], &s[depth..]);
                    let cut = depth + common;
                    assert!(
                        cut < theirs_sort.len() && cut < s.len(),
                        "a sort key that is the start of another"
                    );
                    let prefix: Box<[u8]> = s[depth..cut].into();
                    let (b_theirs, b_ours) = (theirs_sort[cut], s[cut]);
                    let fresh = self.leaf(key, value);
                    let kids = match b_theirs < b_ours {
                        true => [(b_theirs, at), (b_ours, fresh)],
                        false => [(b_ours, fresh), (b_theirs, at)],
                    };
                    let node = self.inner(prefix, Kids::build(&kids));
                    // The leaf moves under the new node, which takes its place.
                    link.store(node, Ordering::Release);
                    break;
                }
                Node::Inner(inner) => {
                    let common = shared(&inner.prefix, &s[depth..]);
                    if common < inner.prefix.len() {
                        let ours = depth + common;
                        assert!(ours < s.len(), "a sort key that is the start of another");
                        // A copy below the shared part, then a new node over it and the leaf.
                        let below = self.inner(
                            inner.prefix[common + 1..].into(),
                            Kids::build(&inner.kids.children()),
                        );
                        let b_theirs = inner.prefix[common];
                        let b_ours = s[ours];
                        let prefix: Box<[u8]> = s[depth..ours].into();
                        let fresh = self.leaf(key, value);
                        let kids = match b_theirs < b_ours {
                            true => [(b_theirs, below), (b_ours, fresh)],
                            false => [(b_ours, fresh), (b_theirs, below)],
                        };
                        self.replace(w, link, self.inner(prefix, Kids::build(&kids)));
                        break;
                    }
                    depth += inner.prefix.len();
                    assert!(depth < s.len(), "a sort key that is the start of another");
                    let b = s[depth];
                    if let Some(child) = inner.kids.find(b) {
                        link = child;
                        depth += 1;
                        continue;
                    }
                    let fresh = self.leaf(key, value);
                    if !inner.kids.add_in_place(b, fresh) {
                        let mut kids = inner.kids.children();
                        let at = kids.partition_point(|c| c.0 < b);
                        kids.insert(at, (b, fresh));
                        let prefix = inner.prefix.clone();
                        self.replace(w, link, self.inner(prefix, Kids::build(&kids)));
                    }
                    break;
                }
            }
        }
        // The leaf is in place: reads that start from now on see it.
        self.len.store(self.len.load(Ordering::Relaxed) + 1, Ordering::Release);
        None
    }

    /// A new inner node, counted.
    fn inner(&self, prefix: Box<[u8]>, kids: Kids<V>) -> *mut Node<V> {
        self.grow(size_of::<Node<V>>() + prefix.len() + kids.heap_bytes());
        Box::into_raw(Box::new(Node::Inner(Inner { prefix, kids })))
    }

    /// A new leaf, numbered after the keys there are; only the writer calls it, once per insert.
    fn leaf(&self, key: Box<[u8]>, value: V) -> *mut Node<V> {
        let seq = self.len.load(Ordering::Relaxed) + 1;
        self.grow(key.len() + Self::LEAF_BYTES as usize);
        let value = AtomicPtr::new(Box::into_raw(Box::new(value)));
        let leaf = Leaf { key, seq, value };
        Box::into_raw(Box::new(Node::Leaf(leaf)))
    }

    /// Publishes `node` at `link` and keeps the node it replaces until the map drops.
    fn replace(&self, w: &mut Writer<V>, link: &Link<V>, node: *mut Node<V>) {
        let old = link.swap(node, Ordering::AcqRel);
        retire(self, &mut w.nodes, old);
    }
}

/// Keeps `old` in a list of what the writer replaced, counting what the list grows by.
fn retire<V, T>(art: &Art<V>, list: &mut Vec<*mut T>, old: *mut T) {
    let before = list.capacity();
    list.push(old);
    art.grow((list.capacity() - before) * size_of::<*mut T>());
}

/// The nodes and values of a map taken out of it to be freed a few at a time
/// ([`Art::teardown`]): a map of millions of keys took a shard 170 ms to free at once. What a
/// teardown has not freed when it drops is freed then.
pub(crate) struct Teardown<V> {
    values: Vec<*mut V>,
    retired: Vec<*mut Node<V>>,
    stack: Vec<*mut Node<V>>,
}

// SAFETY: the teardown owns the nodes and values it holds, which nobody else reaches any more
// (they left their map with `&mut`); sending it moves that ownership.
unsafe impl<V: Send> Send for Teardown<V> {}

impl<V> Teardown<V> {
    /// Frees up to `budget` nodes and values; whether all are freed.
    pub(crate) fn step(&mut self, budget: usize) -> bool {
        let mut left = budget;
        while left > 0 {
            left -= 1;
            if let Some(v) = self.values.pop() {
                // SAFETY: a retired value, allocated by `Box::into_raw` in `insert`, in no leaf
                // and reached by nobody (the map gave it up with `&mut`).
                drop(unsafe { Box::from_raw(v) });
            } else if let Some(n) = self.retired.pop() {
                // SAFETY: a retired inner node, allocated by `Box::into_raw`, out of the tree;
                // its links do not own its children, which are in the tree or retired too.
                drop(unsafe { Box::from_raw(n) });
            } else if let Some(p) = self.stack.pop() {
                if p.is_null() {
                    continue;
                }
                // SAFETY: a node of the tree, allocated by `Box::into_raw` and reachable from
                // the root once; nobody reads the tree any more.
                let node = unsafe { Box::from_raw(p) };
                match &*node {
                    Node::Leaf(l) => {
                        // SAFETY: a leaf's current value, allocated by `Box::into_raw` in
                        // `insert` and in no other leaf or list.
                        drop(unsafe { Box::from_raw(l.value.load(Ordering::Relaxed)) });
                    }
                    Node::Inner(i) => self.stack.extend(i.kids.children().into_iter().map(|c| c.1)),
                }
            } else {
                return true;
            }
        }
        self.values.is_empty() && self.retired.is_empty() && self.stack.is_empty()
    }
}

impl<V> Drop for Teardown<V> {
    fn drop(&mut self) {
        while !self.step(usize::MAX) {}
    }
}

impl<V> Art<V> {
    /// Takes every node and value out of the map, which is left empty, to be freed a few at a
    /// time.
    pub(crate) fn teardown(&mut self) -> Teardown<V> {
        let w = self.writer.get_mut();
        let root = self.root.swap(ptr::null_mut(), Ordering::Relaxed);
        self.len.store(0, Ordering::Relaxed);
        Teardown {
            values: std::mem::take(&mut w.values),
            retired: std::mem::take(&mut w.nodes),
            stack: vec![root],
        }
    }
}

impl<V> Drop for Art<V> {
    fn drop(&mut self) {
        let w = self.writer.get_mut();
        for v in w.values.drain(..) {
            // SAFETY: a retired value was allocated by `Box::into_raw` in `insert`, is no longer
            // in any leaf, and nobody reads it once the map is dropped (`&mut self`).
            drop(unsafe { Box::from_raw(v) });
        }
        for n in w.nodes.drain(..) {
            // SAFETY: a retired node was allocated by `Box::into_raw` and is no longer in the
            // tree; it is always an inner node, whose children are not its own (they are in the
            // tree or retired too), and dropping it frees only its own memory: links do not own.
            drop(unsafe { Box::from_raw(n) });
        }
        let mut stack = vec![self.root.load(Ordering::Relaxed)];
        while let Some(p) = stack.pop() {
            if p.is_null() {
                continue;
            }
            // SAFETY: every node in the tree was allocated by `Box::into_raw` and is reachable
            // from the root once; with `&mut self` nobody else reads it.
            let node = unsafe { Box::from_raw(p) };
            match &*node {
                Node::Leaf(l) => {
                    // SAFETY: a leaf's current value, allocated by `Box::into_raw` in `insert`
                    // and in no other leaf or list.
                    drop(unsafe { Box::from_raw(l.value.load(Ordering::Relaxed)) });
                }
                Node::Inner(i) => stack.extend(i.kids.children().into_iter().map(|c| c.1)),
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn map() -> Art<u64> {
        Art::new(BYTES_ORDER)
    }

    fn keys(m: &Art<u64>) -> Vec<Vec<u8>> {
        m.iter().map(|e| e.key().to_vec()).collect()
    }

    #[test]
    fn a_map_is_weighed_by_some_of_its_leaves() {
        let m = map();
        let key = |table: u8, i: u32| [&[1, table][..], &i.to_be_bytes()].concat();
        (0..3_000).for_each(|i| assert!(m.insert(key(2, i), 7).is_none()));
        (0..30_000).for_each(|i| assert!(m.insert(key(3, i * 5), 7).is_none()));
        let read = std::cell::Cell::new(0);
        let weigh = |from: &[u8], to: &[u8], looked| {
            read.set(0);
            let weight = |_: &[u8], value: &u64| {
                read.set(read.get() + 1);
                *value
            };
            m.weigh((from, to), looked, &weight)
        };
        // With all of them it is what there is, also from the middle of a table to that of another.
        assert_eq!(weigh(&[1, 2], &[1, 3], usize::MAX), 3_000 * 7);
        assert_eq!(weigh(&key(2, 1_000), &key(3, 501), usize::MAX), (2_000 + 101) * 7);
        assert_eq!(weigh(&[1, 4], &[9], 100), 0);
        assert_eq!(weigh(&[0], &[1, 2], 100), 0);
        assert_eq!(weigh(&[0], &[9], usize::MAX), 33_000 * 7);
        // With some it is about that, a tenth more or less, and not many more are read.
        let cases = [
            ((vec![1, 2], vec![1, 3]), 3_000u64),
            ((vec![1, 3], vec![1, 4]), 30_000),
            ((key(3, 20_000), key(3, 120_000)), 20_000),
        ];
        for ((from, to), rows) in cases {
            let about = weigh(&from, &to, 500);
            assert!(about.abs_diff(rows * 7) <= rows * 7 / 10, "{about} for {rows} rows");
            assert!(read.get() < 3_000, "{} leaves read", read.get());
        }
        assert_eq!(map().weigh((&[], &[9]), 10, &|_, v| *v), 0);
    }

    /// The versions of a key come in the same order for all of them, and the two do not weigh the same.
    #[test]
    fn the_leaves_that_are_read_are_not_all_of_a_kind() {
        let m = map();
        for i in 0..12_000u32 {
            for (version, weight) in [(1, 100), (2, 10)] {
                assert!(m.insert([&i.to_be_bytes()[..], &[version]].concat(), weight).is_none());
            }
        }
        let about = m.weigh((&[0], &[9]), 2_000, &|_, v| *v);
        assert!(about.abs_diff(1_320_000) <= 1_320_000 / 10, "{about}");
    }

    /// A value that counts how many of its kind are alive.
    struct Counted(Arc<()>);

    #[test]
    fn a_teardown_frees_a_few_nodes_and_values_per_step_and_the_rest_when_dropped() {
        let alive = Arc::new(());
        let n: u32 = if cfg!(miri) { 60 } else { 3000 };
        let mut m: Art<Counted> = Art::new(BYTES_ORDER);
        for k in 0..n {
            m.insert(k.to_be_bytes(), Counted(alive.clone()));
        }
        // Written again: the replaced values are retired, and freed by the teardown too.
        for k in 0..n / 2 {
            m.insert(k.to_be_bytes(), Counted(alive.clone()));
        }
        let before = Arc::strong_count(&alive);
        assert_eq!(before, 1 + n as usize + n as usize / 2);
        let mut t = m.teardown();
        assert_eq!((m.len(), m.iter().count()), (0, 0), "the map is left empty");
        assert!(!t.step(10));
        assert!(Arc::strong_count(&alive) < before, "a step frees some");
        assert!(Arc::strong_count(&alive) >= before - 10, "and no more than its budget");
        let mut steps = 1;
        while !t.step(100) {
            steps += 1;
        }
        assert_eq!(Arc::strong_count(&alive), 1, "every value freed");
        assert!(steps > n as usize / 100, "{steps} steps");
        drop(m);
        // A teardown dropped half way frees the rest.
        let mut m: Art<Counted> = Art::new(BYTES_ORDER);
        for k in 0..n {
            m.insert(k.to_be_bytes(), Counted(alive.clone()));
        }
        let mut t = m.teardown();
        t.step(5);
        drop(t);
        assert_eq!(Arc::strong_count(&alive), 1);
        assert_eq!(Arc::strong_count(&Counted(alive.clone()).0), 2, "a value holds one count");
    }

    #[test]
    fn keys_come_back_in_order_and_a_key_written_twice_keeps_the_last_value() {
        let m = map();
        for (k, v) in [(b"m", 1), (b"c", 2), (b"x", 3), (b"c", 4)] {
            m.insert(k, v);
        }
        let all: Vec<(Vec<u8>, u64)> = m.iter().map(|e| (e.key().to_vec(), *e.value())).collect();
        assert_eq!(all, vec![(b"c".to_vec(), 4), (b"m".to_vec(), 1), (b"x".to_vec(), 3)]);
        assert_eq!(m.len(), 3);
        assert_eq!(m.seek(b"d").map(|e| e.key().to_vec()), Some(b"m".to_vec()));
        assert_eq!(m.seek(b"m").map(|e| e.key().to_vec()), Some(b"m".to_vec()));
        assert_eq!(m.after(b"m").map(|e| e.key().to_vec()), Some(b"x".to_vec()));
        assert_eq!(m.before(b"m").map(|e| e.key().to_vec()), Some(b"c".to_vec()));
        assert!(m.before(b"c").is_none());
        assert!(m.seek(b"y").is_none());
        assert_eq!(m.insert(b"x", 9), Some(&3));
        assert!(
            map().first().is_none() && map().seek(b"").is_none() && map().before(b"z").is_none()
        );
    }

    #[test]
    fn nodes_grow_through_every_size_and_keep_their_order() {
        // 256 children under one node, added out of order, and under each a few more that share
        // bytes with it: nodes of 4, 16, 48 and 256 and cut shared bytes.
        let m = map();
        let mut want = Vec::new();
        for i in 0..256u32 {
            let b = (i * 167 % 256) as u8;
            for tail in [&b"aaa"[..], b"aab", b"b"] {
                let k = [&[7, b][..], tail].concat();
                m.insert(&k, u64::from(b));
                want.push(k);
            }
        }
        want.sort();
        assert_eq!(keys(&m), want);
        assert_eq!(m.len(), want.len());
        for (i, k) in want.iter().enumerate() {
            assert_eq!(m.seek(k).map(|e| e.key()), Some(k.as_slice()));
            assert_eq!(m.after(k).map(|e| e.key()), want.get(i + 1).map(|k| k.as_slice()));
            let prev = i.checked_sub(1).map(|p| want[p].as_slice());
            assert_eq!(m.before(k).map(|e| e.key()), prev);
        }
        // Keys between, before and after every stored one.
        assert_eq!(m.seek(&[7]).map(|e| e.key()), Some(want[0].as_slice()));
        assert_eq!(m.seek(&[7, 3, b'a', b'a', b'c']).map(|e| e.key()), Some(&[7, 3, b'b'][..]));
        assert_eq!(
            m.before(&[7, 3, b'a', b'b']).map(|e| e.key()),
            Some(&[7, 3, b'a', b'a', b'b'][..])
        );
        assert!(m.seek(&[8]).is_none() && m.before(&[7]).is_none());
        assert_eq!(m.before(&[8]).map(|e| e.key()), want.last().map(|k| k.as_slice()));
    }

    #[test]
    fn a_read_passes_over_the_keys_written_after_it_started() {
        let m = map();
        // Numbered 1 to 4: "m", then "c" and "x" around it, then "a" under the same node.
        for k in [b"m", b"c", b"x", b"a"] {
            m.insert(k, 0);
        }
        let root = m.load(&m.root).expect("a root");
        let leaf_key = |l: Option<&Leaf<u64>>| l.map(|l| l.key().to_vec());
        assert_eq!(leaf_key(m.edge_leaf(root, false, 1)), Some(b"m".to_vec()));
        assert_eq!(leaf_key(m.edge_leaf(root, true, 2)), Some(b"m".to_vec()));
        assert_eq!(leaf_key(m.edge_leaf(root, false, 3)), Some(b"c".to_vec()));
        assert_eq!(leaf_key(m.edge_leaf(root, false, 0)), None);
        assert_eq!(leaf_key(m.lower(root, b"d", 0, (false, 2))), Some(b"m".to_vec()));
        assert_eq!(leaf_key(m.lower(root, b"n", 0, (false, 2))), None);
        assert_eq!(leaf_key(m.lower(root, b"a", 0, (false, 3))), Some(b"c".to_vec()));
        assert_eq!(leaf_key(m.upper(root, b"z", 0, 2)), Some(b"m".to_vec()));
        assert_eq!(leaf_key(m.upper(root, b"l", 0, 1)), None);
        assert_eq!(leaf_key(m.upper(root, b"d", 0, 3)), Some(b"c".to_vec()));
        assert_eq!(m.first().map(|e| e.key().to_vec()), Some(b"a".to_vec()));
    }

    #[test]
    fn a_place_holds_the_value_its_leaf_had_when_it_got_there() {
        let m = map();
        m.insert(b"a", 1);
        m.insert(b"b", 2);
        let mut at = Place::default();
        assert!(m.held(&at).is_none(), "never placed");
        m.place(b"a", false, &mut at);
        assert_eq!(m.held(&at), Some((&b"a"[..], &1)));
        // Written again at its key: the place keeps the value it found, and the leaf has the
        // new one.
        m.insert(b"a", 7);
        assert_eq!(m.held(&at), Some((&b"a"[..], &1)));
        assert_eq!(m.at(&at).map(|e| *e.value()), Some(7));
        m.step(&mut at);
        assert_eq!(m.held(&at), Some((&b"b"[..], &2)));
        m.step(&mut at);
        assert!(m.held(&at).is_none(), "past the last entry");
        // Placed again, it has the value of now.
        m.place(b"a", false, &mut at);
        assert_eq!(m.held(&at), Some((&b"a"[..], &7)));
        m.insert(b"a", 9);
        m.place_first(&mut at);
        assert_eq!(m.held(&at), Some((&b"a"[..], &9)));
    }

    #[test]
    #[should_panic(expected = "the start of another")]
    fn a_key_that_starts_another_is_refused() {
        let m = map();
        m.insert(b"abc", 1);
        m.insert(b"ab", 2);
    }

    #[test]
    fn a_reader_that_holds_a_replaced_value_or_node_keeps_reading_it() {
        let m = map();
        m.insert(b"k1", 1);
        let held = m.seek(b"k1").expect("k1");
        let held_value = held.value();
        // The root splits and grows under the held entry.
        for i in 0..40u8 {
            m.insert([b'k', b'2', i], u64::from(i));
        }
        m.insert(b"k1", 2);
        assert_eq!((held.key(), *held_value, *held.value()), (&b"k1"[..], 1, 2));
        let after = m.walk_after(held.key()).next().map(|e| e.key().to_vec());
        assert_eq!(after, Some(vec![b'k', b'2', 0]));
        assert_eq!(*m.seek(b"k1").expect("k1").value(), 2);
    }

    /// xorshift64*.
    fn draws(mut state: u64) -> impl FnMut() -> u64 {
        move || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    /// Keys of two to five bytes over a small alphabet, none the start of another (they end
    /// with a byte no other position holds): shared starts, and nodes of every size.
    fn random_keys(seed: u64, n: usize) -> Vec<Vec<u8>> {
        let mut next = draws(seed);
        (0..n)
            .map(|_| {
                let len = 1 + (next() % 4) as usize;
                let mut k: Vec<u8> = (0..len).map(|_| (next() % 40) as u8).collect();
                k.push(0xFF);
                k
            })
            .collect()
    }

    /// The keys a place gives from where it stands to the end.
    fn rest(m: &Art<u64>, at: &mut Place<u64>) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(e) = m.at(at) {
            out.push(e.key().to_vec());
            m.step(at);
        }
        out
    }

    #[test]
    fn a_place_walks_the_keys_after_it_as_a_search_of_each_one_finds_them() {
        // FR-038: the walk that keeps its way down the tree gives what `seek` and `after` give
        // from the root, from any key, present or not. Fewer seeds and keys under Miri, the same
        // cases.
        let (seeds, n, probes) = if cfg!(miri) { (2, 60, 6) } else { (20, 600, 80) };
        for seed in 1..=seeds {
            let m = map();
            let keys = random_keys(seed, n);
            for (i, k) in keys.iter().enumerate() {
                m.insert(k, i as u64);
            }
            let mut sorted = keys.clone();
            sorted.sort();
            sorted.dedup();
            let mut at = Place::default();
            m.place_first(&mut at);
            assert_eq!(rest(&m, &mut at), sorted, "seed {seed}");
            for probe in random_keys(seed + 100, probes).iter().chain(sorted.iter().step_by(37)) {
                for strict in [false, true] {
                    let from = sorted.partition_point(|k| match strict {
                        true => k <= probe,
                        false => k < probe,
                    });
                    m.place(probe, strict, &mut at);
                    let found = m.at(&at).map(|e| e.key().to_vec());
                    let searched = match strict {
                        true => m.after(probe),
                        false => m.seek(probe),
                    };
                    assert_eq!(found, searched.map(|e| e.key().to_vec()), "seed {seed}");
                    assert_eq!(rest(&m, &mut at), sorted[from..], "seed {seed} {probe:?}");
                }
            }
        }
    }

    #[test]
    fn a_place_goes_past_the_keys_that_start_alike_wherever_it_stands_among_them() {
        let m = map();
        let mut all: Vec<Vec<u8>> = random_keys(7, 600);
        // Many that start alike, among them the first and the last ones, and some alone.
        for start in [b"\x00\x01".as_slice(), b"mid", b"n", b"\xFE\xFE\xFE"] {
            all.extend((0..300u16).map(|i| [start, &i.to_be_bytes(), &[7, 7]].concat()));
        }
        for (n, k) in all.iter().enumerate() {
            m.insert(k.as_slice(), n as u64);
        }
        let keys = keys(&m);
        let mut at = Place::default();
        for shared in 1..=4 {
            for (i, k) in keys.iter().enumerate() {
                m.place(k, false, &mut at);
                m.step_past(&mut at, shared);
                let alike = |other: &&Vec<u8>| other.get(..shared) == k.get(..shared);
                let next = i + keys[i..].iter().take_while(alike).count();
                let want = if k.len() < shared { continue } else { keys.get(next) };
                assert_eq!(m.at(&at).map(|e| e.key().to_vec()).as_ref(), want, "{k:?} {shared}");
                // It walks on from there.
                m.step(&mut at);
                assert_eq!(m.at(&at).map(|e| e.key().to_vec()).as_ref(), keys.get(next + 1));
            }
        }
    }

    #[test]
    fn a_place_keeps_the_keys_of_its_moment_while_the_map_grows_under_it() {
        // The nodes of its way are replaced by copies as keys come (a node that fills, shared
        // bytes that are cut, a leaf that becomes a node): the walk gives every key there was
        // when it was placed, in order, and none of the later ones. Fewer under Miri.
        let (seeds, n, coming) = if cfg!(miri) { (2, 40, 400) } else { (10, 300, 3000) };
        for seed in 1..=seeds {
            let m = map();
            let first = random_keys(seed, n);
            for (i, k) in first.iter().enumerate() {
                m.insert(k, i as u64);
            }
            let mut sorted = first.clone();
            sorted.sort();
            sorted.dedup();
            let mut at = Place::default();
            m.place(&sorted[sorted.len() / 3], false, &mut at);
            let mut walked = Vec::new();
            let mut later = random_keys(seed + 50, coming).into_iter();
            while let Some(e) = m.at(&at) {
                walked.push(e.key().to_vec());
                // Keys keep coming between two steps.
                for k in later.by_ref().take(8) {
                    m.insert(&k, 0);
                }
                m.step(&mut at);
            }
            assert_eq!(walked, sorted[sorted.len() / 3..], "seed {seed}");
        }
    }

    #[test]
    fn a_place_of_an_empty_map_or_past_the_last_key_stands_nowhere() {
        let m = map();
        let mut at = Place::default();
        assert!(m.at(&at).is_none(), "never placed");
        m.place_first(&mut at);
        assert!(m.at(&at).is_none());
        m.place(b"a", false, &mut at);
        assert!(m.at(&at).is_none());
        m.step(&mut at);
        assert!(m.at(&at).is_none(), "a step from nowhere stays there");
        m.insert(b"k", 1);
        m.place(b"k", true, &mut at);
        assert!(m.at(&at).is_none());
        m.place(b"k", false, &mut at);
        assert_eq!(m.at(&at).map(|e| *e.value()), Some(1));
        m.step(&mut at);
        assert!(m.at(&at).is_none());
        assert!(format!("{at:?}").contains("Place"));
    }

    #[test]
    #[should_panic(expected = "a place of another map")]
    fn a_place_is_read_only_through_its_own_map() {
        let (m, other) = (map(), map());
        m.insert(b"k", 1);
        other.insert(b"k", 2);
        let mut at = Place::default();
        m.place_first(&mut at);
        let _ = other.at(&at);
    }

    #[test]
    #[should_panic(expected = "a place of another map")]
    fn a_place_is_moved_only_through_its_own_map() {
        let (m, other) = (map(), map());
        m.insert(b"k", 1);
        let mut at = Place::default();
        m.place_first(&mut at);
        other.step(&mut at);
    }

    #[test]
    fn places_on_other_threads_walk_whole_moments_while_one_writes() {
        // Small enough for Miri.
        let n: u64 = if cfg!(miri) { 60 } else { 20_000 };
        let m = Arc::new(map());
        let readers: Vec<_> = (0..3)
            .map(|r| {
                let m = m.clone();
                std::thread::spawn(move || {
                    let mut at = Place::default();
                    let mut seen = 0;
                    while seen < n {
                        // Keys are written in order: a walk from a key gives the keys from it
                        // up to those there were when it was placed, each with its value.
                        let from = (seen / 2 + r) % n.max(1);
                        let before = m.len() as u64;
                        m.place(&from.to_be_bytes(), false, &mut at);
                        let mut expect = from;
                        while let Some(e) = m.at(&at) {
                            assert_eq!(e.key(), expect.to_be_bytes());
                            assert_eq!(*e.value(), expect);
                            expect += 1;
                            m.step(&mut at);
                        }
                        assert!(expect >= before.max(from), "{expect} of {before} from {from}");
                        seen = seen.max(expect);
                    }
                })
            })
            .collect();
        for i in 0..n {
            m.insert(i.to_be_bytes(), i);
        }
        for r in readers {
            r.join().expect("a reader");
        }
    }

    #[test]
    fn readers_on_other_threads_see_whole_entries_while_one_writes() {
        // Small enough for Miri.
        let n: u64 = if cfg!(miri) { 60 } else { 20_000 };
        let m = Arc::new(map());
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let m = m.clone();
                std::thread::spawn(move || {
                    let mut seen = 0;
                    while seen < n {
                        // Keys are written in order with their number as value: whatever a
                        // reader finds is a prefix, in order, each with its own value.
                        let mut expect = 0u64;
                        for e in m.iter() {
                            assert_eq!(e.key(), expect.to_be_bytes());
                            assert_eq!(*e.value(), expect);
                            expect += 1;
                        }
                        seen = seen.max(expect);
                    }
                })
            })
            .collect();
        for i in 0..n {
            m.insert(i.to_be_bytes(), i);
        }
        for r in readers {
            r.join().expect("a reader");
        }
        assert_eq!(m.len() as u64, n);
    }

    #[test]
    #[should_panic(expected = "two writers")]
    fn a_second_writer_at_the_same_time_fails_at_once() {
        let cell = WriterCell::new(0u32);
        cell.with(|_| cell.with(|_| ()));
    }
}
