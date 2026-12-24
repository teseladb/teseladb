//! Translated from src/backend/storage/lmgr/lock.c of the reference (see NOTICE): the locks the sessions agree on (033
//! FR-006). Those of a session and those of its transactions are of one holder, which outlives the transactions: they do
//! not conflict with each other, and one of a transaction may be of what the session already has.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_range::rows::LockMode;
use teseladb_rel_core::{SqlError, SqlResult, states};

use super::counts::Counts;
use super::node::{NodeAsk, Owner};
use super::{EXCLUSIVE, Object, SHARE, in_range};
use crate::client::{Client, Waits};
use crate::port::Cluster;

/// One of the two modes of a lock.
#[derive(Debug, Default)]
struct Hold {
    /// How many times the session has it.
    session: u64,
    /// How many times its transactions do.
    xact: Counts,
    /// The order it was taken with in the range; `None` when the exclusive one was already there.
    order: Option<u32>,
}

impl Hold {
    fn stands(&self) -> bool {
        self.session > 0 || !self.xact.is_empty()
    }
}

#[derive(Debug, Default)]
struct Grant {
    exclusive: Hold,
    shared: Hold,
}

impl Grant {
    fn hold(&mut self, mode: u8) -> &mut Hold {
        if mode == EXCLUSIVE { &mut self.exclusive } else { &mut self.shared }
    }
}

/// The locks of a session.
pub struct Advisory {
    client: Rc<RefCell<Client>>,
    held: BTreeMap<Object, Grant>,
}

impl Advisory {
    /// None yet.
    pub fn new(cluster: Rc<dyn Cluster>) -> Advisory {
        let client = Rc::new(RefCell::new(Client::holder(cluster)));
        Advisory { client, held: BTreeMap::new() }
    }

    /// Who holds them in the ranges.
    pub fn client(&self) -> &Rc<RefCell<Client>> {
        &self.client
    }

    /// Whether the session has none.
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Takes one, of the session or of its transaction of a depth: whether it has it.
    ///
    /// # Errors
    ///
    /// It waited longer than it may, or the others wait for it.
    pub fn take(
        &mut self,
        object: Object,
        mode: u8,
        depth: Option<usize>,
        waits: Waits,
    ) -> SqlResult<bool> {
        let grant = self.held.entry(object).or_default();
        if !grant.hold(mode).stands() {
            let client = &mut *self.client.borrow_mut();
            let covered = mode == SHARE && grant.exclusive.stands();
            if !covered {
                let waits = Waits { what: Some((object, mode)), ..waits };
                let taken = client.lock(&[key(object)?], in_range(mode), waits);
                if !matches!(taken.as_deref(), Ok([true])) {
                    if !grant.exclusive.stands() && !grant.shared.stands() {
                        self.held.remove(&object);
                    }
                    return taken.map(|_| false);
                }
                grant.hold(mode).order = Some(client.orders.last());
            }
            let cluster = client.cluster();
            let owner = Owner { session: cluster.session(), txn: None };
            cluster.lock(NodeAsk::Note { owner, object, mode }, false)?;
        }
        let hold = grant.hold(mode);
        match depth {
            Some(depth) => hold.xact.add(depth),
            None => hold.session += 1,
        }
        Ok(true)
    }

    /// Releases one the session has, once: whether it had it.
    pub fn release(&mut self, object: Object, mode: u8) -> SqlResult<bool> {
        let hold = self.held.get_mut(&object).map(|g| g.hold(mode));
        let Some(hold) = hold.filter(|h| h.session > 0) else { return Ok(false) };
        hold.session -= 1;
        self.sweep()?;
        Ok(true)
    }

    /// Releases all that the session has.
    pub fn release_all(&mut self) -> SqlResult<()> {
        for g in self.held.values_mut() {
            (g.exclusive.session, g.shared.session) = (0, 0);
        }
        self.sweep()
    }

    /// Gives those of the transaction to one that is being prepared, and what they are.
    ///
    /// # Errors
    ///
    /// The session has one of them too.
    pub fn hand(&mut self, to: &mut Client) -> SqlResult<Vec<(Object, u8)>> {
        let of_both = |g: &Grant| {
            let [e, s] = [&g.exclusive, &g.shared];
            (e.session > 0 || s.session > 0) && !(e.xact.is_empty() && s.xact.is_empty())
        };
        if self.held.values().any(of_both) {
            let message = "cannot PREPARE while holding both session-level and transaction-level locks on the same object";
            return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
        }
        let (stay, go): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|(_, g)| g.exclusive.session > 0 || g.shared.session > 0);
        self.held = stay;
        let keys = go.keys().map(|o| key(*o)).collect::<SqlResult<Vec<_>>>()?;
        let client = self.client.borrow();
        if let Err(e) = to.take_over(&client, &keys) {
            // The end of the transaction releases them, whichever of the two has each one by now.
            drop(client);
            self.held.extend(go);
            return Err(e);
        }
        let mut locks = Vec::new();
        for (object, g) in go {
            for (mode, hold) in [(EXCLUSIVE, &g.exclusive), (SHARE, &g.shared)] {
                if hold.stands() {
                    leave(&client, object, mode);
                    locks.push((object, mode));
                }
            }
        }
        Ok(locks)
    }

    /// The transaction of a depth joins the one that holds it.
    pub fn join(&mut self, depth: usize) {
        for g in self.held.values_mut() {
            g.exclusive.xact.join(depth);
            g.shared.xact.join(depth);
        }
    }

    /// The transaction of a depth ended, or was undone: what it had goes.
    ///
    /// # Errors
    ///
    /// The ranges did not answer. What is left to release goes with the next one, or with [`Advisory::sweep`].
    pub fn undo(&mut self, depth: usize) -> SqlResult<()> {
        for g in self.held.values_mut() {
            g.exclusive.xact.undo(depth);
            g.shared.xact.undo(depth);
        }
        self.sweep()
    }

    /// Releases in the ranges what nobody holds any more.
    pub fn sweep(&mut self) -> SqlResult<()> {
        let client = &mut *self.client.borrow_mut();
        if self.held.values().all(|g| !g.exclusive.stands() && !g.shared.stands()) {
            // Its end releases all of them at once, and with it goes its record.
            client.abort()?;
            for object in std::mem::take(&mut self.held).into_keys() {
                [EXCLUSIVE, SHARE].into_iter().for_each(|mode| leave(client, object, mode));
            }
            return Ok(());
        }
        for (object, g) in &mut self.held {
            let shared = g.shared.stands();
            if !g.exclusive.stands()
                && let Some(order) = g.exclusive.order
            {
                let covered = shared && g.shared.order.is_none();
                client.unlock(&key(*object)?, order, covered.then_some(LockMode::Share))?;
                g.exclusive.order = None;
                if covered {
                    g.shared.order = Some(client.orders.last());
                }
                leave(client, *object, EXCLUSIVE);
            }
            if !shared {
                if let Some(order) = g.shared.order.take() {
                    client.unlock(&key(*object)?, order, None)?;
                }
                leave(client, *object, SHARE);
            }
        }
        self.held.retain(|_, g| g.exclusive.stands() || g.shared.stands());
        Ok(())
    }
}

fn leave(client: &Client, object: Object, mode: u8) {
    let cluster = client.cluster();
    cluster.unlock(NodeAsk::Leave { session: cluster.session(), object, mode }, false);
}

fn key(object: Object) -> SqlResult<Vec<u8>> {
    object.key().ok_or_else(|| SqlError::internal(format!("cannot lock {object}")))
}
