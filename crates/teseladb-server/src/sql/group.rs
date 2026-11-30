//! The scheduling group of the native SQL (025 FR-028, FR-083): a group of its own next to the disk classes and the
//! folds' (`teseladb_io::engine::disk::IoGroups`), with the `sqlShares` share of each shard against the clients'
//! foreground group. A node that never receives a statement never makes it: the first statement does, on every
//! shard at once, and the callers that come meanwhile wait for that one creation.
//!
//! As the disk classes' groups, the group belongs to the engine that made it: what an engine knows of it lives in the
//! thread-locals of its shards and is forgotten when their reactors go, so an engine started again in one process
//! makes its own.

use std::cell::{Cell, RefCell};

use teseladb::engine::core::future::{ExceptionPtr, Future, make_ready_future};
use teseladb::engine::core::reactor::{create_scheduling_group, internal};
use teseladb::engine::core::scheduling::{SchedulingGroup, default_scheduling_group};
use teseladb::engine::core::shared_future::SharedPromise;
use teseladb::engine::core::smp::Smp;
use teseladb::engine::core::sstring::Sstring;

/// The name of the group, as the engine's metrics of its groups show it.
pub const GROUP_NAME: &str = "sql";

/// The shard that makes the group, so that statements on several shards share one creation.
const CREATOR_SHARD: u32 = 0;

/// On [`CREATOR_SHARD`], where the group of its engine is.
enum Creation {
    /// No statement asked for it yet.
    Absent,
    /// Being made: the statements that come meanwhile wait for it.
    Making(SharedPromise<SchedulingGroup>),
    /// Made (or, with no group left in the engine, the default group).
    Made(SchedulingGroup),
}

thread_local! {
    /// On [`CREATOR_SHARD`], the group of the engine whose shard this thread is.
    static CREATION: RefCell<Creation> = const { RefCell::new(Creation::Absent) };
    /// On every shard, the group this shard already got from [`CREATOR_SHARD`].
    static KNOWN: Cell<Option<SchedulingGroup>> = const { Cell::new(None) };
    /// Whether this shard's reactor forgets the group when it is destroyed.
    static FORGET_HOOKED: Cell<bool> = const { Cell::new(false) };
}

/// The group, if this shard already knows it; never makes it.
#[must_use]
pub fn known() -> Option<SchedulingGroup> {
    KNOWN.get()
}

/// Whether the engine made the group: whether a statement ran on the node since its engine started.
pub fn made() -> Future<bool> {
    Smp::submit_to(CREATOR_SHARD, || {
        make_ready_future(
            CREATION.with(|c| matches!(&*c.borrow(), Creation::Made(_) | Creation::Making(_))),
        )
    })
}

/// The group of the running engine, made on every shard with `shares` the first time. A group made before with other
/// shares takes `shares` on the calling shard (`setParameter sqlShares`, which reaches each shard with its next
/// statement or fragment): without it the group kept the share of the first statement for the life of the engine.
pub fn get_or_create(shares: f32) -> Future<SchedulingGroup> {
    if let Some(g) = KNOWN.get() {
        share_here(g, shares);
        return make_ready_future(g);
    }
    Smp::submit_to(CREATOR_SHARD, move || create_once(shares)).then(move |g: SchedulingGroup| {
        remember(g);
        share_here(g, shares);
        Ok::<_, ExceptionPtr>(g)
    })
}

/// Gives `g` `shares` on the calling shard when it has others; the default group, which an engine without a group
/// left gives, keeps its own.
fn share_here(g: SchedulingGroup, shares: f32) {
    if g != default_scheduling_group() && g.get_shares().to_bits() != shares.to_bits() {
        g.set_shares(shares);
    }
}

/// Gives the group `shares` on every shard at once; nothing when no statement made it yet, since the first one makes
/// it with the share of that moment. (A statement or fragment also gives its shard the share of its moment,
/// [`get_or_create`].)
pub fn set_shares(shares: f32) -> Future<()> {
    Smp::submit_to(CREATOR_SHARD, || {
        make_ready_future(CREATION.with(|c| match &*c.borrow() {
            Creation::Made(g) => Some(*g),
            Creation::Absent | Creation::Making(_) => None,
        }))
    })
    .then(move |made: Option<SchedulingGroup>| match made {
        Some(g) if g != default_scheduling_group() => {
            Smp::invoke_on_all(move || g.set_shares(shares))
        }
        Some(_) | None => make_ready_future(()),
    })
}

/// Keeps `g` on the calling shard until its reactor goes.
fn remember(g: SchedulingGroup) {
    KNOWN.set(Some(g));
    hook_forget();
}

/// Registers, once per reactor, forgetting this shard's group when the reactor is destroyed.
fn hook_forget() {
    if FORGET_HOOKED.replace(true) {
        return;
    }
    internal::at_destroy(|| {
        KNOWN.set(None);
        CREATION.with(|c| *c.borrow_mut() = Creation::Absent);
        FORGET_HOOKED.set(false);
    });
}

/// On [`CREATOR_SHARD`]: the group once made, the creation under way, or a new one that the callers until it ends
/// share.
fn create_once(shares: f32) -> Future<SchedulingGroup> {
    let ready = CREATION.with(|c| match &*c.borrow() {
        Creation::Absent => None,
        Creation::Making(p) => Some(p.get_shared_future()),
        Creation::Made(g) => Some(make_ready_future(*g)),
    });
    if let Some(f) = ready {
        return f;
    }
    hook_forget();
    let promise = SharedPromise::new();
    let made = promise.get_shared_future();
    CREATION.with(|c| *c.borrow_mut() = Creation::Making(promise));
    let name = || Sstring::from(GROUP_NAME);
    drop(create_scheduling_group(name(), name(), shares).then_wrapped(
        |done: Future<SchedulingGroup>| {
            // An engine with no group left runs the statements in the default group.
            let g = done.get().unwrap_or_else(|_| default_scheduling_group());
            let ended =
                CREATION.with(|c| std::mem::replace(&mut *c.borrow_mut(), Creation::Made(g)));
            if let Creation::Making(mut promise) = ended {
                promise.set_value(g);
            }
            make_ready_future(())
        },
    ));
    made
}
