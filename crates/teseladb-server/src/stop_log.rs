//! One line of the node's log when a core did not run for as long as its ranges need to get another leader (012 FR-015),
//! with what its thread did meanwhile. By these lines a machine that gave the node no processor is told from a call that
//! blocked its thread and from a task that did not let the others run.

use teseladb_io::engine::StoodStill;
use teseladb_types::{Nanos, NodeId};

use crate::log::{Level, Pending};

/// The message of the line.
pub const STOPPED: &str = "a core did not run for a while";

/// The line of core `core` of node `me`, that ran again at `at_ms`.
#[must_use]
pub fn line(me: NodeId, core: u16, stop: &StoodStill, at_ms: u64) -> Pending {
    let ms = |n: Nanos| n.0 / 1_000_000;
    let attr = format!(
        "{{\"node\":{},\"core\":{core},\"lateMs\":{},\"sinceMs\":{},\"onCpuMs\":{},\"waitedForCpuMs\":{},\"sleptMs\":{},\"atMs\":{at_ms}}}",
        me.0,
        ms(stop.late),
        ms(stop.since),
        ms(stop.ran),
        ms(stop.waited),
        ms(stop.slept()),
    );
    Pending { id: 0, msg: STOPPED.to_owned(), attr }
}

/// Writes it to the node's log.
pub fn tell(me: NodeId, core: u16, stop: &StoodStill, at_ms: u64) {
    crate::log::defer_at(Level::Info, line(me, core, stop, at_ms));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_says_what_the_thread_did_with_the_time() {
        let ms = Nanos::from_millis;
        let stop = StoodStill { late: ms(800), since: ms(810), ran: ms(20), waited: ms(700) };
        let line = line(NodeId(2), 1, &stop, 5);
        assert_eq!(line.msg, STOPPED);
        let said = "{\"node\":2,\"core\":1,\"lateMs\":800,\"sinceMs\":810,\"onCpuMs\":20,\"waitedForCpuMs\":700,\"sleptMs\":90,\"atMs\":5}";
        assert_eq!(line.attr, said);
    }
}
