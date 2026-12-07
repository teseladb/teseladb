//! One line of the node's log per link to another node that goes down, with the reason: a dial
//! that failed, the other node that closed the connection, a read or a write that failed, an
//! invalid frame. A link between live nodes that drops is told from a node that stopped by these
//! lines.

use teseladb_io::engine::LinkDown;
use teseladb_types::{Nanos, NodeId};

use crate::log::{Level, Pending, json_string};

/// The message of the line.
pub const LINK_DOWN: &str = "a link to another node went down";

/// The line of node `me`'s core `core`, whose link to `peer` went down for `why` at `at_ms` of
/// the wall clock. The log writes the line when the node next drains its pending lines, which a
/// stop may hold for seconds: `atMs` says when it happened.
#[must_use]
pub fn line(me: NodeId, core: u16, peer: NodeId, why: &LinkDown, at_ms: u64) -> Pending {
    let mut reason = String::new();
    json_string(&mut reason, &why.to_string());
    let attr = format!(
        "{{\"node\":{},\"core\":{core},\"peer\":{},\"how\":\"{}\",\"reason\":{reason},\
         \"atMs\":{at_ms}}}",
        me.0,
        peer.0,
        why.kind()
    );
    Pending { id: 0, msg: LINK_DOWN.to_owned(), attr }
}

/// Writes the line of a link that went down now to the node's log.
pub fn tell(me: NodeId, core: u16, peer: NodeId, why: &LinkDown) {
    crate::log::defer_at(Level::Info, line(me, core, peer, why, crate::clock::wall_ms()));
}

/// The line of node `me`'s core `core`, which holds `peer` silent after `quiet` without a frame
/// of it, at `at_ms` of the wall clock: its link is up, but the core counts it as down (its
/// ranges' followers stand).
#[must_use]
pub fn silent_line(me: NodeId, core: u16, peer: NodeId, quiet: Nanos, at_ms: u64) -> Pending {
    let ms = quiet.as_millis();
    let attr = format!(
        "{{\"node\":{},\"core\":{core},\"peer\":{},\"how\":\"silent\",\"reason\":\"no frame of \
         it for {ms} ms\",\"quietMs\":{ms},\"atMs\":{at_ms}}}",
        me.0, peer.0
    );
    Pending { id: 0, msg: LINK_DOWN.to_owned(), attr }
}

/// Writes a line per peer in `silenced` that node `me`'s core `core` began to hold silent now.
pub fn tell_silent(me: NodeId, core: u16, silenced: Vec<(NodeId, Nanos)>) {
    let at_ms = crate::clock::wall_ms();
    for (peer, quiet) in silenced {
        crate::log::defer_at(Level::Info, silent_line(me, core, peer, quiet, at_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_names_the_link_and_why_it_went_down() {
        let p = line(NodeId(1), 2, NodeId(3), &LinkDown::Read("connection reset".into()), 1_700);
        assert_eq!(p.msg, LINK_DOWN);
        assert_eq!(
            p.attr,
            "{\"node\":1,\"core\":2,\"peer\":3,\"how\":\"read\",\"reason\":\"a read failed: \
             connection reset\",\"atMs\":1700}"
        );
        let closed = line(NodeId(1), 0, NodeId(2), &LinkDown::PeerClosed, 1);
        assert!(closed.attr.contains("\"how\":\"peer-closed\""), "{}", closed.attr);
        let silent = silent_line(NodeId(3), 1, NodeId(2), Nanos::from_millis(512), 1_800);
        assert_eq!(silent.msg, LINK_DOWN);
        assert_eq!(
            silent.attr,
            "{\"node\":3,\"core\":1,\"peer\":2,\"how\":\"silent\",\"reason\":\"no frame of it for \
             512 ms\",\"quietMs\":512,\"atMs\":1800}"
        );
    }

    /// The line says when the link went down: the log writes the lines a core leaves when the
    /// node's loop next drains them, and none during a stop, so the time the line is written at
    /// can be seconds later (the dials of a stop seemed 4 ms apart, written at its end).
    #[test]
    fn the_line_of_a_link_that_went_down_says_when() {
        let _turn = crate::outbound::test_engine::exclusive();
        let lines = Lines::default();
        let log =
            crate::log::Logger::new(Level::Info, crate::log::Format::Text, Box::new(lines.clone()));
        let before = crate::clock::wall_ms();
        tell(NodeId(2), 0, NodeId(77_004), &LinkDown::PeerClosed);
        tell_silent(NodeId(2), 1, vec![(NodeId(77_005), Nanos::from_millis(600))]);
        let after = crate::clock::wall_ms();
        crate::log::drain(&log);
        log.flush();
        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        for peer in ["77004", "77005"] {
            let line = text.lines().find(|l| l.contains(&format!(":{peer},"))).expect(peer);
            let at = line.rsplit_once("atMs\\\":").expect(line).1;
            let at: u64 = at.trim_end_matches(['}', '"']).parse().expect(line);
            assert!((before..=after).contains(&at), "{line}");
        }
    }

    #[derive(Clone, Default)]
    struct Lines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn each_link_that_goes_down_is_written_to_the_log() {
        // In its turn: a node's start-up takes the pending log lines of the whole process.
        let _turn = crate::outbound::test_engine::exclusive();
        let lines = Lines::default();
        let log =
            crate::log::Logger::new(Level::Info, crate::log::Format::Text, Box::new(lines.clone()));
        tell(NodeId(2), 1, NodeId(77_003), &LinkDown::Dial("refused".into()));
        crate::log::drain(&log);
        log.flush();
        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains(&format!("info {LINK_DOWN}")), "{text}");
        assert!(text.contains("peer\\\":77003"), "{text}");
    }
}
