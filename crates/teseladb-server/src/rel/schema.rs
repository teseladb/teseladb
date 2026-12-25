//! The versions of the schemas that a session works at, which the sessions of the other shards read.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use teseladb_rel_core::Oid;
use teseladb_rel_core::services::SchemaSeen;

/// Each version plus one; zero for none. A statement writes them without a lock.
#[derive(Debug, Default)]
pub(super) struct SchemaAt {
    /// That of what the databases share.
    shared: AtomicU64,
    database: AtomicU32,
    /// That of its database.
    own: AtomicU64,
}

/// What a session has of it.
pub(super) struct Seen(pub(super) Arc<SchemaAt>);

impl SchemaSeen for Seen {
    fn add(&self, database: Oid, version: u64) {
        if database.is_valid() {
            self.0.database.store(database.0, Ordering::Relaxed);
            self.0.own.store(version + 1, Ordering::Release);
        } else {
            self.0.shared.store(version + 1, Ordering::Release);
        }
    }

    fn clear(&self) {
        self.0.shared.store(0, Ordering::Release);
        self.0.own.store(0, Ordering::Release);
    }

    fn versions(&self) -> Vec<(Oid, u64)> {
        let shared = self.0.shared.load(Ordering::Acquire);
        let own = self.0.own.load(Ordering::Acquire);
        let database = Oid(self.0.database.load(Ordering::Relaxed));
        let there = |(of, version): (Oid, u64)| Some((of, version.checked_sub(1)?));
        [(Oid::INVALID, shared), (database, own)].into_iter().filter_map(there).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_session_reads_the_versions_until_they_are_left() {
        let at = Arc::<SchemaAt>::default();
        let (mine, theirs) = (Seen(at.clone()), Seen(at));
        assert_eq!(theirs.versions(), []);
        mine.add(Oid::INVALID, 0);
        mine.add(Oid(5), 7);
        assert_eq!(theirs.versions(), [(Oid::INVALID, 0), (Oid(5), 7)]);
        mine.clear();
        assert_eq!(theirs.versions(), []);
    }
}
