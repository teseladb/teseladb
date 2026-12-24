//! 007 T015: a merge carried out by the leaders of two neighbours on three replicas (FR-009,
//! FR-022). The right range's leader freezes it: a write that arrives meanwhile waits and gets
//! `OutOfRange`, and every replica applies the freeze. The left range's leader then absorbs it
//! with its frozen state: every replica of the left range ends where the right one did, serves its
//! keys and answers a retry of a statement first applied in the right range with the original
//! mark. A merge given up never applies, and the right range thaws and takes writes again.

mod common;

use common::*;
use teseladb_range::changed::ChangedPage;
use teseladb_range::host::{MergeSource, ReadSpec, RowsScan};
use teseladb_range::push::TxnView;
use teseladb_range::sm::RangeState;

const AT: &[u8] = b"\x01m";
const RIGHT: GroupId = GroupId(9);
/// The Group 0 index of the merge's intent.
const MERGE: u64 = 31;

fn write_on(c: &mut Cluster, n: NodeId, g: GroupId, key: &[u8], v: u8, stmt: u32) -> ReqId {
    let (now, wall) = (c.now, c.wall_of(n));
    let node = c.nodes.get_mut(&n).unwrap();
    let dedup = Some(DedupKey { lsid: 5, txn_number: 1, stmt_id: stmt });
    let m = Box::new(SetKey(key.to_vec(), v));
    let w = WriteReq { g, keys: vec![key.to_vec()], m, dedup, wc: MAJORITY };
    node.host.mutate(&mut node.core, w, now, wall)
}

fn mutated_ts(r: Option<Result<Reply, RangeError>>) -> Hlc {
    match r {
        Some(Ok(Reply::Mutated { ts, .. })) => ts,
        other => panic!("not a write: {other:?}"),
    }
}

fn leader_of(c: &Cluster, g: GroupId) -> Option<NodeId> {
    c.nodes
        .iter()
        .filter(|(_, n)| n.core.status(g).is_some_and(|s| s.role == Role::Leader))
        .max_by_key(|(_, n)| n.core.status(g).unwrap().hard_state.term)
        .map(|(i, _)| *i)
}

/// Runs the cluster until `ok` holds.
fn until(c: &mut Cluster, mut ok: impl FnMut(&Cluster) -> bool) {
    for _ in 0..2_000 {
        if ok(c) {
            return;
        }
        c.ticks_following(1);
    }
    panic!("never happened");
}

/// Splits the range of leader `l` in `[START, AT)` and `[AT, END)`, and gives the leader of the right one.
fn cut(c: &mut Cluster, l: NodeId) -> NodeId {
    assert!(c.nodes.get_mut(&l).unwrap().host.split(G, AT, RIGHT));
    c.follow();
    let at_index = c.nodes[&l].core.status(G).unwrap().applied;
    let voters: Vec<NodeId> = (1..=3).map(id).collect();
    for node in c.nodes.values_mut() {
        let lsm = node.host.lsm().clone();
        let sm = RangeSm::open(RIGHT, AT.to_vec(), END.to_vec(), lsm, &mut node.disk).unwrap();
        let desc = GroupDesc { group: RIGHT, voters: voters.clone(), learners: vec![] };
        node.core.create_group(desc, sm).unwrap();
        node.host.add_born_range(RIGHT, AT.to_vec(), END.to_vec(), G, at_index);
    }
    until(c, |c| {
        leader_of(c, RIGHT).is_some_and(|n| c.nodes[&n].core.status(RIGHT).unwrap().applied >= 2)
    });
    leader_of(c, RIGHT).unwrap()
}

/// Two neighbours `[START, AT)` and `[AT, END)` from a split, each with a leader, and the mark of
/// statement 20, applied in the right one.
fn neighbours() -> (Cluster, NodeId, NodeId, Hlc) {
    let mut c = Cluster::standard();
    let l = c.elect();
    let r = cut(&mut c, l);
    let w = write_on(&mut c, r, RIGHT, b"\x01q", 1, 20);
    c.follow();
    let ts = mutated_ts(c.reply(r, w));
    (c, l, r, ts)
}

/// Freezes the right range from its leader `r` and waits until every replica applied it.
fn freeze(c: &mut Cluster, r: NodeId) {
    for o in c.others(r) {
        assert!(!c.nodes.get_mut(&o).unwrap().host.freeze(RIGHT, MERGE));
    }
    let host = &mut c.nodes.get_mut(&r).unwrap().host;
    assert!(host.freeze(RIGHT, MERGE));
    assert!(!host.freeze(RIGHT, MERGE), "one merge job at a time");
    until(c, |c| {
        c.nodes.values().all(|n| n.core.state_machine(RIGHT).unwrap().frozen_for() == Some(MERGE))
    });
}

#[test]
fn the_left_leader_absorbs_its_frozen_neighbour() {
    let (mut c, l, r, retried_ts) = neighbours();
    // A write admitted before the freeze is applied before it; one that arrives meanwhile waits
    // and is refused once the range is frozen.
    let before = write_on(&mut c, r, RIGHT, b"\x01r", 2, 21);
    freeze(&mut c, r);
    let late = write_on(&mut c, r, RIGHT, b"\x01s", 3, 22);
    c.follow();
    mutated_ts(c.reply(r, before));
    assert_eq!(c.reply(r, late), Some(Err(RangeError::OutOfRange)));
    for node in c.nodes.values() {
        assert!(RangeState::frozen(node.core.state_machine(RIGHT).unwrap()));
    }

    // The left leader takes the frozen state from the right range's replica on its node.
    let sm = c.nodes[&l].core.state_machine(RIGHT).unwrap();
    let source = MergeSource {
        right: RIGHT,
        merge: MERGE,
        end: sm.bounds().1.to_vec(),
        gc: sm.gc_threshold(),
        mark: sm.last_mark(),
        live: sm.live_bytes(),
        fences: vec![],
        archive: teseladb_range::archive::Archive::default(),
        embed: teseladb_range::command::AbsorbedEmbed::default(),
    };
    let right_live = sm.live_bytes();
    let left_live = c.nodes[&l].core.state_machine(G).unwrap().live_bytes();
    for o in c.others(l) {
        assert!(!c.nodes.get_mut(&o).unwrap().host.absorb(G, source.clone()));
    }
    assert!(c.nodes.get_mut(&l).unwrap().host.absorb(G, source));
    until(&mut c, |c| {
        c.nodes
            .values()
            .all(|n| n.core.state_machine(G).unwrap().absorbed() == Some((RIGHT, MERGE)))
    });
    for node in c.nodes.values() {
        let sm = node.core.state_machine(G).unwrap();
        assert_eq!((sm.end(), sm.live_bytes()), (Some(END), left_live + right_live));
    }
    // The left range serves the right one's keys: a retry gets its original mark, a new write
    // goes in.
    let retry = write_on(&mut c, l, G, b"\x01q", 9, 20);
    let fresh = write_on(&mut c, l, G, b"\x01s", 4, 23);
    c.follow();
    assert_eq!(mutated_ts(c.reply(l, retry)), retried_ts);
    assert!(mutated_ts(c.reply(l, fresh)) > retried_ts);
}

#[test]
fn a_merge_given_up_leaves_both_ranges_and_the_right_one_thaws() {
    let (mut c, l, r, _) = neighbours();
    freeze(&mut c, r);
    // Only the leaders act.
    for o in c.others(l) {
        let node = c.nodes.get_mut(&o).unwrap();
        assert!(!node.host.give_up(&mut node.core, G, (RIGHT, MERGE), c.now));
    }
    let now = c.now;
    let node = c.nodes.get_mut(&l).unwrap();
    assert!(node.host.give_up(&mut node.core, G, (RIGHT, MERGE), now));
    until(&mut c, |c| {
        c.nodes.values().all(|n| n.core.state_machine(G).unwrap().abandoned() == MERGE)
    });
    // An absorption of that merge proposed afterwards does not apply.
    let sm = c.nodes[&l].core.state_machine(RIGHT).unwrap();
    let source = MergeSource {
        right: RIGHT,
        merge: MERGE,
        end: END.to_vec(),
        gc: sm.gc_threshold(),
        mark: sm.last_mark(),
        live: sm.live_bytes(),
        fences: vec![],
        archive: teseladb_range::archive::Archive::default(),
        embed: teseladb_range::command::AbsorbedEmbed::default(),
    };
    assert!(c.nodes.get_mut(&l).unwrap().host.absorb(G, source));
    c.follow();
    for node in c.nodes.values() {
        let sm = node.core.state_machine(G).unwrap();
        assert_eq!((sm.end(), sm.absorbed()), (Some(AT), None));
    }
    // The right range thaws and takes writes again.
    for o in c.others(r) {
        let node = c.nodes.get_mut(&o).unwrap();
        assert!(!node.host.thaw(&mut node.core, RIGHT, c.now));
    }
    let now = c.now;
    let node = c.nodes.get_mut(&r).unwrap();
    assert!(node.host.thaw(&mut node.core, RIGHT, now));
    until(&mut c, |c| {
        c.nodes.values().all(|n| n.core.state_machine(RIGHT).unwrap().frozen_for().is_none())
    });
    let w = write_on(&mut c, r, RIGHT, b"\x01t", 5, 30);
    c.follow();
    mutated_ts(c.reply(r, w));
}

/// The right range's leader thaws it after a merge given up and is asked at once to freeze it for
/// the next merge, so the new `MergeFreeze` follows the thaw in the log. The range still frozen
/// for the old merge is not frozen for the new one: until its leader applied the new freeze, a
/// write waits. Admitted once the thaw was applied, it went into the log after the freeze, and
/// every replica that applied it stopped (the `EndTxn` entries after `MergeFreeze` 461175 in
/// range 15 of the dev cluster, 02-12-2026).
#[test]
fn a_freeze_that_follows_a_thaw_holds_the_writes_until_it_is_applied() {
    let (mut c, _, r, _) = neighbours();
    freeze(&mut c, r);
    let now = c.now;
    let node = c.nodes.get_mut(&r).unwrap();
    assert!(node.host.thaw(&mut node.core, RIGHT, now));
    assert!(node.host.freeze(RIGHT, MERGE + 1));
    // Round by round, until the leader applied the thaw and not yet the new freeze.
    let thawed = |c: &Cluster| c.nodes[&r].core.state_machine(RIGHT).unwrap().frozen_for();
    for _ in 0..100 {
        if thawed(&c).is_none() {
            break;
        }
        c.round();
    }
    assert_eq!(thawed(&c), None, "the leader applied the thaw alone");
    // The leader alone, with the thaw applied: a write arrives and is not proposed.
    c.isolate(r);
    c.round();
    let before = c.nodes[&r].core.last_index(RIGHT);
    let w = write_on(&mut c, r, RIGHT, b"\x01t", 5, 30);
    for _ in 0..5 {
        c.round();
    }
    assert_eq!(c.nodes[&r].core.last_index(RIGHT), before, "the write waits for the freeze");
    c.cut.clear();
    until(&mut c, |c| {
        c.nodes
            .values()
            .all(|n| n.core.state_machine(RIGHT).unwrap().frozen_for() == Some(MERGE + 1))
    });
    c.follow();
    assert_eq!(c.reply(r, w), Some(Err(RangeError::OutOfRange)));
}

#[test]
fn a_table_that_cannot_be_read_drops_the_absorption_until_it_is_asked_again() {
    let (mut c, l, r, _) = neighbours();
    freeze(&mut c, r);
    // A key in the right range's idempotence space that is not a record.
    let (bad, _) = teseladb_range::sm::dedup_interval(RIGHT);
    let lsm = c.nodes[&l].host.lsm().clone();
    let w = teseladb_lsm::EntryWrite { key: &bad, kind: teseladb_lsm::Kind::Put, value: b"x" };
    lsm.borrow_mut().write_entry(GroupId(1000), 1, Hlc { physical: 1, logical: 0 }, &[w]).unwrap();
    let source = MergeSource {
        right: RIGHT,
        merge: MERGE,
        end: END.to_vec(),
        gc: Hlc { physical: 0, logical: 0 },
        mark: Hlc { physical: 0, logical: 0 },
        live: 0,
        fences: vec![],
        archive: teseladb_range::archive::Archive::default(),
        embed: teseladb_range::command::AbsorbedEmbed::default(),
    };
    assert!(c.nodes.get_mut(&l).unwrap().host.absorb(G, source.clone()));
    c.follow();
    for node in c.nodes.values() {
        assert_eq!(node.core.state_machine(G).unwrap().absorbed(), None);
    }
    // The job ended: the embedder may ask again.
    assert!(c.nodes.get_mut(&l).unwrap().host.absorb(G, source));
}

/// The left range's leader gives a merge up while its absorption still reads the right range's
/// table: the absorption is dropped and the merge ends. A table that cannot be read fails every
/// absorption, and the leader, which asked again after each, never ended the merge, with the right
/// range frozen meanwhile (lane MERGE, 02-12-2026).
#[test]
fn a_merge_is_given_up_while_its_absorption_reads_the_right_range() {
    let (mut c, l, r, _) = neighbours();
    freeze(&mut c, r);
    let sm = c.nodes[&l].core.state_machine(RIGHT).unwrap();
    let source = MergeSource {
        right: RIGHT,
        merge: MERGE,
        end: END.to_vec(),
        gc: sm.gc_threshold(),
        mark: sm.last_mark(),
        live: sm.live_bytes(),
        fences: vec![],
        archive: teseladb_range::archive::Archive::default(),
        embed: teseladb_range::command::AbsorbedEmbed::default(),
    };
    let now = c.now;
    let node = c.nodes.get_mut(&l).unwrap();
    assert!(node.host.absorb(G, source));
    // No poll in between: the absorption has read nothing yet.
    assert!(node.host.give_up(&mut node.core, G, (RIGHT, MERGE), now));
    until(&mut c, |c| {
        c.nodes.values().all(|n| n.core.state_machine(G).unwrap().abandoned() == MERGE)
    });
    c.follow();
    for node in c.nodes.values() {
        let sm = node.core.state_machine(G).unwrap();
        assert_eq!((sm.end(), sm.absorbed()), (Some(AT), None));
    }
}

type Kept = BTreeMap<Vec<u8>, Vec<u8>>;

/// Brings the kept values of an interval up to date with what changed since a mark, a key at a time, and gives the mark for
/// the next time.
fn refresh(
    c: &mut Cluster,
    (n, g): (NodeId, GroupId),
    (start, end): (&[u8], &[u8]),
    since: Hlc,
    kept: &mut Kept,
) -> Hlc {
    let at = Hlc { physical: c.wall_of(n), logical: 0 };
    let (mut from, mut upto) = (start.to_vec(), at);
    loop {
        let spec = ReadSpec {
            g,
            key: from.clone(),
            scan: Some((end.to_vec(), 1)),
            backward: false,
            at: Some(at),
            concern: ReadConcern::Majority,
            view: TxnView::default(),
            uncertain_to: None,
        };
        let (now, wall) = (c.now, c.wall_of(n));
        let node = c.nodes.get_mut(&n).unwrap();
        let how = RowsScan::Changed { since: since.into() };
        let id = node.host.scan_rows(&mut node.core, (spec, how), now, wall);
        until(c, |c| c.reply(n, id).is_some());
        let page: ChangedPage = match c.reply(n, id) {
            Some(Ok(Reply::Changed(Some(page)))) => page,
            other => panic!("{other:?}"),
        };
        for row in page.rows {
            match row.value {
                Some(value) => kept.insert(row.key, value),
                None => kept.remove(&row.key),
            };
        }
        upto = upto.min(page.upto);
        match page.next {
            Some(next) => from = next,
            None => return upto,
        }
    }
}

/// 032 `Kv::changes`: whoever kept a range goes on from its mark in the two that came of it, and then in the one that
/// absorbed the other.
#[test]
fn what_changed_is_found_across_a_split_and_a_merge() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let write = |c: &mut Cluster, n, g, key: &[u8], v, stmt| {
        let id = write_on(c, n, g, key, v, stmt);
        c.follow();
        mutated_ts(c.reply(n, id));
        // A leader writes some time above its clock when it begins.
        c.ticks_following(30);
    };
    write(&mut c, l, G, b"\x01b", 1, 1);
    write(&mut c, l, G, b"\x01q", 2, 2);
    let (mut kept, zero) = (Kept::new(), Hlc::default());
    let first = refresh(&mut c, (l, G), (START, END), zero, &mut kept);
    assert_eq!(kept.len(), 2);
    let r = cut(&mut c, l);
    write(&mut c, l, G, b"\x01c", 3, 3);
    write(&mut c, r, RIGHT, b"\x01q", 4, 4);
    let mut news = Kept::new();
    let left = refresh(&mut c, (l, G), (START, AT), first, &mut news);
    let right = refresh(&mut c, (r, RIGHT), (AT, END), first, &mut news);
    // Only what changed since came.
    assert_eq!(news.keys().map(Vec::as_slice).collect::<Vec<_>>(), [b"\x01c", b"\x01q"]);
    kept.extend(news);
    write(&mut c, r, RIGHT, b"\x01r", 5, 5);
    freeze(&mut c, r);
    let sm = c.nodes[&l].core.state_machine(RIGHT).unwrap();
    let source = MergeSource {
        right: RIGHT,
        merge: MERGE,
        end: sm.bounds().1.to_vec(),
        gc: sm.gc_threshold(),
        mark: sm.last_mark(),
        live: sm.live_bytes(),
        fences: vec![],
        archive: teseladb_range::archive::Archive::default(),
        embed: teseladb_range::command::AbsorbedEmbed::default(),
    };
    assert!(c.nodes.get_mut(&l).unwrap().host.absorb(G, source));
    until(&mut c, |c| {
        c.nodes
            .values()
            .all(|n| n.core.state_machine(G).unwrap().absorbed() == Some((RIGHT, MERGE)))
    });
    write(&mut c, l, G, b"\x01s", 6, 6);
    refresh(&mut c, (l, G), (START, END), left.min(right), &mut kept);
    let mut whole = Kept::new();
    refresh(&mut c, (l, G), (START, END), zero, &mut whole);
    assert_eq!(whole.len(), 5);
    assert_eq!(kept, whole);
}
