//! What a node's start leaves running on the engine's shards before it can fail: the keeper of the clock's bound,
//! the device log's writers, the keeper of the loaded models, the reaper of transactions, the OCSP stapler
//! and the outbound clients. A start that fails after any of them began stops them as a node's stop does, so the
//! engine's thread ends and the process that could not start says so and exits: a task left running kept the engine
//! from stopping, and a node process whose port was busy neither wrote its error line nor ended.

use teseladb_io::device_log::DeviceLog;

use crate::client_tasks::Task;
use crate::clock::ClockKeeper;

/// The parts of a node under way; dropped before the start ended well, it stops them (in the order of
/// `Node::shutdown`, after the start stopped the cores and the ports it opened).
pub(crate) struct StartUndo {
    /// The keeper of the clock's bound, once it runs.
    pub(crate) clock: Option<ClockKeeper>,
    /// The writers of the Raft logs on the device.
    pub(crate) device_logs: Vec<DeviceLog>,
    /// The keeper of the loaded models.
    pub(crate) embed_models: Option<Task>,
    /// The reaper of the abandoned transactions.
    pub(crate) reaper: Option<Task>,
    /// Whether the OCSP stapler of the clients' certificate runs.
    pub(crate) stapling: bool,
    /// Whether the outbound clients run on the engine.
    pub(crate) outbound: bool,
}

/// What a start that ended well hands to its node.
pub(crate) struct Kept {
    pub(crate) clock: ClockKeeper,
    pub(crate) device_logs: Vec<DeviceLog>,
    pub(crate) embed_models: Option<Task>,
    pub(crate) reaper: Option<Task>,
    pub(crate) stapling: bool,
}

impl StartUndo {
    /// The undo of a start whose clock's keeper runs.
    pub(crate) fn new(clock: ClockKeeper) -> StartUndo {
        StartUndo {
            clock: Some(clock),
            device_logs: Vec::new(),
            embed_models: None,
            reaper: None,
            stapling: false,
            outbound: false,
        }
    }

    /// The start ended well: the node keeps what runs.
    pub(crate) fn keep(mut self) -> Kept {
        self.outbound = false;
        let stapling = std::mem::take(&mut self.stapling);
        Kept {
            clock: self.clock.take().expect("the clock's keeper of a start"),
            device_logs: std::mem::take(&mut self.device_logs),
            embed_models: self.embed_models.take(),
            reaper: self.reaper.take(),
            stapling,
        }
    }
}

impl Drop for StartUndo {
    fn drop(&mut self) {
        for t in [self.embed_models.take(), self.reaper.take()].into_iter().flatten() {
            t.stop();
        }
        for l in std::mem::take(&mut self.device_logs) {
            l.stop();
        }
        if self.stapling {
            crate::ocsp_staple::stop_node_stapler();
        }
        if let Some(mut c) = self.clock.take() {
            c.stop();
        }
        if self.outbound {
            crate::outbound::uninstall();
        }
        crate::outlet::flush_all();
    }
}
