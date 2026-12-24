//! What changed in the ranges since a mark (032 `Kv::changes`): with what a node kept, it is what there is.

mod cluster;

use std::collections::BTreeMap;
use std::rc::Rc;

use cluster::TestCluster;
use cluster::conn::{A, B, Conn, two};
use teseladb_rel_core::services::{Isolation, WaitPolicy};
use teseladb_rel_core::{Session, SqlResult, Txn, states};
use teseladb_rel_store::kv::{
    Kept, KvChange, KvSource, KvWrite, ReadAt, ScanOpts, Span, WriteBatch,
};
use teseladb_rel_txn::service::Txns;
use teseladb_types::Rng;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

const KEYS: [&[u8]; 8] =
    [b"\x01a", b"\x01b", b"\x01c", b"\x01d", b"\x01w", b"\x01x", b"\x01y", b"\x01yy"];

/// The two ranges.
fn span() -> Span {
    Span { start: b"\x01a".to_vec(), end: b"\x01z".to_vec() }
}

fn apply(rows: &mut Rows, changes: &[KvChange], own: bool) {
    for change in changes.iter().filter(|c| c.own == own) {
        match &change.value {
            Some(value) => rows.insert(change.key.clone(), value.bytes.to_vec()),
            None => rows.remove(&change.key),
        };
    }
}

/// What a statement finds that changed, with how far it goes, and all it sees.
type Found = (Option<(Vec<KvChange>, Option<Kept>)>, Rows);

fn try_read(c: &mut Conn, since: Kept) -> SqlResult<Found> {
    c.statement(|txns, s, at| {
        let kv = txns.kv(s)?;
        let found = kv.borrow_mut().changes(span(), since, at)?;
        let changes = match found {
            Some(mut changes) => {
                let all: SqlResult<_> = std::iter::from_fn(|| changes.next().transpose()).collect();
                Some((all?, changes.upto()))
            }
            None => None,
        };
        let mut scan = kv.borrow_mut().scan(span(), at, ScanOpts::default())?;
        let rows = std::iter::from_fn(|| scan.next().transpose());
        let rows = rows.map(|row| row.map(|(k, v)| (k, v.bytes.to_vec())));
        Ok((changes, rows.collect::<SqlResult<_>>()?))
    })
}

fn read(c: &mut Conn, since: Kept) -> Found {
    try_read(c, since).unwrap()
}

/// What a node keeps for all its sessions.
#[derive(Default)]
struct Node {
    rows: Rows,
    since: Kept,
}

impl Node {
    /// Brings it up to date from a session, which has to see with it what it sees without it. Whether it could be.
    fn refresh(&mut self, c: &mut Conn, why: &str) -> SqlResult<bool> {
        let (changes, all) = try_read(c, self.since)?;
        let Some((changes, upto)) = changes else {
            // The snapshot of the session is of before.
            let (changes, all) = try_read(c, Kept::default())?;
            let mut rows = Rows::new();
            let changes = changes.expect("all there is").0;
            apply(&mut rows, &changes, false);
            apply(&mut rows, &changes, true);
            assert_eq!(rows, all, "{why}");
            return Ok(false);
        };
        apply(&mut self.rows, &changes, false);
        self.since = upto.expect("the history is there");
        let mut rows = self.rows.clone();
        apply(&mut rows, &changes, true);
        assert_eq!(rows, all, "{why}");
        Ok(true)
    }
}

fn write(c: &mut Conn, key: &[u8], value: Option<String>) -> bool {
    let written = c.statement(|txns, s, at| {
        let mut batch = WriteBatch { at, wait: WaitPolicy::Skip, ..WriteBatch::default() };
        match value {
            Some(value) => batch.put(key.to_vec(), value.into_bytes()),
            None => batch.delete(key.to_vec()),
        }
        txns.kv(s).unwrap().borrow_mut().write(batch).unwrap()
    });
    matches!(written, KvWrite::Done(_))
}

/// Several sessions write, undo and end at random; each brings up to date what the node keeps in the middle of its work.
fn run(seed: u64, many_clocks: bool) -> [usize; 2] {
    let (one, two, cluster) = two();
    if many_clocks {
        cluster.many_clocks();
    }
    let mut conns = [one, two, Conn::new(&cluster)];
    // Whether each is in a transaction, and in how many savepoints.
    let mut open = [None::<u32>; 3];
    let (mut rng, mut kept, mut times) = (Rng::new(seed), Node::default(), [0; 2]);
    for step in 0..120 {
        let at = rng.below(3);
        let c = &mut conns[at];
        let why = format!("seed {seed}, step {step}, session {at}");
        let Some(depth) = open[at] else {
            let some = [Isolation::ReadCommitted, Isolation::RepeatableRead];
            c.begin(some[rng.below(2)]);
            open[at] = Some(0);
            continue;
        };
        let txns = c.txns.clone();
        match rng.below(12) {
            0..5 => {
                let key = KEYS[rng.below(KEYS.len())];
                write(c, key, (rng.below(4) > 0).then(|| format!("{seed}.{step}")));
            }
            5..8 => match kept.refresh(c, &why) {
                Ok(way) => times[usize::from(way)] += 1,
                // With many clocks its mark had to go up, and what it had read is no longer so.
                Err(e) => {
                    assert!(
                        many_clocks && e.code == states::T_R_SERIALIZATION_FAILURE,
                        "{why}: {e:?}"
                    );
                    (0..depth).for_each(|_| txns.sub_abort(c.s()).unwrap());
                    c.rollback();
                    open[at] = None;
                }
            },
            8 => {
                txns.sub_begin(c.s()).unwrap();
                open[at] = Some(depth + 1);
            }
            9 if depth > 0 => {
                match rng.below(2) {
                    0 => txns.sub_abort(c.s()).unwrap(),
                    _ => txns.sub_commit(c.s()).unwrap(),
                }
                open[at] = Some(depth - 1);
            }
            10 => cluster.flush(),
            _ => {
                (0..depth).for_each(|_| txns.sub_commit(c.s()).unwrap());
                match rng.below(3) {
                    0 => c.rollback(),
                    _ => c.commit().unwrap(),
                }
                open[at] = None;
            }
        }
    }
    times
}

#[test]
fn what_a_node_kept_and_what_changed_are_what_each_session_sees() {
    let mut times = [0; 2];
    for seed in 0..40 {
        let some = run(seed, seed % 4 == 3);
        times = [times[0] + some[0], times[1] + some[1]];
    }
    // Both ways happened.
    assert!(times[0] > 10 && times[1] > 200, "{times:?}");
}

/// It wrote before the mark of the read and committed after it: the next read finds it all the same.
#[test]
fn a_transaction_open_during_a_read_is_not_lost() {
    let (mut one, mut two, _) = two();
    one.begin(Isolation::ReadCommitted);
    one.write(A, "late");
    two.begin(Isolation::ReadCommitted);
    let (changes, _) = read(&mut two, Kept::default());
    let (changes, upto) = changes.unwrap();
    let values: Vec<_> = changes.iter().map(|c| c.value.clone().unwrap().bytes.to_vec()).collect();
    assert_eq!(values, [b"a0", b"b0"]);
    two.write(B, "after");
    two.commit().unwrap();
    one.commit().unwrap();
    two.begin(Isolation::ReadCommitted);
    let (changes, next) = read(&mut two, upto.unwrap()).0.unwrap();
    let keys: Vec<_> = changes.iter().map(|c| (c.key.as_slice(), c.own)).collect();
    assert_eq!(keys, [(A, false), (B, false)]);
    // From there on, nothing.
    let (changes, _) = read(&mut two, next.unwrap()).0.unwrap();
    assert!(changes.is_empty(), "{changes:?}");
    two.commit().unwrap();
}

/// A key that others changed and the transaction wrote comes with the two values: only the first one is of all.
#[test]
fn what_the_transaction_wrote_comes_apart() {
    let (mut one, _, _) = two();
    one.begin(Isolation::ReadCommitted);
    one.write(A, "mine");
    let (changes, upto) = read(&mut one, Kept::default()).0.unwrap();
    let of = |c: &KvChange| (c.key.clone(), c.value.clone().unwrap().bytes.to_vec(), c.own);
    let wanted = [(A, "a0", false), (A, "mine", true), (B, "b0", false)];
    let wanted = wanted.map(|(k, v, own)| (k.to_vec(), v.as_bytes().to_vec(), own));
    assert_eq!(changes.iter().map(of).collect::<Vec<_>>(), wanted);
    // Its own comes again every time, also once it is all undone.
    let (again, _) = read(&mut one, upto.unwrap()).0.unwrap();
    assert_eq!(again.iter().map(|c| (c.key.as_slice(), c.own)).collect::<Vec<_>>(), [(A, true)]);
    one.rollback();
}

/// Whoever has what is newer than its snapshot asks from its own mark on: only what the transaction wrote comes, wherever it
/// wrote it, also to one that reads for it.
#[test]
fn only_what_the_transaction_wrote_comes_from_its_own_mark_on() {
    let (mut one, mut two, cluster) = two();
    one.begin(Isolation::ReadCommitted);
    one.write(A, "mine");
    let txns = one.txns.clone();
    txns.sub_begin(one.s()).unwrap();
    one.write(B, "undone");
    txns.sub_abort(one.s()).unwrap();
    two.begin(Isolation::ReadCommitted);
    two.write(b"\x01w", "theirs");
    two.commit().unwrap();
    cluster.pass(50);
    let own = |txns: &Txns, s: &mut Session, at: ReadAt| {
        let kept = Kept { from: at.mark, seen: at.mark };
        let kv = txns.kv(s).unwrap();
        let mut changes = kv.borrow_mut().changes(span(), kept, at).unwrap().expect("its own mark");
        let all = std::iter::from_fn(|| changes.next().unwrap());
        all.map(|c| (c.key, c.value.unwrap().bytes.to_vec(), c.own)).collect::<Vec<_>>()
    };
    let mine = vec![(A.to_vec(), b"mine".to_vec(), true)];
    let (found, shared) = one.statement(|t, s, at| (own(t, s, at), t.share(s).unwrap().unwrap()));
    assert_eq!(found, mine);
    let mut other = Conn::new(&cluster);
    let joined = other.txns.clone();
    joined.join(other.s(), &shared).unwrap();
    let at = joined.at(other.s()).unwrap();
    assert_eq!(own(&joined, other.s(), at), mine);
}

/// The history is kept for a while: who comes later has to read it all.
#[test]
fn a_history_that_was_collected_is_told() {
    let (mut one, _, cluster): (Conn, Conn, Rc<TestCluster>) = two();
    let refresh = |c: &mut Conn, since| {
        c.begin(Isolation::ReadCommitted);
        let found = read(c, since).0;
        c.commit().unwrap();
        found
    };
    let (_, upto) = refresh(&mut one, Kept::default()).unwrap();
    assert!(refresh(&mut one, upto.unwrap()).is_some());
    cluster.keep_history(1_000);
    cluster.pass(4_000);
    assert_eq!(refresh(&mut one, upto.unwrap()), None);
    let (all, upto) = refresh(&mut one, Kept::default()).unwrap();
    assert_eq!(all.len(), 2);
    assert!(refresh(&mut one, upto.unwrap()).unwrap().0.is_empty());
}
