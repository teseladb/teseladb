//! The rows that a statement read of a table that it changes. A row is known by its key and the write that left it, and what
//! that write left is always the same, so whoever changes it need not read it again: its write is refused if the row is no
//! longer that one.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use teseladb_rel_core::{HashMap, Oid, Session};

use crate::kv::{KvValue, ReadAt, Version};

/// How many rows are kept: more than a scan reads at a time.
const MOST: usize = 512;

/// The last rows read of a table.
pub struct KeptRows {
    rel: Oid,
    rows: RefCell<HashMap<Vec<u8>, (ReadAt, KvValue)>>,
}

/// Those of each statement in course, the last one at the end.
#[derive(Default)]
struct InUse(Vec<Weak<KeptRows>>);

impl KeptRows {
    /// Those a session keeps of a table from now on.
    pub fn start(s: &mut Session, rel: Oid) -> Rc<KeptRows> {
        let kept = Rc::new(KeptRows { rel, rows: RefCell::default() });
        let all = &mut s.slot::<InUse>().0;
        all.retain(|k| k.strong_count() > 0);
        all.push(Rc::downgrade(&kept));
        kept
    }

    /// Those of a table, if a session keeps them.
    pub fn of(s: &mut Session, rel: Oid) -> Option<Rc<KeptRows>> {
        s.slot::<InUse>().0.iter().rev().filter_map(Weak::upgrade).find(|k| k.rel == rel)
    }

    /// Keeps a row, read at a moment.
    pub fn add(&self, key: &[u8], at: ReadAt, value: &KvValue) {
        let mut rows = self.rows.borrow_mut();
        if rows.len() >= MOST {
            rows.clear();
        }
        rows.insert(key.to_vec(), (at, value.clone()));
    }

    /// What a write left at a key, if it is kept.
    pub fn left_by(&self, key: &[u8], version: Version) -> Option<KvValue> {
        self.at(key, version).map(|(_, value)| value)
    }

    /// The same, when it was read at a moment.
    pub fn read_at(&self, key: &[u8], version: Version, at: ReadAt) -> Option<KvValue> {
        self.at(key, version).filter(|(read, _)| *read == at).map(|(_, value)| value)
    }

    fn at(&self, key: &[u8], version: Version) -> Option<(ReadAt, KvValue)> {
        self.rows.borrow().get(key).filter(|(_, value)| value.version == version).cloned()
    }
}
