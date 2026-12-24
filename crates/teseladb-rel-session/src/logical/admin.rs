//! The node as the functions that administer it see it (029): the log is what the ranges of the cluster committed, and a
//! commit is safe when it is told. So the log ends now, and a node that starts again has everything up to now. No node
//! follows another by its files.

use std::rc::Rc;

use teseladb_rel_admin::control::{Checkpoint, Control};
use teseladb_rel_admin::node::Log;
use teseladb_rel_admin::{Administration, Node};
use teseladb_rel_core::{Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::xid::FIRST_NORMAL;

use super::changes::timestamp;
use super::node::{own, shared, system_identifier};
use super::{Lsn, position, slots};
use crate::channel;
use crate::node::activity::now_one;
use crate::node::leases::{Part, next, next_xid};

/// The only history there is.
const TIMELINE: u32 = 1;
/// The bytes of the files that the names of the log are made with.
const SEGMENT: u64 = 16 << 20;
/// The database that every other is made of.
const TEMPLATE: Oid = Oid(1);

/// The node of a session.
struct Here {
    shared: Rc<super::node::Shared>,
    /// When the node started.
    started: i64,
}

/// Gives a session its node, which started at a moment, if it is of a cluster.
pub(crate) fn attach(s: &mut Session, started: i64) {
    let here = shared(s).ok().map(|shared| Rc::new(Here { shared, started }) as Rc<dyn Node>);
    s.slot::<Administration>().0 = here;
}

/// The time of a cluster.
pub(crate) fn time_of(cluster: &dyn Cluster) -> i64 {
    timestamp(cluster.now())
}

impl Here {
    fn end(&self) -> Lsn {
        position(self.shared.cluster.now())
    }
}

impl Node for Here {
    fn log(&self) -> Log {
        let end = self.end();
        Log { insert: end, write: end, flush: end, redo: end, timeline: TIMELINE, segment: SEGMENT }
    }

    fn started(&self) -> i64 {
        self.started
    }

    fn control(&self, s: &mut Session) -> SqlResult<Control> {
        let (cluster, root) = (&*self.shared.cluster, &self.shared.root[..]);
        let (at, time) = (cluster.now(), s.env().now());
        let next_oid = next(cluster, root, Part::Oids, Oid::FIRST_NORMAL.0.into())?;
        let oldest = FIRST_NORMAL as u32;
        let checkpoint = Checkpoint {
            at: position(at),
            redo: position(at),
            timeline: TIMELINE,
            previous_timeline: TIMELINE,
            full_page_writes: s.guc.on("full_page_writes", true),
            logical_decoding: s.guc.get("wal_level") == Some("logical"),
            next_xid: next_xid(cluster, root)?,
            next_oid: Oid(next_oid as u32),
            next_multi: 1,
            oldest_xid: oldest,
            oldest_xid_database: TEMPLATE,
            oldest_active_xid: cluster.running_at(at)?.xmin as u32,
            oldest_multi: 1,
            oldest_multi_database: TEMPLATE,
            time,
            ..Checkpoint::default()
        };
        let system = system_identifier(s)?.cast_signed();
        Ok(Control { system, modified: time, checkpoint, ..Control::default() })
    }

    fn has_slot(&self, s: &mut Session, name: &str) -> SqlResult<bool> {
        Ok(slots::find(s, name)?.is_some())
    }

    /// The memory is counted for a core and not by contexts, and a session can only tell that of its own core.
    fn log_memory(&self, s: &mut Session, pid: i32) -> SqlResult<bool> {
        if pid != own(s)? {
            return match now_one(s, pid)? {
                Some(_) => Err(SqlError::unsupported("logging the memory of another session")),
                None => Ok(false),
            };
        }
        let memory = (s.slot::<Explaining>().memory)(s)?;
        let channel = channel::of(s)?;
        let texts = [
            format!("logging memory contexts of PID {pid}"),
            format!("Grand total: {} bytes; {} used", memory.allocated, memory.used),
        ];
        for text in texts {
            let said = SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, text);
            channel.port().log(&said);
        }
        Ok(true)
    }
}
