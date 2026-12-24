//! Translated from src/backend/storage/lmgr/{lock.c,lmgr.c} of the reference (see NOTICE): the locks of the tables and the
//! advisory ones (033 FR-005, FR-006). A weak lock of a table stays in the memory of the node of its session. A strong
//! one is in the range of the locks, where those of two nodes meet, and in the memory of every node, where it waits for
//! the weak ones and stops new ones.

pub mod advisory;
pub mod codec;
pub mod counts;
pub mod functions;
pub mod lockers;
pub mod node;
pub mod tables;
pub mod view;

use std::fmt;

use teseladb_keys::rel::TableSpace;
use teseladb_range::rows::LockMode;
use teseladb_rel_core::Oid;

/// The names of the modes, from 1.
pub const MODE_NAMES: [&str; 8] = [
    "AccessShareLock",
    "RowShareLock",
    "RowExclusiveLock",
    "ShareUpdateExclusiveLock",
    "ShareLock",
    "ShareRowExclusiveLock",
    "ExclusiveLock",
    "AccessExclusiveLock",
];
/// `RowExclusiveLock`.
pub const ROW_EXCLUSIVE: u8 = 3;
/// `ShareUpdateExclusiveLock`: from it on they meet in the range of the locks.
pub const SHARE_UPDATE_EXCLUSIVE: u8 = 4;
/// `ShareLock`: from it on they conflict with a weak one.
pub const SHARE: u8 = 5;
/// `ExclusiveLock`.
pub const EXCLUSIVE: u8 = 7;
/// `AccessExclusiveLock`.
pub const ACCESS_EXCLUSIVE: u8 = 8;

/// The modes each mode conflicts with, a bit for each.
const CONFLICTS: [u16; 9] = [
    0,
    1 << 8,
    1 << 7 | 1 << 8,
    1 << 5 | 1 << 6 | 1 << 7 | 1 << 8,
    1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8,
    1 << 3 | 1 << 4 | 1 << 6 | 1 << 7 | 1 << 8,
    1 << 3 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8,
    1 << 2 | 1 << 3 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8,
    1 << 1 | 1 << 2 | 1 << 3 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8,
];

/// Whether two modes cannot be held at once by two sessions.
pub fn conflict(a: u8, b: u8) -> bool {
    CONFLICTS.get(usize::from(a)).is_some_and(|with| with & (1 << b) != 0)
}

/// Whether who has a mode stops everyone another one stops.
pub fn covers(held: u8, mode: u8) -> bool {
    let of = |mode: u8| CONFLICTS.get(usize::from(mode)).copied().unwrap_or(u16::MAX);
    of(mode) & !of(held) == 0
}

/// The name of a mode.
pub fn mode_name(mode: u8) -> &'static str {
    usize::from(mode).checked_sub(1).and_then(|m| MODE_NAMES.get(m)).copied().unwrap_or("INVALID")
}

/// The part of the locks among those of the table 0, which no table has.
const LOCKS: u32 = 0xFFFF_FFFB;

/// What is locked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Object {
    /// A table, or an index.
    Relation {
        /// Its database.
        database: Oid,
        /// The table.
        relation: Oid,
    },
    /// What the sessions agree on: a number (`kind` 1) or two (`kind` 2).
    Advisory {
        /// The database.
        database: Oid,
        /// The first number, or the high half.
        high: u32,
        /// The second, or the low half.
        low: u32,
        /// How many they are.
        kind: u16,
    },
    /// The end of a transaction.
    Transaction {
        /// Its number.
        xid: u64,
    },
    /// The end of a transaction without a number.
    Virtual {
        /// Its place among the sessions, and its number in it.
        xid: (i32, u32),
    },
}

impl Object {
    /// The name of its kind in `pg_locks`, and in `wait_event`.
    pub fn kind(&self) -> &'static str {
        match self {
            Object::Relation { .. } => "relation",
            Object::Advisory { .. } => "advisory",
            Object::Transaction { .. } => "transactionid",
            Object::Virtual { .. } => "virtualxid",
        }
    }

    /// Its key in the range of the locks; `None` for the end of a transaction, which is in its record.
    pub fn key(&self) -> Option<Vec<u8>> {
        let (database, tag, fields) = match *self {
            Object::Relation { database, relation } => (database, 0, [relation.0, 0, 0]),
            Object::Advisory { database, high, low, kind } => {
                (database, 1, [high, low, u32::from(kind)])
            }
            Object::Transaction { .. } | Object::Virtual { .. } => return None,
        };
        let mut key = TableSpace { database: database.0, table: 0 }.part(LOCKS);
        key.push(tag);
        fields.iter().for_each(|f| key.extend_from_slice(&f.to_be_bytes()));
        Some(key)
    }
}

impl fmt::Display for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Object::Relation { database, relation } => {
                write!(f, "relation {relation} of database {database}")
            }
            Object::Advisory { database, high, low, kind } => {
                write!(f, "advisory lock [{database},{high},{low},{kind}]")
            }
            Object::Transaction { xid } => write!(f, "transaction {xid}"),
            Object::Virtual { xid: (place, n) } => write!(f, "virtual transaction {place}/{n}"),
        }
    }
}

/// The lock of the range that stands for a mode of an object: two of them conflict there as their modes do.
fn in_range(mode: u8) -> LockMode {
    if mode == SHARE { LockMode::Share } else { LockMode::Update }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_conflicts_go_both_ways_and_the_range_has_the_same() {
        for a in 1..=8 {
            for b in 1..=8 {
                assert_eq!(conflict(a, b), conflict(b, a), "{a} {b}");
                if a >= SHARE_UPDATE_EXCLUSIVE && b >= SHARE_UPDATE_EXCLUSIVE {
                    assert_eq!(in_range(a).conflicts(in_range(b)), conflict(a, b), "{a} {b}");
                }
                if a < SHARE_UPDATE_EXCLUSIVE && b <= SHARE_UPDATE_EXCLUSIVE {
                    assert!(!conflict(a, b), "{a} {b}");
                }
            }
        }
        assert!(conflict(ACCESS_EXCLUSIVE, 1) && !conflict(EXCLUSIVE, 1));
        assert!((1..=8).all(|m| covers(ACCESS_EXCLUSIVE, m) && covers(m, m)));
        // `ShareLock` does not stop another like it, and those that write do.
        assert!(!covers(SHARE, ROW_EXCLUSIVE) && covers(SHARE, 2) && !covers(1, ACCESS_EXCLUSIVE));
    }
}
