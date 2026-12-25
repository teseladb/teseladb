//! The keys of one request (032 FR-008) are read as each of them would be alone. One replica that leads on its own.

mod txn_node;

use teseladb_hlc::Hlc;
use teseladb_lsm::LsmConfig;
use teseladb_range::host::{RangeError, ReadSpec, Reply, RowsScan, values_of};
use teseladb_range::push::TxnView;
use teseladb_range::read::ReadConcern;
use txn_node::*;

const ROWS: u8 = 200;

fn key(i: u8) -> Vec<u8> {
    vec![1, i]
}

fn spec(key: &[u8], at: Hlc, uncertain_to: Option<Hlc>, view: &TxnView) -> ReadSpec {
    ReadSpec {
        g: G,
        key: key.to_vec(),
        scan: None,
        backward: false,
        at: Some(at),
        concern: ReadConcern::Majority,
        view: view.clone(),
        uncertain_to,
    }
}

type Values = Result<Vec<Option<Vec<u8>>>, RangeError>;

fn together(
    n: &mut Node,
    keys: &[Vec<u8>],
    (at, uncertain_to): (Hlc, Option<Hlc>),
    view: &TxnView,
) -> Values {
    let end = [keys.last().unwrap().as_slice(), &[0]].concat();
    let one = spec(&keys[0], at, uncertain_to, view);
    let spec = ReadSpec { scan: Some((end, keys.len())), ..one };
    let (now, wall) = (n.now, n.wall());
    let how = RowsScan::Keys(keys.into());
    let id = n.host.scan_rows(&mut n.core, (spec, how), now, wall);
    n.answer(id).map(|r| match r {
        Reply::Pieces(pieces) => values_of(keys, pieces),
        other => panic!("{other:?}"),
    })
}

/// What the reads of the keys one by one give: the values, or the first refusal.
fn alone(
    n: &mut Node,
    keys: &[Vec<u8>],
    (at, uncertain_to): (Hlc, Option<Hlc>),
    view: &TxnView,
) -> Values {
    let mut read = |k: &Vec<u8>| {
        let (now, wall) = (n.now, n.wall());
        let id = n.host.read_with(&mut n.core, spec(k, at, uncertain_to, view), now, wall);
        n.answer(id).map(|r| match r {
            Reply::Value { value, .. } => value.map(|(_, v)| v),
            other => panic!("{other:?}"),
        })
    };
    keys.iter().map(&mut read).collect()
}

/// A range with rows in a file, each with an older version, and some written and deleted after.
fn node() -> (Node, Hlc) {
    let dir = "core-00/lsm".into();
    let mut n = Node::with_lsm(LsmConfig { dir, block_bytes: 4096, ..LsmConfig::default() });
    let mut old = Hlc::default();
    for i in (0..ROWS).step_by(2) {
        old = n.write(&key(i), &[i, 0].repeat(100));
    }
    for i in (0..ROWS).step_by(4) {
        n.write(&key(i), &[i, 1].repeat(100));
    }
    n.host.lsm().borrow_mut().flush();
    n.settle();
    n.write(&key(8), b"later");
    n.delete(&key(12));
    (n, old)
}

#[test]
fn the_keys_of_a_request_are_read_as_each_one_alone() {
    let (mut n, old) = node();
    let now = Hlc { physical: n.wall(), logical: 0 };
    let all: Vec<_> = (0..ROWS).map(key).collect();
    let some: Vec<_> = [3, 8, 12, 13, 90].map(key).to_vec();
    let nobody = TxnView::default();
    for keys in [&all, &some, &vec![key(8)], &vec![key(9)]] {
        for at in [old, now] {
            let read = together(&mut n, keys, (at, None), &nobody);
            assert_eq!(read, alone(&mut n, keys, (at, None), &nobody), "{at:?}");
            assert!(read.is_ok());
        }
    }
    let newest = together(&mut n, &some, (now, None), &nobody).unwrap();
    assert_eq!(newest, [None, Some(b"later".to_vec()), None, None, Some([90, 0].repeat(100))]);
}

#[test]
fn what_others_write_stops_a_request_as_it_stops_a_read_alone() {
    let (mut n, old) = node();
    intents_mark(n.txn(intents(T1, far(), &[(&key(20), put(b"mine"))])));
    let now = Hlc { physical: n.wall(), logical: 0 };
    let keys: Vec<_> = [8, 20, 30].map(key).to_vec();
    let (nobody, own) = (TxnView::default(), TxnView { own: Some(T1), ..TxnView::default() });
    let met = together(&mut n, &keys, (now, None), &nobody);
    assert!(matches!(met, Err(RangeError::ReadIntent { .. })), "{met:?}");
    assert_eq!(met, alone(&mut n, &keys, (now, None), &nobody));
    let mine = together(&mut n, &keys, (now, None), &own).unwrap();
    assert_eq!(mine, [Some(b"later".to_vec()), Some(b"mine".to_vec()), Some([30, 0].repeat(100))]);
    // The newest of all the versions above the mark: reading again above it is enough.
    let (a, b) = (n.write(&key(30), b"x"), n.write(&key(8), b"y"));
    assert!(a < b);
    let window = Some(Hlc { physical: b.physical + 250, logical: 0 });
    let read = together(&mut n, &keys, (old, window), &own);
    assert_eq!(read, Err(RangeError::ReadUncertain { ts: b }));
    let after = Hlc { logical: b.logical + 1, ..b };
    let read = together(&mut n, &keys, (after, window), &own).unwrap();
    assert_eq!(read, [Some(b"y".to_vec()), Some(b"mine".to_vec()), Some(b"x".to_vec())]);
}

#[test]
fn keys_that_are_not_of_the_range_or_go_back_are_refused() {
    let (mut n, old) = node();
    for keys in [vec![key(1), vec![9]], vec![key(4), key(2)], vec![key(4), key(4)]] {
        let read = together(&mut n, &keys, (old, None), &TxnView::default());
        assert_eq!(read, Err(RangeError::OutOfRange), "{keys:?}");
    }
}
