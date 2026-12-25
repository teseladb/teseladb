//! The zones of the tables (039, D-265): what their settings say, where the balancer puts the ranges and where it cuts.

use std::collections::BTreeMap;

use teseladb_meta::balancer::{Decision, FACTOR_SETTING, View, order, plan};
use teseladb_meta::command::{Group0Command, NodeAddrs, NodeState, SettingChange};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, NodeInfo, RangeDesc, ReplicaRole,
};
use teseladb_meta::liveness::LiveState;
use teseladb_meta::table_zones::{
    Room, Ruled, ZONE_TAG, ZoneSpan, flat, room, rule_change, rules, span_changes, spans,
};
use teseladb_meta::zones::{Placement, Zones};
use teseladb_types::{GroupId, NodeId};

type Settings = BTreeMap<Vec<u8>, Vec<u8>>;

fn span(start: &[u8], end: &[u8], zone: &str) -> ZoneSpan {
    ZoneSpan { start: start.to_vec(), end: end.to_vec(), zone: zone.into() }
}

fn put<C: IntoIterator<Item = SettingChange>>(
    settings: &mut Settings,
    changes: impl FnOnce(&Settings) -> C,
) {
    for change in changes(settings) {
        assert_eq!(settings.get(&change.key), change.expect.as_ref());
        match change.value {
            Some(value) => settings.insert(change.key, value),
            None => settings.remove(&change.key),
        };
    }
}

/// A cluster whose nodes were started in these zones.
fn cluster(zones: &[&str]) -> Group0Sm {
    let mut sm = Group0Sm { cluster_id: [1; 16], ..Group0Sm::default() };
    for (i, zone) in (1..).zip(zones) {
        let info = NodeInfo {
            id: NodeId(i),
            addrs: NodeAddrs { name: vec![i as u8], cores: 1, ..NodeAddrs::default() },
            state: NodeState::Active,
            joined_index: i,
            cert_fingerprint: [0; 32],
            boot_epoch: 1,
            tags: vec![("rack".into(), "r1".into()), (ZONE_TAG.into(), (*zone).into())],
        };
        sm.nodes.insert(NodeId(i), info);
    }
    sm
}

fn add_range(sm: &mut Group0Sm, g: u64, (start, end): (&[u8], &[u8]), replicas: &[u64]) {
    sm.insert_range(RangeDesc {
        group: GroupId(g),
        start: start.to_vec(),
        end: end.to_vec(),
        core: 0,
        replicas: replicas.iter().map(|i| (NodeId(*i), ReplicaRole::Voter)).collect(),
        replica_epoch: 4,
        generation: 1,
        leader_hint: None,
        leader_term: 0,
        pending_split: None,
        settling: false,
        moved_ms: 0,
    });
}

/// What the balancer orders for the ranges, with these nodes dead.
fn orders(sm: &Group0Sm, dead: &[u64]) -> Vec<Group0Command> {
    let state = |id: &NodeId| match dead.contains(&id.0) {
        true => LiveState::Dead,
        false => LiveState::Alive,
    };
    let states = sm.nodes.keys().map(|id| (*id, state(id))).collect();
    let decided = plan(&View {
        group0: sm,
        ranges: &sm.ranges,
        voters: &[NodeId(1), NodeId(2), NodeId(3)],
        learners: &[],
        leader: NodeId(1),
        states: &states,
        loads: &BTreeMap::new(),
        conf_in_flight: true,
        skewed: &[],
        local_offset_s: 0,
    });
    let of_ranges = |d| match d {
        Decision::Command(
            c @ (Group0Command::SetReplicas { .. } | Group0Command::SplitRange { .. }),
        ) => Some(c),
        _ => None,
    };
    decided.into_iter().filter_map(of_ranges).collect()
}

fn moved(group: u64, add: &[u64], remove: &[u64]) -> Group0Command {
    let nodes = |of: &[u64]| of.iter().map(|n| NodeId(*n)).collect();
    Group0Command::SetReplicas {
        group: GroupId(group),
        epoch: 4,
        add: nodes(add),
        remove: nodes(remove),
    }
}

#[test]
fn a_rule_is_of_a_relation_and_changes_only_what_it_says() {
    let mut settings = Settings::from([(b"other".to_vec(), vec![1])]);
    let (one, two) =
        (Ruled { database: 5, relation: 16384 }, Ruled { database: 5, relation: 16390 });
    put(&mut settings, |s| rule_change(s, one, Some("eu")));
    put(&mut settings, |s| rule_change(s, two, Some("us")));
    assert_eq!(rule_change(&settings, one, Some("eu")), None, "it has it");
    assert_eq!(rules(&settings), [(one, "eu".into()), (two, "us".into())].into());
    let again = rule_change(&settings, one, Some("us")).unwrap();
    assert_eq!((again.expect, again.value), (Some(b"eu".to_vec()), Some(b"us".to_vec())));
    put(&mut settings, |s| rule_change(s, one, None));
    assert_eq!(rule_change(&settings, one, None), None, "it had none");
    // What nobody wrote like this is not a rule.
    settings.insert(b"zone.rule.short".to_vec(), b"eu".to_vec());
    settings.insert(two.key(), vec![0xff]);
    assert!(rules(&settings).is_empty());
    assert_eq!(settings[&b"other".to_vec()], [1]);
}

#[test]
fn the_spans_change_by_what_is_different() {
    let mut settings = Settings::new();
    let first = [span(b"a", b"b", "eu"), span(b"c", b"d", "us")];
    put(&mut settings, |s| span_changes(s, &first));
    assert_eq!(spans(&settings), first);
    assert!(span_changes(&settings, &first).is_empty());
    let then = [span(b"a", b"b", "us"), span(b"e", b"f", "us")];
    assert_eq!(span_changes(&settings, &then).len(), 3);
    put(&mut settings, |s| span_changes(s, &then));
    assert_eq!(spans(&settings), then);
    settings.insert(b"zone.span.x".to_vec(), vec![9]);
    assert_eq!(spans(&settings), then, "what does not read is left out");
    assert_eq!(span_changes(&settings, &then).len(), 1, "and goes");
}

#[test]
fn the_keys_of_an_index_go_to_its_zone_and_not_to_that_of_the_table() {
    let table = || vec![span(b"b", b"g", "eu")];
    assert_eq!(flat(table(), vec![]), table());
    assert_eq!(
        flat(table(), vec![span(b"c", b"d", "us"), span(b"e", b"f", "us")]),
        [
            span(b"b", b"c", "eu"),
            span(b"c", b"d", "us"),
            span(b"d", b"e", "eu"),
            span(b"e", b"f", "us"),
            span(b"f", b"g", "eu"),
        ]
    );
    // One in the zone of its table takes nothing from it, and one of a table without a rule is alone.
    assert_eq!(flat(table(), vec![span(b"c", b"d", "eu")]), table());
    assert_eq!(flat(vec![], vec![span(b"c", b"d", "us")]), [span(b"c", b"d", "us")]);
    // Those at the edges leave nothing before or after them.
    let edges = vec![span(b"b", b"c", "us"), span(b"f", b"g", "us")];
    let cut = [span(b"b", b"c", "us"), span(b"c", b"f", "eu"), span(b"f", b"g", "us")];
    assert_eq!(flat(table(), edges), cut);
    // Two tables one after the other in the same zone are one interval.
    let two = vec![span(b"m", b"n", "eu"), span(b"g", b"h", "eu"), span(b"b", b"g", "eu")];
    assert_eq!(flat(two, vec![]), [span(b"b", b"h", "eu"), span(b"m", b"n", "eu")]);
}

#[test]
fn a_zone_has_room_when_every_replica_fits_in_it() {
    let sm = cluster(&["eu", "eu", "us", "eu"]);
    let mut settings = sm.settings.clone();
    let tags = || sm.nodes.values().map(|n| n.tags.as_slice());
    let of = |settings: &Settings, zone| room(settings, tags(), zone);
    assert_eq!(of(&settings, "eu"), Room { has: 3, wants: 3 });
    assert_eq!(of(&settings, "us"), Room { has: 1, wants: 3 });
    assert_eq!(of(&settings, "r1"), Room { has: 0, wants: 3 }, "another tag is not a zone");
    assert!(of(&settings, "eu").is_enough() && !of(&settings, "us").is_enough());
    settings.insert(FACTOR_SETTING.to_vec(), b"1".to_vec());
    assert!(of(&settings, "us").is_enough() && !of(&settings, "none").is_enough());
}

#[test]
fn the_ranges_of_a_table_are_cut_at_its_edges_and_go_to_its_zone() {
    let mut sm = cluster(&["eu", "eu", "us", "eu"]);
    let wanted = [span(b"b", b"c", "eu"), span(b"c", b"d", "us")];
    put(&mut sm.settings, |s| span_changes(s, &wanted));
    let zones = Zones::of(&sm);
    let eu = Placement::On([1, 2, 4].map(NodeId).into());
    assert_eq!(zones.placement(b"b", b"c"), eu);
    assert_eq!(zones.placement(b"b3", b"b7"), eu);
    assert_eq!(zones.placement(b"c", b"d"), Placement::On([NodeId(3)].into()));
    assert_eq!(zones.placement(b"a", b""), Placement::CutAt(b"b".to_vec()));
    assert_eq!(zones.placement(b"b", b"d"), Placement::CutAt(b"c".to_vec()));
    assert_eq!(zones.placement(b"c5", b""), Placement::CutAt(b"d".to_vec()));
    assert_eq!(zones.placement(b"a", b"b"), Placement::Anywhere);
    assert_eq!(zones.placement(b"d", b""), Placement::Anywhere);
    assert_eq!(zones.edges(), [b"b".to_vec(), b"c".to_vec(), b"d".to_vec()].into());

    add_range(&mut sm, 1, (b"b", b"c"), &[1, 2, 3]);
    add_range(&mut sm, 2, (b"d", b""), &[1, 2, 3]);
    assert_eq!(orders(&sm, &[]), [moved(1, &[4], &[3])]);
    add_range(&mut sm, 1, (b"b", b"d"), &[1, 2, 3]);
    let cut = Group0Command::SplitRange { group: GroupId(1), at: b"c".to_vec() };
    assert_eq!(orders(&sm, &[]), [cut]);
}

#[test]
fn a_range_stays_where_it_is_while_no_node_of_its_zone_can_take_it() {
    let mut sm = cluster(&["us", "us", "us", "eu"]);
    put(&mut sm.settings, |s| span_changes(s, &[span(b"b", b"c", "eu")]));
    add_range(&mut sm, 1, (b"b", b"c"), &[1, 2, 3]);
    assert!(orders(&sm, &[4]).is_empty(), "the only one is dead");
    assert_eq!(orders(&sm, &[]), [moved(1, &[4], &[1])]);
    // The nodes of a zone that nobody is in any more keep no range from its replicas.
    let us = vec![(ZONE_TAG.to_owned(), "us".to_owned())];
    sm.nodes.get_mut(&NodeId(4)).unwrap().tags = us;
    assert!(orders(&sm, &[]).is_empty());
}

/// Of what a round decides, Group 0 gets a change of replicas before a cut, and a cut only on a regular round.
#[test]
fn a_cut_at_the_edge_of_a_zone_is_sent_on_a_regular_round_after_the_replicas() {
    let cut = Group0Command::SplitRange { group: GroupId(1), at: vec![6] };
    let replicas = Group0Command::SetReplicas {
        group: GroupId(2),
        epoch: 0,
        add: vec![NodeId(2)],
        remove: Vec::new(),
    };
    let both = || vec![Decision::Command(cut.clone()), Decision::Command(replicas.clone())];
    for regular in [false, true] {
        assert_eq!(order(both(), regular), Some(replicas.clone()));
    }
    let alone = || vec![Decision::Command(cut.clone())];
    assert_eq!(order(alone(), true), Some(cut.clone()));
    assert_eq!(order(alone(), false), None);
    assert_eq!(order(Vec::new(), true), None);
}

/// A cut at the edge of a zone and one by size or load of the same range, asked at the same time: Group 0 takes the one
/// that arrives first and refuses the other, the balancer asks for nothing more while that one goes on, and once it ends
/// it asks for its own where the edge is then.
#[test]
fn a_cut_of_a_zone_and_one_by_size_of_the_same_range_go_one_after_the_other() {
    /// The range of the beginning, out of the numbers that Group 0 gives to the new ones.
    const WHOLE: u64 = 90;
    /// The first key of a relation, and a key among its rows.
    fn key(relation: u32, row: &[u8]) -> Vec<u8> {
        [&[6][..], &5_u32.to_be_bytes(), &relation.to_be_bytes(), row].concat()
    }
    let (first, half, end) = (key(16384, &[]), key(16384, &[0, 0, 0, 1, 9]), key(16385, &[]));
    let cut = |group, at: &[u8]| Group0Command::SplitRange { group: GroupId(group), at: at.into() };
    let refused = Group0Result::Err(Group0Error::RangeBusy);
    for by_size_first in [true, false] {
        let mut sm = cluster(&["eu", "eu", "eu"]);
        put(&mut sm.settings, |s| span_changes(s, &[span(&first, &end, "eu")]));
        add_range(&mut sm, WHOLE, (&[6], &[7]), &[1, 2, 3]);
        let mut index = sm.applied;
        let mut send = |sm: &mut Group0Sm, command: &Group0Command| {
            index += 1;
            sm.apply_command(index, command)
        };
        assert_eq!(orders(&sm, &[]), [cut(WHOLE, &first)]);
        let (won, lost) = match by_size_first {
            true => (half.as_slice(), first.as_slice()),
            false => (first.as_slice(), half.as_slice()),
        };
        let taken = send(&mut sm, &cut(WHOLE, won));
        assert!(!matches!(taken, Group0Result::Err(_)), "{taken:?}");
        assert_eq!(send(&mut sm, &cut(WHOLE, lost)), refused);
        assert_eq!(sm.ranges[&GroupId(WHOLE)].pending_split.as_deref(), Some(won));
        // Round after round while the leader carries it out.
        for _ in 0..3 {
            assert!(orders(&sm, &[]).is_empty());
        }
        let done =
            Group0Command::CompleteSplit { group: GroupId(WHOLE), at: won.into(), at_index: 9 };
        let ended = send(&mut sm, &done);
        assert!(!matches!(ended, Group0Result::Err(_)), "{ended:?}");
        // What is left, one at a time, until no range crosses an edge.
        let mut asked = Vec::new();
        while let Some(next) = orders(&sm, &[]).into_iter().next() {
            let Group0Command::SplitRange { group, at } = next.clone() else { panic!("{next:?}") };
            assert!(asked.len() < 3 && !asked.contains(&at), "again: {next:?}");
            assert!(!matches!(send(&mut sm, &next), Group0Result::Err(_)));
            assert!(!orders(&sm, &[]).contains(&next));
            send(&mut sm, &Group0Command::CompleteSplit { group, at: at.clone(), at_index: 9 });
            asked.push(at);
        }
        let starts: Vec<Vec<u8>> = {
            let mut all: Vec<_> = sm.ranges.values().map(|r| r.start.clone()).collect();
            all.sort();
            all
        };
        let mut wanted = vec![vec![6], first.clone(), end.clone()];
        if by_size_first {
            wanted.insert(2, half.clone());
        }
        assert_eq!(starts, wanted);
    }
}
