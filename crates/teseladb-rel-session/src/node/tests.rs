use std::cell::Cell;

use teseladb_range::intents::TxnId;
use teseladb_rel_core::services::Isolation;
use teseladb_sqlwire::rel::{PROTOCOL_3_0, PROTOCOL_3_2};

use super::*;
use crate::crew::Address;

/// How long a commit of who is gone can take to come.
const WAIT: i64 = TTL + MAX_SKEW;

/// What it was asked to do, and how many times it was told to look again.
#[derive(Clone, Default)]
struct Told(Rc<Cell<Stop>>, Rc<Cell<u32>>);

impl Reach for Told {
    fn stop(&self, why: Stop) {
        self.0.set(why);
    }

    fn look_again(&self) {
        self.1.set(self.1.get() + 1);
    }
}

const OWNER: Owner = Owner { session: 7, txn: None };
const HOLDER: Owner = Owner { session: 8, txn: Some(TxnId(9)) };
const TABLE: Object = Object::Relation { database: Oid(5), relation: Oid(16384) };
const ADVISORY: Object = Object::Advisory { database: Oid(5), high: 1, low: 2, kind: 2 };

fn mark(physical: u64) -> Hlc {
    Hlc { physical, logical: 3 }
}

fn snapshot() -> Exported {
    let isolation = Isolation::RepeatableRead;
    Exported { at: mark(9), database: Oid(5), isolation, read_only: true }
}

#[test]
fn only_the_whole_key_cancels_a_statement() {
    let mut node = Sessions::new(2, 7);
    let (one, two) = (Told::default(), Told::default());
    let key = node.enter(PROTOCOL_3_2, [1; 32], one.clone());
    let other = node.enter(PROTOCOL_3_0, [2; 32], two.clone());
    assert!(key.backend.may_be_of(2) && key.backend != other.backend);
    let guess = CancelKey { secret: vec![9; 32], ..key.clone() };
    assert_eq!(node.answer(&Ask::Cancel(guess), 0), Answer::Found(false));
    assert_eq!(one.0.get(), Stop::No);
    assert_eq!(node.answer(&Ask::Cancel(key.clone()), 0), Answer::Found(true));
    assert_eq!((one.0.get(), two.0.get()), (Stop::Cancel, Stop::No));
    let ask = Ask::Stop(other.backend.0, Stop::Terminate);
    assert_eq!(node.answer(&ask, 0), Answer::Found(true));
    assert_eq!(two.0.get(), Stop::Terminate);
    node.leave(key.backend.0);
    assert_eq!(node.answer(&Ask::Cancel(key), 0), Answer::Found(false));
    assert_eq!(node.len(), 1);
    node.stop_all();
}

#[test]
fn a_number_in_use_is_not_given_again() {
    let mut node = Sessions::new(1, 0);
    let first = node.enter(PROTOCOL_3_0, [0; 32], Told::default());
    let backend = first.backend.0;
    assert!(node.reach(backend).is_some() && node.reach(backend + 1).is_none());
    assert_eq!(node.activity(backend).map(|a| a.backend), Some(backend));
    node.next = 0;
    let second = node.enter(PROTOCOL_3_0, [0; 32], Told::default());
    assert_ne!(first.backend, second.backend);
}

#[test]
fn a_snapshot_lasts_as_long_as_its_session() {
    let mut node = Sessions::new(1, 0);
    let key = node.enter(PROTOCOL_3_0, [0; 32], Told::default());
    let one = node.export(key.backend.0, snapshot());
    let two = node.export(key.backend.0, snapshot());
    assert_ne!(one, two);
    let parts: Vec<&str> = one.split('-').collect();
    assert_eq!((parts[0].len(), parts[1].len(), parts[2]), (8, 8, "1"));
    assert_eq!(node.answer(&Ask::Exported(one.clone()), 0), Answer::Exported(Some(snapshot())));
    node.forget_export(&one);
    assert_eq!(node.answer(&Ask::Exported(one), 0), Answer::Exported(None));
    node.leave(key.backend.0);
    assert_eq!(node.answer(&Ask::Exported(two), 0), Answer::Exported(None));
}

#[test]
fn it_counts_by_role_and_by_database_and_says_what_each_one_does() {
    let mut node = Sessions::new(1, 0);
    let keys: Vec<i32> =
        (0..3).map(|_| node.enter(PROTOCOL_3_0, [0; 32], Told::default()).backend.0).collect();
    for (i, key) in keys.iter().enumerate() {
        node.note(*key, |a| (a.user, a.database) = (Oid(10), Oid(i as u32 / 2 + 1)));
    }
    assert_eq!(node.answer(&Ask::Count(Of::Role(Oid(10))), 0), Answer::Count(3));
    assert_eq!(node.answer(&Ask::Count(Of::Database(Oid(1))), 0), Answer::Count(2));
    // One that works for another is no connection.
    node.note(keys[0], |a| a.kind = Kind::Parallel);
    assert_eq!(node.answer(&Ask::Count(Of::Database(Oid(1))), 0), Answer::Count(1));
    let Answer::Activity(all) = node.answer(&Ask::Activity(None), 0) else { panic!("activity") };
    assert_eq!(all.len(), 3);
    let Answer::Activity(one) = node.answer(&Ask::Activity(Some(keys[2])), 0) else {
        panic!("one")
    };
    assert_eq!((one.len(), one[0].database), (1, Oid(2)));
}

#[test]
fn what_it_was_told_of_the_databases_only_grows() {
    let mut node: Sessions<Told> = Sessions::new(1, 0);
    assert!(node.is_empty());
    assert_eq!((node.changes(Oid(5)), node.notified(Oid(5))), (Notices::default(), 0));
    node.answer(&Ask::Changing(Oid(5), 8), 0);
    node.answer(&Ask::Changing(Oid(5), 7), 0);
    let told = Notices { count: 2, version: 8, committed: 0, since: Some(0) };
    assert_eq!(node.changes(Oid(5)), told);
    // That a session waits for the leases of the versions before one is no notice of another change.
    node.answer(&Ask::Changed(Oid(5), 8), 0);
    node.answer(&Ask::Changed(Oid(5), 7), 0);
    assert_eq!(node.changes(Oid(5)), Notices { committed: 8, ..told });
    assert_eq!(node.changes(Oid(6)), Notices::default());
    node.answer(&Ask::Notified(Oid(5), 8), 0);
    node.answer(&Ask::Notified(Oid(5), 4), 0);
    assert_eq!(node.notified(Oid(5)), 8);
}

#[test]
fn a_node_that_starts_asks_the_others_which_changes_it_missed() {
    const FIRST: Oid = Oid(5);
    let nodes = || {
        let (mut old, mut new) = (Sessions::<Told>::new(1, 0), Sessions::<Told>::new(2, 0));
        new.misses();
        old.answer(&Ask::Changing(FIRST, 8), 0);
        (old, new)
    };
    let (mut old, mut new) = nodes();
    assert_eq!(new.changes(FIRST).since, None);
    assert_eq!(new.answer(&Ask::Told(2), 0), Answer::Told(false, Vec::new()));
    // One that hears of all of them tells it.
    let all = vec![old.answer(&Ask::Told(2), 0)];
    assert_eq!(new.learn(all.clone(), None, 40), [(FIRST, 8)]);
    assert_eq!(new.changes(FIRST), Notices { count: 1, version: 8, committed: 0, since: Some(40) });
    // Its link is cut and comes back, with nothing new. That another one has just gone does not matter.
    new.misses();
    assert_eq!(new.learn(all, Some(80), 90), []);
    assert_eq!(new.changes(FIRST), Notices { count: 1, version: 8, committed: 0, since: Some(90) });

    // The others start too: it takes what they know, and waits.
    let (mut old, mut new) = nodes();
    old.misses();
    for now in [40, 39 + WAIT] {
        new.learn(vec![old.answer(&Ask::Told(2), 0)], None, now);
        assert!(!new.hears());
        assert_eq!(new.changes(FIRST).version, 8);
    }
    new.learn(vec![old.answer(&Ask::Told(2), 0)], None, 40 + WAIT);
    assert!(new.hears());
    // It has to wait again the next time.
    new.misses();
    new.learn(vec![old.answer(&Ask::Told(2), 0)], None, 50 + WAIT);
    assert!(!new.hears());
}

#[test]
fn a_node_whose_others_are_gone_waits_only_for_what_they_can_have_left() {
    let start = || {
        let mut node = Sessions::<Told>::new(1, 0);
        node.misses();
        node
    };
    // There are no others, or none that was ever there: it hears of every change at once.
    let mut alone = start();
    assert_eq!(alone.learn(vec![], None, 40), []);
    assert_eq!(alone.changes(Oid(5)), Notices { since: Some(40), ..Notices::default() });
    // They are gone for long.
    let mut node = start();
    node.learn(vec![], Some(40), 40 + WAIT);
    assert!(node.hears());
    // The last one has just gone: the wait counts from then, and not from when the node asks.
    let mut node = start();
    node.learn(vec![], Some(40), 39 + WAIT);
    assert!(!node.hears());
    node.learn(vec![], Some(40), 40 + WAIT);
    assert!(node.hears());
}

#[test]
fn it_knows_who_listens_from_further_back() {
    let mut node = Sessions::new(1, 0);
    let ids = [(); 2].map(|()| node.enter(PROTOCOL_3_0, [0; 32], Told::default()).backend.0);
    let ask = Ask::Listening(Oid(5));
    assert_eq!(node.answer(&ask, 0), Answer::Listening(None));
    node.hear(Oid(5), ids[0], Some(40));
    node.hear(Oid(5), ids[1], Some(20));
    node.hear(Oid(6), ids[1], Some(1));
    assert_eq!(node.answer(&ask, 0), Answer::Listening(Some((20, ids[1]))));
    assert_eq!(node.listeners(Oid(5)).count(), 2);
    node.leave(ids[1]);
    assert_eq!(node.answer(&ask, 0), Answer::Listening(Some((40, ids[0]))));
    node.hear(Oid(5), ids[0], None);
    assert_eq!(node.answer(&ask, 0), Answer::Listening(None));
}

#[test]
fn the_messages_go_and_come_as_they_were() {
    let key = CancelKey { backend: BackendId(77), secret: vec![1, 2, 3, 4] };
    let leader = Address { node: 3, number: 4 };
    let terms = Terms { leader, backend: -2, database: Oid(5), user: Oid(10), most: 8 };
    let asks = [
        Ask::Cancel(key),
        Ask::Stop(-3, Stop::Terminate),
        Ask::Running(mark(4)),
        Ask::Exported("00000003-0000001B-1".to_owned()),
        Ask::Changing(Oid(5), 9),
        Ask::Changed(Oid(5), 9),
        Ask::Watch(vec![Blocker::Xid(4), Blocker::Session(8)]),
        Ask::Over(vec![Blocker::Session(8)]),
        Ask::Notified(Oid(5), 6),
        Ask::Listening(Oid(5)),
        Ask::Count(Of::Role(Oid(10))),
        Ask::Count(Of::Database(Oid(5))),
        Ask::Activity(None),
        Ask::Activity(Some(4)),
        Ask::Lock(NodeAsk::Take { owner: OWNER, object: TABLE, mode: 8, wait: true }),
        Ask::Lock(NodeAsk::Before { object: TABLE, first: 3, second: 2 }),
        Ask::Lock(NodeAsk::Note { owner: HOLDER, object: ADVISORY, mode: 5 }),
        Ask::Lock(NodeAsk::Leave { session: 7, object: TABLE, mode: 1 }),
        Ask::Lock(NodeAsk::LeaveTables { session: 7 }),
        Ask::Lock(NodeAsk::LeaveTxn { txn: TxnId(9) }),
        Ask::Lock(NodeAsk::LeaveAll { session: 7 }),
        Ask::Locks,
        Ask::Strong,
        Ask::Waits,
        Ask::Ended(12, mark(4)),
        Ask::Reload,
        Ask::Clock,
        Ask::LastCommit,
        Ask::Subscriptions(Oid(16_400)),
        Ask::Hire(terms, 3),
        Ask::Boxes { from: (2, 1), at: (9, 1), bytes: vec![7; 200] },
        Ask::Told(3),
    ];
    for ask in asks {
        let bytes = ask.encode();
        assert_eq!(Ask::decode(&bytes), Ok(ask));
        assert!((0..bytes.len()).all(|n| Ask::decode(&bytes[..n]).is_err()));
        assert!(Ask::decode(&[bytes, vec![0]].concat()).is_err());
    }
    let busy = Activity {
        backend: 4,
        application: "app".to_owned(),
        state: State::IdleInTransactionAborted,
        wait: Some(("Client".to_owned(), "ClientRead".to_owned())),
        address: Some("[::1]:5432".parse().unwrap()),
        encryption: Some(Encryption { bits: 256, ..Encryption::default() }),
        started: -1,
        kind: Kind::Sender,
        leader: -3,
        reads_from: Some(mark(5)),
        sending: Some(Sending {
            stage: Stage::Streaming,
            sent: 9,
            at: [8, 7, 6],
            lags: [Some(0), None, Some(5)],
            replied: -4,
        }),
        applying: Some(Applying {
            subscription: Oid(16_400),
            work: Work::Table(Oid(16_401)),
            last: 12,
            sent: -1,
            received: 2,
            reply: 11,
            replied: 3,
            state: b'w',
            at: 13,
        }),
        ..Activity::default()
    };
    let near = Activity { address: Some("127.0.0.1:1".parse().unwrap()), ..Activity::default() };
    let on = vec![(Blocker::Xid(4), false), (Blocker::Session(8), true)];
    let object = Object::Virtual { xid: (-1, 6) };
    let wait =
        Some(Wait { object, mode: 5, on, since_ms: 11, dying: true, older: Some((Oid(5), 9)) });
    let virtual_xid = (4, 2);
    let waits = SessionView {
        session: 7,
        pid: 4,
        xid: None,
        virtual_xid,
        in_transaction: true,
        wait,
        schema: vec![(Oid(5), 1 << 40)],
    };
    let still = waits.clone();
    let report = XidReport { running: vec![4, 5], free: vec![7..9, 20..30], completed: 6 };
    let answers = [
        Answer::Found(true),
        Answer::Running(report),
        Answer::Exported(Some(snapshot())),
        Answer::Exported(None),
        Answer::Count(-1),
        Answer::Listening(None),
        Answer::Listening(Some((7, 3))),
        Answer::Told(true, vec![(Oid(5), 8), (Oid(0), 1 << 40)]),
        Answer::Told(false, Vec::new()),
        Answer::Activity(vec![busy, near, Activity::default()]),
        Answer::Blocked(vec![Blocked { owner: HOLDER, soft: true }]),
        Answer::Locks(vec![(TABLE, OWNER, 1), (Object::Transaction { xid: 4 }, HOLDER, 7)]),
        Answer::Strong(vec![NodeAsk::Note { owner: HOLDER, object: TABLE, mode: 8 }]),
        Answer::Waits(vec![waits, SessionView { wait: None, xid: Some(3), ..still }]),
        Answer::Boxes(vec![4, 5]),
    ];
    for answer in answers {
        let bytes = answer.encode();
        assert_eq!(Answer::decode(&bytes), Ok(answer));
        assert!((0..bytes.len()).all(|n| Answer::decode(&bytes[..n]).is_err()));
    }
    let names = [Kind::Client, Kind::Sender, Kind::Applier, Kind::Parallel].map(Kind::name);
    assert_eq!(names[0], "client backend");
    assert!(names[1] != names[2]);
}

struct Nodes(std::cell::RefCell<Vec<Sessions<Told>>>);

impl Peers for Nodes {
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>> {
        Ok(self.0.borrow_mut().iter_mut().map(|n| n.answer(ask, 0)).collect())
    }
    fn tell(&self, ask: &Ask) {
        self.ask(ask).expect("the nodes");
    }
    fn changes(&self, database: Oid) -> Notices {
        self.0.borrow()[0].changes(database)
    }
    fn notified(&self, database: Oid) -> u64 {
        self.0.borrow()[0].notified(database)
    }
    fn hear(&self, database: Oid, backend: i32, from: Option<u64>) {
        self.0.borrow_mut()[0].hear(database, backend, from);
    }
    fn note(&self, backend: i32, change: &mut dyn FnMut(&mut Activity)) {
        self.0.borrow_mut()[0].note(backend, change);
    }
    fn round(&self) -> u64 {
        self.0.borrow()[0].round()
    }
}

#[test]
fn a_session_asks_the_nodes_it_was_given() {
    let mut c = crate::testing::client_with(teseladb_rel_core::FnTable::default());
    let s = &mut c.kit.session;
    assert_eq!(peers(s).err().expect("none yet").message, "the session has no nodes");
    let nodes = vec![Sessions::new(1, 0), Sessions::new(2, 0)];
    attach(s, Rc::new(Nodes(nodes.into())));
    let of = Of::Role(Oid(1));
    let counts = peers(s).expect("they are there").ask(&Ask::Count(of)).expect("both answer");
    assert_eq!(counts, [Answer::Count(0), Answer::Count(0)]);
}

#[test]
fn a_node_keeps_the_subscriptions_whose_worker_can_start_at_once() {
    let mut node = Sessions::<Told>::new(1, 0);
    assert_eq!(node.woken(0), (0, vec![]));
    node.answer(&Ask::Subscriptions(Oid::INVALID), 0);
    node.answer(&Ask::Subscriptions(Oid(9)), 0);
    assert_eq!(node.woken(0), (2, vec![Oid(9)]));
    assert_eq!(node.woken(2), (2, vec![]));
}

#[test]
fn a_session_that_goes_leaves_its_locks_and_its_number_is_not_given_again() {
    let mut node = Sessions::new(2, 7);
    let enter = |node: &mut Sessions<Told>| {
        let key = node.enter(PROTOCOL_3_2, [1; 32], Told::default());
        (key.backend.0, node.number(key.backend.0).expect("it is there"))
    };
    let (one, two) = (enter(&mut node), enter(&mut node));
    assert!(one.1 != two.1 && one.1 >> 48 == 2);
    let take = |session, mode| {
        let owner = Owner { session, txn: None };
        Ask::Lock(NodeAsk::Take { owner, object: TABLE, mode, wait: true })
    };
    assert_eq!(node.answer(&take(one.1, 8), 0), Answer::Blocked(Vec::new()));
    let held = Owner { session: one.1, txn: None };
    let blocked = vec![Blocked { owner: held, soft: false }];
    assert_eq!(node.answer(&take(two.1, 1), 0), Answer::Blocked(blocked));
    assert_eq!(node.answer(&Ask::Locks, 0), Answer::Locks(vec![(TABLE, held, 8)]));
    let note = NodeAsk::Note { owner: held, object: TABLE, mode: 8 };
    assert_eq!(node.answer(&Ask::Strong, 0), Answer::Strong(vec![note]));

    let on = vec![(Blocker::Session(one.1), false)];
    let wait = Wait { object: TABLE, mode: 1, on, since_ms: 5, dying: false, older: None };
    node.waiting(two.0, Some(wait.clone()), 0);
    node.note(two.0, |a| (a.transaction, a.transactions, a.xid) = (4, 3, 9));
    let Answer::Waits(views) = node.answer(&Ask::Waits, 0) else { panic!("waits") };
    let of = |n: u64| views.iter().find(|v| v.session == n).expect("a view").clone();
    assert_eq!((of(one.1).wait, of(one.1).in_transaction, of(one.1).xid), (None, false, None));
    let view = of(two.1);
    assert_eq!((view.wait, view.in_transaction, view.xid), (Some(wait), true, Some(9)));
    assert_eq!((view.pid, view.virtual_xid), (two.0, (two.0, 3)));

    node.leave(one.0);
    assert_eq!(node.number(one.0), None);
    assert_eq!(node.answer(&take(two.1, 1), 0), Answer::Blocked(Vec::new()));
}

#[test]
fn a_prepared_transaction_ends_in_the_node_of_its_number() {
    let mut node = Sessions::<Told>::new(1, 0);
    node.xids.add_block(3..10);
    let xid = node.xids.assign().expect("a number");
    assert_eq!(node.answer(&Ask::Ended(xid + 1, mark(4)), 0), Answer::Found(false));
    assert_eq!(node.answer(&Ask::Ended(xid, mark(4)), 0), Answer::Found(true));
    assert!(!node.xids.is_running(xid));
}

#[test]
fn the_last_commit_is_the_one_of_the_highest_mark() {
    let mut node = Sessions::<Told>::new(1, 0);
    assert_eq!(node.answer(&Ask::LastCommit, 0), Answer::LastCommit(None));
    node.committed(8, mark(20));
    node.committed(9, mark(10));
    let last = Answer::LastCommit(Some((8, mark(20))));
    assert_eq!(node.answer(&Ask::LastCommit, 0), last);
    for answer in [last, Answer::LastCommit(None)] {
        assert_eq!(Answer::decode(&answer.encode()), Ok(answer));
    }
}

/// Who waits is told as soon as one of those it waits for ends its transaction, releases a lock or goes: the pause between
/// two looks is only for what nobody tells.
#[test]
fn who_waits_looks_again_when_the_other_ends() {
    let mut node = Sessions::new(1, 0);
    let (told, idle) = (Told::default(), Told::default());
    let one = node.enter(PROTOCOL_3_0, [0; 32], Told::default()).backend.0;
    let two = node.enter(PROTOCOL_3_0, [0; 32], told.clone()).backend.0;
    node.enter(PROTOCOL_3_0, [0; 32], idle.clone());
    let session = node.number(one).unwrap();
    node.xids.add_block(3..10);
    let xid = node.xids.assign().unwrap();
    let wait = |on| {
        let on = vec![(on, false)];
        Some(Wait { object: TABLE, mode: 1, on, since_ms: 5, dying: false, older: None })
    };
    let times = || told.1.replace(0);

    node.waiting(two, wait(Blocker::Session(session)), 0);
    node.note(one, |a| (a.transaction, a.transactions) = (4, 1));
    node.note(one, |a| a.xid = xid);
    assert_eq!(times(), 0);
    node.note(one, |a| a.transaction = 0);
    assert_eq!(times(), 1);
    // One after another: the first one ended.
    node.note(one, |a| (a.transaction, a.transactions) = (5, 2));
    node.note(one, |a| (a.transaction, a.transactions) = (6, 3));
    assert_eq!(times(), 1);
    node.lock(NodeAsk::Leave { session, object: TABLE, mode: 8 }, 0);
    node.lock(NodeAsk::LeaveTables { session: session + 1 }, 0);
    assert_eq!(times(), 1);

    node.waiting(two, wait(Blocker::Xid(xid)), 0);
    node.lock(NodeAsk::LeaveTables { session }, 0);
    assert_eq!(times(), 0);
    assert_eq!(node.answer(&Ask::Ended(xid, mark(4)), 0), Answer::Found(true));
    assert_eq!(times(), 1);
    assert!(!node.end_xid(xid, mark(4)));

    node.waiting(two, wait(Blocker::Session(session)), 0);
    node.leave(one);
    assert_eq!(times(), 1);
    node.waiting(two, None, 0);
    node.lock(NodeAsk::LeaveTables { session }, 0);
    assert_eq!((times(), idle.1.get()), (0, 0));
    assert_eq!(node.take_over(), []);
}

/// Those of another node are asked to say when they end, and say it once.
#[test]
fn who_waits_in_another_node_is_told_too() {
    let (mut node, mut other) = (Sessions::new(1, 0), Sessions::new(2, 0));
    let told = Told::default();
    let one = node.enter(PROTOCOL_3_0, [0; 32], Told::default()).backend.0;
    let two = other.enter(PROTOCOL_3_0, [0; 32], told.clone()).backend.0;
    let session = node.number(one).unwrap();
    node.xids.add_block(3..10);
    let xid = node.xids.assign().unwrap();
    node.note(one, |a| (a.transaction, a.transactions, a.xid) = (4, 1, xid));

    let far = [Blocker::Session(session), Blocker::Xid(xid)];
    let near = Blocker::Session(other.number(two).unwrap());
    let on = far.iter().chain([&near]).map(|b| (*b, false)).collect();
    let wait = Wait { object: TABLE, mode: 1, on, since_ms: 5, dying: false, older: None };
    assert_eq!(other.elsewhere(&wait), far);
    other.waiting(two, Some(wait), 0);
    // Those that are not of the node, or do nothing, are not watched.
    let watch = Ask::Watch([&far[..], &[near, Blocker::Xid(xid + 1)]].concat());
    assert_eq!(node.answer(&watch, 0), Answer::Found(true));
    assert_eq!(node.take_over(), []);
    // One that releases a lock and goes on says so, and its end later.
    node.lock(NodeAsk::Leave { session, object: TABLE, mode: 8 }, 0);
    assert_eq!(node.take_over(), [far[0]]);
    node.end_xid(xid, mark(4));
    node.note(one, |a| a.transaction = 0);
    let over = node.take_over();
    assert_eq!(over, [far[1], far[0]]);
    assert_eq!(other.answer(&Ask::Over(over), 0), Answer::Found(true));
    assert_eq!(told.1.get(), 1);
    node.note(one, |a| (a.transaction, a.transactions) = (5, 2));
    node.note(one, |a| a.transaction = 0);
    assert_eq!(node.take_over(), []);
}
