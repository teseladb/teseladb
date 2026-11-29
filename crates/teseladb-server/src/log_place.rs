//! Where a node's device logs run (012 FR-035, FR-038 and FR-041): one log for every core, its
//! writer on shard 0, or, for a diagnosis run, a log for each core with its writer on the core's
//! own shard, or the one log with its writer on a thread of its own.
//!
//! With the one log a write crosses to shard 0 and back before it is durable: on the one-node load
//! (run n7f) a core's sync waited 0.09 ms for the writer to take it and its answer 0.16 ms in the
//! core's mailbox, around a write to the device of 0.19 ms. A log on the core's shard has neither
//! wait, and syncs once for its core alone instead of once for all of them.

use std::io;
use std::path::Path;
use std::sync::Arc;

use teseladb_sys::process::Cpus;

use teseladb_io::device_log::{DeviceLog, DeviceLogConfig, LogBound, LogDisk, LogPort, format};
use teseladb_io::engine::NodeEngine;
use teseladb_io::engine::disk::DiskPlace;

/// The variable that gives each core of a node its own device log, for a diagnosis run on a new
/// data directory (`1`, `true` or `on`).
pub const LOG_PER_CORE_ENV: &str = "TESELADB_LOG_PER_CORE";

/// The directory of the cores' own logs under the data directory: core `k`'s log is in
/// `raftlog-cores/k/`, with the files of a device log.
pub const PER_CORE_DIR: &str = "raftlog-cores";

/// Whether `env`, the value of [`LOG_PER_CORE_ENV`], asks for a log for each core.
#[must_use]
pub fn per_core(env: Option<&str>) -> bool {
    matches!(env.map(str::trim), Some("1" | "true" | "on"))
}

/// The variable that says where the writer of the node's one log runs, for a diagnosis run:
/// `thread` gives it a thread of its own, off the shards (012 FR-041).
pub const LOG_WRITER_ENV: &str = "TESELADB_LOG_WRITER";

/// Whether `env`, the value of [`LOG_WRITER_ENV`], asks for the writer on a thread of its own.
#[must_use]
pub fn on_thread(env: Option<&str>) -> bool {
    matches!(env.map(str::trim), Some("thread"))
}

/// How a node's device logs run.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LogRun {
    /// A log for each core, on its shard (012 FR-038).
    pub(crate) per_core: bool,
    /// The one log's writer on a thread of its own (012 FR-041).
    pub(crate) on_thread: bool,
    /// The node's CPUs, for that thread.
    pub(crate) cpus: Option<Cpus>,
}

/// Whether directory `dir` holds something.
fn holds(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// Why a data directory at `root` cannot start with the logs `per_core` asks for, if it cannot:
/// it keeps its Raft log the other way, and what that log holds would not be read.
fn refusal(root: &Path, per_core: bool) -> Option<&'static str> {
    match per_core {
        true if holds(&root.join(format::DIR)) => Some(
            "the data directory keeps one Raft log for the node: TESELADB_LOG_PER_CORE needs a \
             new data directory",
        ),
        false if holds(&root.join(PER_CORE_DIR)) => Some(
            "the data directory keeps a Raft log for each core: start it with \
             TESELADB_LOG_PER_CORE=1",
        ),
        _ => None,
    }
}

/// Starts the device logs of a node of `cores` cores at `place` and gives them with each core's
/// port, in the order of the cores. Only a node on files has a log for each core, or its one
/// log's writer on a thread of its own; one on a disk in memory keeps the one log on shard 0.
///
/// # Errors
///
/// A data directory that keeps its log the other way, the error of reading a log, or the engine
/// stopped.
pub(crate) fn start(
    engine: &NodeEngine,
    place: &DiskPlace,
    cores: u16,
    run: LogRun,
    bound: &Arc<LogBound>,
) -> io::Result<(Vec<DeviceLog>, Vec<LogPort>)> {
    let per_core = run.per_core;
    let cfg = DeviceLogConfig::default();
    let root = match place {
        DiskPlace::Files(root) => Some(root),
        _ => None,
    };
    if let Some(why) = root.and_then(|root| refusal(root, per_core)) {
        return Err(io::Error::other(why));
    }
    let Some(root) = root.filter(|_| per_core) else {
        let (log, ports) = match root.filter(|_| run.on_thread) {
            Some(root) => {
                DeviceLog::start_on_thread(root.clone(), cores, cfg, bound.clone(), run.cpus)?
            }
            None => DeviceLog::start(engine, place.log_disk()?, cores, cfg, bound.clone())?,
        };
        return Ok((vec![log], ports));
    };
    let mut logs = Vec::with_capacity(usize::from(cores));
    let mut ports = Vec::with_capacity(usize::from(cores));
    for core in 0..cores {
        let dir = root.join(PER_CORE_DIR).join(core.to_string());
        std::fs::create_dir_all(&dir)?;
        let disk = LogDisk::Files(dir);
        let (log, mut port) =
            DeviceLog::start_on(engine, core, disk, (cores, Some(core)), cfg, bound.clone())?;
        logs.push(log);
        ports.append(&mut port);
    }
    Ok((logs, ports))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_run_asks_for_a_log_for_each_core_with_the_variable() {
        for yes in ["1", "true", " on "] {
            assert!(per_core(Some(yes)), "{yes}");
        }
        for no in ["", "0", "off", "yes"] {
            assert!(!per_core(Some(no)), "{no}");
        }
        assert!(!per_core(None));
    }

    #[test]
    fn a_run_asks_for_the_log_s_writer_on_a_thread_with_the_variable() {
        for yes in ["thread", " thread "] {
            assert!(on_thread(Some(yes)), "{yes}");
        }
        for no in ["", "0", "1", "shard", "threads"] {
            assert!(!on_thread(Some(no)), "{no}");
        }
        assert!(!on_thread(None));
    }

    #[test]
    fn a_data_directory_that_keeps_its_log_the_other_way_is_refused() {
        let root = std::env::temp_dir().join(format!("teseladb-log-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // A new directory starts either way.
        assert_eq!(refusal(&root, true), None);
        assert_eq!(refusal(&root, false), None);
        // One log for the node: no log for each core beside it.
        std::fs::create_dir_all(root.join(format::DIR)).unwrap();
        assert_eq!(refusal(&root, true), None, "an empty directory holds no log");
        std::fs::write(root.join(format::DIR).join("0.log"), b"x").unwrap();
        assert!(refusal(&root, true).is_some());
        assert_eq!(refusal(&root, false), None);
        std::fs::remove_dir_all(root.join(format::DIR)).unwrap();
        // A log for each core: the node's one log would find nothing.
        std::fs::create_dir_all(root.join(PER_CORE_DIR).join("0")).unwrap();
        assert!(refusal(&root, false).is_some());
        assert_eq!(refusal(&root, true), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
