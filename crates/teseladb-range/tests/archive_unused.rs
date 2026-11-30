//! MQLR row 12 (025 FR-065, FR-084): a process where no range ever had a cut evaluates its writes
//! without looking at the archive state; the first `Freeze` turns the checks on and they refuse
//! as before. One test in its own binary: the flag is the process's.

mod common;

use common::*;
use teseladb_range::archive::in_use;
use teseladb_range::command::Command;

const FROM: &[u8] = b"\x01c";
const TO: &[u8] = b"\x01p";
const INSIDE: &[u8] = b"\x01d";

fn mark(r: Option<Result<Reply, RangeError>>) -> Hlc {
    match r {
        Some(Ok(Reply::Mutated { ts, .. } | Reply::Fenced { ts })) => ts,
        other => panic!("no mark: {other:?}"),
    }
}

#[test]
fn writes_look_at_no_archive_state_until_a_range_of_the_process_has_a_cut() {
    let mut c = Cluster::standard();
    let l = c.elect();
    for value in 1..=3 {
        let id = c.mutate_key(l, INSIDE, value, MAJORITY);
        c.follow();
        mark(c.reply(l, id));
    }
    assert!(!in_use(), "writes without any cut: no archive state looked at");
    let now = c.now;
    let node = c.nodes.get_mut(&l).unwrap();
    let freeze =
        Command::Freeze { start: FROM.to_vec(), end: TO.to_vec(), field: "t".into(), below: 1_000 };
    let id = node.host.archive(&mut node.core, G, freeze, now);
    assert!(in_use(), "a proposed freeze turns the checks on");
    // The write of the span waits for the freeze, as without the flag.
    let write = c.mutate_key(l, INSIDE, 4, MAJORITY);
    c.follow();
    let frozen = mark(c.reply(l, id));
    assert!(mark(c.reply(l, write)) > frozen, "the write of the span waited for the freeze");
    for node in c.nodes.values() {
        let sm = node.core.state_machine(G).unwrap();
        assert_eq!(sm.archive().cut_of(INSIDE), Some(("t", 1_000)));
    }
}
