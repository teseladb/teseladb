//! What a node's start leaves running on the engine's shards before it can fail: the keeper of the clock's bound,
//! the device log's writers, the keeper of the replica set port, the keeper of the loaded models, the OCSP stapler
//! and the outbound clients. A start that fails after any of them began stops them as a node's stop does, so the
//! engine's thread ends and the process that could not start says so and exits: a task left running kept the engine
//! from stopping, and a node process whose port was busy neither wrote its error line nor ended.

use teseladb_io::device_log::DeviceLog;

use crate::client_tasks::Task;
use crate::clock::ClockKeeper;
use crate::replica_port::PortKeeper;

/// The parts of a node under way; dropped before the start ended well, it stops them (in the order of
/// `Node::shutdown`, after the start stopped the cores and the ports it opened).
pub(crate) struct StartUndo {
    /// The keeper of the clock's bound, once it runs.
    pub(crate) clock: Option<ClockKeeper>,
    /// The writers of the Raft logs on the device.
    pub(crate) device_logs: Vec<DeviceLog>,
    /// The keeper of the replica set port.
    pub(crate) replica_port: Option<PortKeeper>,
    /// The keeper of the loaded models.
    pub(crate) embed_models: Option<Task>,
    /// Whether the OCSP stapler of the clients' certificate runs.
    pub(crate) stapling: bool,
    /// Whether the outbound clients run on the engine.
    pub(crate) outbound: bool,
}

/// What a start that ended well hands to its node.
pub(crate) struct Kept {
    pub(crate) clock: ClockKeeper,
    pub(crate) device_logs: Vec<DeviceLog>,
    pub(crate) replica_port: Option<PortKeeper>,
    pub(crate) embed_models: Option<Task>,
    pub(crate) stapling: bool,
}

impl StartUndo {
    /// The undo of a start whose clock's keeper runs.
    pub(crate) fn new(clock: ClockKeeper) -> StartUndo {
        StartUndo {
            clock: Some(clock),
            device_logs: Vec::new(),
            replica_port: None,
            embed_models: None,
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
            replica_port: self.replica_port.take(),
            embed_models: self.embed_models.take(),
            stapling,
        }
    }
}

impl Drop for StartUndo {
    fn drop(&mut self) {
        if let Some(p) = self.replica_port.take() {
            p.stop();
        }
        if let Some(t) = self.embed_models.take() {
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
