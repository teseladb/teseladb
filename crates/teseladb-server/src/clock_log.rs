//! One line of the node's log when the clock rule puts a core aside (005 FR-006), with what it saw and the ranges the core
//! handed over, and one when the core may lead again. A range that changes its leader for a clock is told from one that
//! does for a silence or a balance by these lines.

use std::fmt::Write as _;

use teseladb_hlc::{ClockBounds, ClockReasons, may_lead, shown};
use teseladb_multiraft::ClockTurn;
use teseladb_types::NodeId;

use crate::log::{Level, Pending};

/// The message of the line of a core put aside.
pub const CLOCK_OUT: &str = "the clock of a core is out of margin";
/// The message of the line of a core that may lead again.
pub const CLOCK_BACK: &str = "the clock of a core is in margin again";

/// The ranges that a line names: a core can lead thousands.
const RANGES_NAMED: usize = 16;

/// The words for what puts the clock aside, to search the log by.
fn why(r: &ClockReasons) -> Vec<&'static str> {
    let bounds: Vec<ClockBounds> = r.peers.iter().map(|(_, b)| *b).collect();
    let out = |offset: Option<i64>| offset.is_some_and(|o| !may_lead(o));
    let causes = [
        (r.jumped.is_some(), "jump"),
        (r.behind_ms > 0, "behind-its-marks"),
        (out(r.report), "group-0"),
        (out(shown(&bounds)), "peers"),
    ];
    causes.into_iter().filter(|(is, _)| *is).map(|(_, name)| name).collect()
}

/// The line of a turn of the clock rule on node `me`'s core `core`. A bound that is not known goes as `null`.
#[must_use]
pub fn line(me: NodeId, core: u16, turn: &ClockTurn) -> Pending {
    let r = &turn.reasons;
    let mut attr = format!("{{\"node\":{},\"core\":{core}", me.0);
    if !turn.in_margin {
        let _ = write!(attr, ",\"why\":\"{}\"", why(r).join(","));
    }
    if let Some(ago) = r.jumped {
        let _ = write!(attr, ",\"jumpedMsAgo\":{}", ago.as_millis());
    }
    if r.behind_ms > 0 {
        let _ = write!(attr, ",\"behindMs\":{}", r.behind_ms);
    }
    if let Some(offset) = r.report {
        let _ = write!(attr, ",\"reportMs\":{offset}");
    }
    let peers = r.peers.iter().map(|(n, b)| {
        let least = match b.least {
            i64::MIN => "null".to_owned(),
            known => known.to_string(),
        };
        format!("{{\"node\":{},\"leastMs\":{least},\"mostMs\":{}}}", n.0, b.most)
    });
    let _ = write!(attr, ",\"peers\":[{}]", peers.collect::<Vec<_>>().join(","));
    if !turn.handed.is_empty() {
        let named = turn.handed.iter().take(RANGES_NAMED).map(|g| g.0.to_string());
        let named = named.collect::<Vec<_>>().join(",");
        let _ = write!(attr, ",\"handedOver\":{},\"ranges\":[{named}]", turn.handed.len());
    }
    let _ = write!(attr, ",\"atMs\":{}}}", turn.at_ms);
    let msg = if turn.in_margin { CLOCK_BACK } else { CLOCK_OUT };
    Pending { id: 0, msg: msg.to_owned(), attr }
}

/// Writes a line for each of `turns` to the node's log.
pub fn tell(me: NodeId, core: u16, turns: Vec<ClockTurn>) {
    for turn in turns {
        let level = if turn.in_margin { Level::Info } else { Level::Warn };
        crate::log::defer_at(level, line(me, core, &turn));
    }
}

#[cfg(test)]
mod tests {
    use teseladb_types::{GroupId, Nanos};

    use super::*;

    fn bounds(least: i64, most: i64) -> ClockBounds {
        ClockBounds { least, most }
    }

    fn turn(reasons: ClockReasons, handed: Vec<GroupId>) -> ClockTurn {
        ClockTurn { at_ms: 1_700, in_margin: false, reasons, handed }
    }

    #[test]
    fn the_line_says_what_put_the_core_aside_and_the_ranges_it_handed_over() {
        let ahead = ClockReasons {
            report: Some(290),
            peers: vec![(NodeId(2), bounds(290, 320)), (NodeId(3), bounds(281, 305))],
            ..ClockReasons::default()
        };
        let p = line(NodeId(1), 2, &turn(ahead, vec![GroupId(7), GroupId(9)]));
        assert_eq!(p.msg, CLOCK_OUT);
        assert_eq!(
            p.attr,
            "{\"node\":1,\"core\":2,\"why\":\"group-0,peers\",\"reportMs\":290,\"peers\":[{\"node\":2,\
             \"leastMs\":290,\"mostMs\":320},{\"node\":3,\"leastMs\":281,\"mostMs\":305}],\
             \"handedOver\":2,\"ranges\":[7,9],\"atMs\":1700}"
        );
        // A bound nobody knows, and a jump back below the marks it gave.
        let jumped = ClockReasons {
            jumped: Some(Nanos::from_millis(3)),
            behind_ms: 1_460,
            report: None,
            peers: vec![(NodeId(2), bounds(i64::MIN, 12))],
        };
        assert_eq!(
            line(NodeId(1), 0, &turn(jumped, vec![])).attr,
            "{\"node\":1,\"core\":0,\"why\":\"jump,behind-its-marks\",\"jumpedMsAgo\":3,\"behindMs\":1460,\
             \"peers\":[{\"node\":2,\"leastMs\":null,\"mostMs\":12}],\"atMs\":1700}"
        );
        let back = ClockTurn {
            in_margin: true,
            ..turn(ClockReasons { report: Some(2), ..ClockReasons::default() }, vec![])
        };
        let p = line(NodeId(1), 0, &back);
        assert_eq!(p.msg, CLOCK_BACK);
        let expected = "{\"node\":1,\"core\":0,\"reportMs\":2,\"peers\":[],\"atMs\":1700}";
        assert_eq!(p.attr, expected);
    }

    #[test]
    fn a_core_that_leads_many_ranges_names_the_first_ones_and_counts_them_all() {
        let handed: Vec<GroupId> = (1..=2_000).map(GroupId).collect();
        let p = line(NodeId(1), 0, &turn(ClockReasons::default(), handed));
        assert!(p.attr.contains("\"handedOver\":2000,\"ranges\":[1,2,"), "{}", p.attr);
        assert!(p.attr.len() < 300, "{}", p.attr);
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
    fn each_turn_is_written_to_the_log() {
        // In its turn: a node's start-up takes the pending log lines of the whole process.
        let _turn = crate::outbound::test_engine::exclusive();
        let lines = Lines::default();
        let log =
            crate::log::Logger::new(Level::Info, crate::log::Format::Text, Box::new(lines.clone()));
        let out = turn(ClockReasons::default(), vec![GroupId(77_006)]);
        let back = ClockTurn { in_margin: true, handed: vec![], ..out.clone() };
        tell(NodeId(77_007), 1, vec![out, back]);
        crate::log::drain(&log);
        log.flush();
        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains(&format!("warn {CLOCK_OUT}")), "{text}");
        assert!(text.contains(&format!("info {CLOCK_BACK}")), "{text}");
        assert!(text.contains("ranges\\\":[77006]"), "{text}");
    }
}
