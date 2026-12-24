//! The locks of the tables of a transaction (033 FR-005). A weak one meets the strong ones in the memory of its node. One
//! from `ShareUpdateExclusiveLock` on is first in the range of the locks, where it meets the others like it, and one that
//! conflicts with a weak one goes then to every node, where it waits for those there are and stops the ones that come.

use std::collections::BTreeMap;

use teseladb_rel_core::{Oid, SqlError, SqlResult};

use super::counts::Counts;
use super::node::NodeAsk;
use super::{Object, SHARE, SHARE_UPDATE_EXCLUSIVE, in_range};
use crate::client::{Client, Taken, Waits};
use crate::port::Cluster;

/// The tables, the indexes and the large values that all the databases share (`IsSharedRelation`).
const SHARED: [u32; 46] = [
    1213, 1214, 1232, 1233, 1260, 1261, 1262, 2396, 2397, 2671, 2672, 2676, 2677, 2694, 2695, 2697,
    2698, 2846, 2847, 2964, 2965, 2966, 2967, 3592, 3593, 4060, 4061, 4177, 4178, 4183, 4184, 4185,
    4186, 6000, 6001, 6002, 6100, 6114, 6115, 6243, 6244, 6245, 6246, 6247, 6302, 6303,
];

/// A table of a database as what is locked.
pub fn relation(database: Oid, relation: Oid) -> Object {
    let shared = SHARED.binary_search(&relation.0).is_ok();
    Object::Relation { database: if shared { Oid(0) } else { database }, relation }
}

/// A lock a transaction has.
#[derive(Debug, Default)]
struct Held {
    times: Counts,
    /// The order it was taken with in the range of the locks.
    order: Option<u32>,
}

/// The locks a transaction has.
#[derive(Debug, Default)]
pub struct Tables {
    held: BTreeMap<(Object, u8), Held>,
}

impl Tables {
    /// Every one it has.
    pub fn all(&self) -> Vec<(Object, u8)> {
        self.held.keys().copied().collect()
    }

    /// Once more one it has, in the transaction of a depth: whether it had it.
    pub fn again(&mut self, object: Object, mode: u8, depth: usize) -> bool {
        let held = self.held.get_mut(&(object, mode));
        held.map(|h| h.times.add(depth)).is_some()
    }

    /// Whether it has any lock of an object.
    pub fn any(&self, object: Object) -> bool {
        self.held.keys().any(|(held, _)| *held == object)
    }

    /// Whether the transaction of a depth, or one that holds it, has one.
    pub fn has(&self, object: Object, mode: u8, depth: usize) -> bool {
        self.held.get(&(object, mode)).is_some_and(|h| h.times.has(depth))
    }

    /// Notes one that was taken.
    pub fn add(&mut self, object: Object, mode: u8, order: Option<u32>, depth: usize) {
        let held = self.held.entry((object, mode)).or_default();
        held.order = order;
        held.times.add(depth);
    }

    /// Releases one, once.
    pub fn release(&mut self, client: &mut Client, object: Object, mode: u8) -> SqlResult<()> {
        let Some(held) = self.held.get_mut(&(object, mode)) else { return Ok(()) };
        held.times.take();
        if !held.times.is_empty() {
            return Ok(());
        }
        let order = held.order;
        self.held.remove(&(object, mode));
        leave(client.cluster(), object, mode);
        // Another strong one of the same table may rest on what this one left in the range.
        let strong = (object, SHARE_UPDATE_EXCLUSIVE)..=(object, u8::MAX);
        let (Some(order), None) = (order, self.held.range(strong).next()) else { return Ok(()) };
        client.unlock(&key(object)?, order, None)
    }

    /// The transaction of a depth joins the one that holds it.
    pub fn join(&mut self, depth: usize) {
        self.held.values_mut().for_each(|h| h.times.join(depth));
    }

    /// The transaction of a depth is undone, once what it had in the range is released.
    pub fn undo(&mut self, cluster: &dyn Cluster, depth: usize) {
        self.held.retain(|(object, mode), h| {
            h.times.undo(depth);
            let stays = !h.times.is_empty();
            if !stays {
                leave(cluster, *object, *mode);
            }
            stays
        });
    }

    /// The transaction ended.
    pub fn end(&mut self, cluster: &dyn Cluster) {
        if self.held.is_empty() {
            return;
        }
        let everywhere = self.held.keys().any(|(_, mode)| *mode >= SHARE);
        cluster.unlock(NodeAsk::LeaveTables { session: cluster.session() }, everywhere);
        self.held.clear();
    }
}

fn leave(cluster: &dyn Cluster, object: Object, mode: u8) {
    cluster.unlock(NodeAsk::Leave { session: cluster.session(), object, mode }, mode >= SHARE);
}

fn key(object: Object) -> SqlResult<Vec<u8>> {
    object.key().ok_or_else(|| SqlError::internal(format!("cannot lock {object}")))
}

/// Takes a lock: with which order if it is in the range, `None` when others have the table and it does not wait.
///
/// # Errors
///
/// It waited longer than it may, or the others wait for it.
pub fn take(
    client: &mut Client,
    object: Object,
    mode: u8,
    waits: Waits,
) -> SqlResult<Option<Option<u32>>> {
    let waits = Waits { what: Some((object, mode)), ..waits };
    let mut left = waits;
    let began = client.cluster().now().physical;
    loop {
        if mode < SHARE_UPDATE_EXCLUSIVE {
            match client.take(object, mode, false, left)? {
                Taken::Yes => return Ok(Some(None)),
                Taken::No => return Ok(None),
                Taken::Later => continue,
            }
        }
        let key = key(object)?;
        if client.lock(std::slice::from_ref(&key), in_range(mode), left)? != [true] {
            return Ok(None);
        }
        let order = client.orders.last();
        if waits.lock_timeout_ms != 0 {
            let gone = client.cluster().now().physical.saturating_sub(began);
            left.lock_timeout_ms = waits.lock_timeout_ms.saturating_sub(gone).max(1);
        }
        match client.take(object, mode, mode >= SHARE, left)? {
            Taken::Yes => return Ok(Some(Some(order))),
            Taken::No => return client.unlock(&key, order, None).map(|()| None),
            Taken::Later => client.unlock(&key, order, None)?,
        }
    }
}
