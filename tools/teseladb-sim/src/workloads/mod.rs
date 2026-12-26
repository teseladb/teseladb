//! Workloads: `storage` (local logs with crashes), `testkv` (a Multi-Raft cluster under
//! compare-and-swap), `lsm` (each core's log with its LSM, 004), `lsm-ingest` (an ingestion under
//! sustained writes, 004), `range-docs` (a replicated range of registers, 005), `multirange`,
//! `splits`, `relocate` and `meta2` (007), `txn-bank` and `txn-append` (transactions across two
//! ranges, 008), `rel-txn` (transactions of SQL over rows, 033), `online-ddl` (changes of a schema
//! under them, 032), `changes` (cursors over the ranges' changes, 014), `search` and `vector`
//! (search indexes over splitting ranges, 011), `embed` (their embeddings, 026), `zones` (018),
//! `authz-fence` (the authorization fence over Group 0, 013) and `tenants` (the tenants' quotas and
//! suspension, 007).

pub mod authz_fence;
mod carry;
mod changes;
pub mod data_ship;
pub mod embed;
mod idle_flush;
mod interval;
pub mod kv;
pub mod lsm;
pub mod lsm_ingest;
pub mod meta2;
pub mod multirange;
pub mod online_ddl;
pub mod range_docs;
mod rel_cluster;
pub mod rel_txn;
pub mod relocate;
pub mod search;
pub mod splits;
pub mod storage;
pub mod tenants;
pub mod txn;
pub mod txn_append;
pub mod txn_bank;
pub mod zones;

use teseladb_raftlog::Completions;
use teseladb_types::Nanos;

use crate::checkers::Violation;
use crate::world::World;

/// How many requests go on at once when what they waited for is let go: few, so that some are left for the next step.
pub(crate) const GO_ON_MOST: usize = 2;

/// Workload over the simulated world.
pub trait Workload {
    /// Name (the CLI one).
    fn name(&self) -> &'static str;
    /// The nodes run cluster cores (`World::cluster`).
    fn cluster(&self) -> bool;
    /// Limits of the nodes' clocks (research R3).
    fn clocks(&self) -> crate::clock::ClockLimits {
        crate::clock::ClockLimits::default()
    }
    /// The nodes of the run when `asked` were asked for, and which of them are non-voting (025
    /// FR-080): by default `asked`, all voting.
    fn layout(&self, asked: u32) -> (u32, Vec<teseladb_types::NodeId>) {
        (asked, Vec::new())
    }
    /// The fewest voting nodes with which what it looks at exists.
    fn least_nodes(&self) -> u32 {
        1
    }
    /// How long the last part of a run of `sim_time` is, in which there are no faults.
    fn heals_for(&self, _sim_time: Nanos) -> Nanos {
        crate::HEAL_PERIOD
    }
    /// Schedules the clients' first turns.
    fn start(&mut self, w: &mut World);
    /// A client's turn.
    fn on_client(&mut self, w: &mut World, client: u32);
    /// What a core completed.
    fn on_completions(&mut self, w: &mut World, node: u32, core: u16, c: Completions);
    /// A node is about to crash.
    fn on_crash(&mut self, w: &mut World, node: u32);
    /// A node has just recovered: durability checks.
    fn on_restart(&mut self, w: &mut World, node: u32) -> Result<(), Violation>;
    /// End of the fault window.
    fn on_heal(&mut self, w: &mut World);
    /// At the end (after the final crash and recovery of every node): liveness.
    fn finish(&mut self, w: &mut World) -> Result<(), Violation>;
    /// The clients' history, if the workload has clients.
    fn history(&self) -> Option<&crate::history::History> {
        None
    }
}
