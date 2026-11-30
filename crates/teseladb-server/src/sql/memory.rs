//! The SQL's part of a core's memory (025 FR-034): the share of the shard, made by its first statement with the
//! node's ceiling (a quarter of the core's memory, [`crate::memory::MemoryBudget::sql_ceiling`]), so a node without
//! SQL reserves nothing for it (FR-083). Every statement of the shard has its account in the share; the core's loop
//! reads what the share holds ([`held`]) and gives that much of the block cache up while the statements hold it.

use std::cell::RefCell;

use teseladb_columns::account::{MemoryAccount, SqlShare};

thread_local! {
    /// The share of this shard, once a statement made it.
    static SHARE: RefCell<Option<SqlShare>> = const { RefCell::new(None) };
}

/// The share of this shard, made with `ceiling` bytes by its first statement.
#[must_use]
pub fn shard_share(ceiling: usize) -> SqlShare {
    SHARE.with(|share| share.borrow_mut().get_or_insert_with(|| SqlShare::new(ceiling)).clone())
}

/// The account of a statement on this shard: it fails past `per_operation` bytes
/// (`internalQueryMaxMemoryUsageBytesPerOperation`), in the shard's share of `ceiling` bytes.
#[must_use]
pub fn account(per_operation: usize, ceiling: usize) -> MemoryAccount {
    MemoryAccount::in_share(per_operation, shard_share(ceiling))
}

/// The bytes the statements of this shard hold now, at most the share's ceiling: what the block cache gives up.
#[must_use]
pub fn held() -> u64 {
    SHARE.with(|share| share.borrow().as_ref().map_or(0, |s| s.used().min(s.ceiling()) as u64))
}

/// What the block cache of this shard's core must give up now, when it changed since the core last asked: the core's
/// loop calls it each tick and passes the bytes to `Lsm::cede_cache`.
#[must_use]
pub fn ceded_changed() -> Option<u64> {
    let now = held();
    CEDED.with(|ceded| (ceded.replace(now) != now).then_some(now))
}

thread_local! {
    /// What this shard's block cache gave up at the core's last tick.
    static CEDED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The bytes the statements of this shard hold now and the ceiling of its share (`None` before its first statement),
/// for `teseladb_sql_memory_bytes{shard}`.
#[must_use]
pub fn shard_memory() -> Option<(u64, u64)> {
    SHARE.with(|share| share.borrow().as_ref().map(|s| (s.used() as u64, s.ceiling() as u64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shard_without_statements_has_no_share_and_the_first_one_makes_it_with_its_ceiling() {
        std::thread::spawn(|| {
            assert_eq!(shard_memory(), None);
            assert_eq!(held(), 0);
            let a = account(1 << 20, 4_096);
            assert_eq!(shard_memory(), Some((0, 4_096)));
            a.add(1_000);
            assert_eq!(held(), 1_000);
            a.add(10_000);
            assert_eq!(held(), 4_096, "the block cache gives up the ceiling at most");
            let b = account(1 << 20, 99);
            assert_eq!(b.share().map(SqlShare::ceiling), Some(4_096), "one share per shard");
            assert_eq!(ceded_changed(), Some(4_096), "the core gives up the ceiling");
            assert_eq!(ceded_changed(), None, "nothing new");
            a.sub(11_000);
            assert_eq!(held(), 0, "freed, the cache takes it back");
            assert_eq!(ceded_changed(), Some(0));
        })
        .join()
        .expect("the case");
    }
}
