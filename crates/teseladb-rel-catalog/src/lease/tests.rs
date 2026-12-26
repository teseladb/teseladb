use super::*;
use crate::testing::kit;
use teseladb_rel_testkit::Kit;

const DB: Oid = Oid(5);

fn two() -> (Leases<MemoryHost>, Leases<MemoryHost>) {
    let host = MemoryHost::new();
    let other = host.core(1);
    (Leases::new(Rc::new(host)), Leases::new(Rc::new(other)))
}

#[test]
fn the_next_statement_of_another_core_sees_a_change() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let first = b.acquire(&mut other.session, DB).unwrap();
    a.change(&mut kit.session, DB).unwrap();
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first + 1);
}

#[test]
fn a_statement_stays_at_its_version_and_holds_back_only_the_second_change() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    b.start(&mut other.session);
    let first = b.acquire(&mut other.session, DB).unwrap();
    let before = kit.clock.get();
    a.change(&mut kit.session, DB).unwrap();
    assert_eq!(kit.clock.get(), before);
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first);
    // The lease has to run out: nobody ends the statement.
    a.change(&mut kit.session, DB).unwrap();
    assert!(kit.clock.get() >= before + TTL + MAX_SKEW);
    other.clock.set(kit.clock.get());
    assert_eq!(b.check(&mut other.session).unwrap_err().code, states::T_R_SERIALIZATION_FAILURE);
    b.end(&mut other.session);
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first + 2);
}

#[test]
fn a_lease_is_renewed_at_half_its_life_and_the_old_ones_go_back() {
    let mut kit = kit();
    let (a, _) = two();
    let s = &mut kit.session;
    a.acquire(s, DB).unwrap();
    a.change(s, DB).unwrap();
    a.acquire(s, DB).unwrap();
    assert_eq!(a.host.leases(s, DB).unwrap().len(), 1);
    let first = a.host.leases(s, DB).unwrap()[0].expiry;
    a.renew(s).unwrap();
    assert_eq!(a.host.leases(s, DB).unwrap()[0].expiry, first);
    s.env().sleep((TTL / 2 + 1) as u64).unwrap();
    a.renew(s).unwrap();
    assert!(a.host.leases(s, DB).unwrap()[0].expiry > first);
}

#[test]
fn a_core_that_stops_holds_nobody_back() {
    const OTHER: Oid = Oid(6);
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let t = &mut other.session;
    b.acquire(t, DB).unwrap();
    b.acquire(t, OTHER).unwrap();
    b.leave_all(t).unwrap();
    let s = &mut kit.session;
    for database in [DB, OTHER] {
        assert!(a.host.leases(s, database).unwrap().is_empty());
        let before = kit.clock.get();
        a.change(s, database).unwrap();
        a.change(s, database).unwrap();
        assert_eq!(kit.clock.get(), before);
    }
    // Nothing is left to renew either.
    t.env().sleep(TTL.cast_unsigned()).unwrap();
    b.renew(t).unwrap();
    assert!(b.host.leases(t, DB).unwrap().is_empty());
}

#[test]
fn two_cores_never_give_the_same_identifier() {
    let mut kit = kit();
    let (a, b) = two();
    let s = &mut kit.session;
    let mut seen: Vec<Oid> = (0..OidBlock::SIZE + 5).map(|_| a.next_oid(s).unwrap()).collect();
    seen.extend((0..10).map(|_| b.next_oid(s).unwrap()));
    let count = seen.len();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!((seen.len(), seen[0]), (count, Oid::FIRST_NORMAL));
}

#[test]
fn a_change_is_seen_when_it_commits_and_not_only_when_the_lease_is_renewed() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let (s, t) = (&mut kit.session, &mut other.session);
    let first = b.acquire(t, DB).unwrap();
    // The holders are told before the commit, and this one asks for a lease before it too.
    a.host.notify(s, DB, first + 1).unwrap();
    assert_eq!(b.acquire(t, DB).unwrap(), first);
    assert_eq!(b.valid(DB, t.env().now()), None);
    assert!(a.host.advance(s, DB, first).unwrap());
    assert_eq!(b.acquire(t, DB).unwrap(), first + 1);
    assert_eq!(b.valid(DB, t.env().now()), Some(first + 1));
    // The second change is still to come.
    a.host.notify(s, DB, first + 2).unwrap();
    assert_eq!(b.acquire(t, DB).unwrap(), first + 1);
    assert_eq!(b.valid(DB, t.env().now()), None);
    assert!(a.host.advance(s, DB, first + 1).unwrap());
    assert_eq!(b.acquire(t, DB).unwrap(), first + 2);
    assert_eq!(b.valid(DB, t.env().now()), Some(first + 2));
}

#[test]
fn a_core_knows_with_its_first_lease_that_the_changes_it_was_told_of_are_done() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let (s, t) = (&mut kit.session, &mut other.session);
    (0..3).for_each(|_| a.change(s, DB).unwrap());
    let last = b.acquire(t, DB).unwrap();
    assert_eq!(b.valid(DB, t.env().now()), Some(last));
}

#[test]
fn several_changes_in_a_row_and_a_notice_that_comes_late_leave_no_doubt() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let (s, t) = (&mut kit.session, &mut other.session);
    let first = b.acquire(t, DB).unwrap();
    (0..3).for_each(|_| a.change(s, DB).unwrap());
    assert_eq!(b.valid(DB, t.env().now()), None);
    assert_eq!(b.acquire(t, DB).unwrap(), first + 3);
    assert_eq!(b.valid(DB, t.env().now()), Some(first + 3));
    a.host.notify(s, DB, first + 2).unwrap();
    assert_eq!(b.valid(DB, t.env().now()), Some(first + 3));
}

#[test]
fn the_change_after_one_that_was_undone_makes_the_same_version_and_is_waited_for() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let (s, t) = (&mut kit.session, &mut other.session);
    let first = b.acquire(t, DB).unwrap();
    a.host.notify(s, DB, first + 1).unwrap();
    b.acquire(t, DB).unwrap();
    t.env().sleep(TTL as u64).unwrap();
    b.acquire(t, DB).unwrap();
    assert_eq!(b.valid(DB, t.env().now()), Some(first));
    a.host.notify(s, DB, first + 1).unwrap();
    assert_eq!(b.valid(DB, t.env().now()), None);
    assert_eq!(b.acquire(t, DB).unwrap(), first);
    assert_eq!(b.valid(DB, t.env().now()), None);
    assert!(a.host.advance(s, DB, first).unwrap());
    assert_eq!(b.acquire(t, DB).unwrap(), first + 1);
    assert_eq!(b.valid(DB, t.env().now()), Some(first + 1));
}

#[test]
fn the_first_lease_of_a_core_can_be_of_a_version_that_is_about_to_change() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    a.change(&mut kit.session, DB).unwrap();
    let next = a.host.committed(&mut kit.session, DB).unwrap() + 1;
    a.host.notify(&mut kit.session, DB, next).unwrap();
    let first = b.acquire(&mut other.session, DB).unwrap();
    assert!(a.host.advance(&mut kit.session, DB, first).unwrap());
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first + 1);
}

#[test]
fn a_core_that_can_miss_a_notice_reads_the_committed_version_for_each_statement() {
    let mut kit = kit();
    let s = &mut kit.session;
    let host = Rc::new(MemoryHost::new());
    let a = Leases::new(host.clone());
    assert_eq!(a.acquire(s, DB).unwrap(), 0);
    assert!(a.valid(DB, s.env().now()).is_some());
    // Its link is cut, and a change that nobody tells it of commits.
    host.hears(DB, None);
    host.advance(s, DB, 0).unwrap();
    assert_eq!(a.valid(DB, s.env().now()), None);
    assert_eq!(a.acquire(s, DB).unwrap(), 1);
    assert_eq!(a.valid(DB, s.env().now()), None);
    host.advance(s, DB, 1).unwrap();
    assert_eq!(a.acquire(s, DB).unwrap(), 2);
    // It hears of the changes again, but what it read before can be of one it missed.
    host.advance(s, DB, 2).unwrap();
    host.hears(DB, Some(7));
    assert_eq!(a.valid(DB, s.env().now()), None);
    assert_eq!(a.acquire(s, DB).unwrap(), 3);
    assert_eq!(a.valid(DB, s.env().now()), Some(3));
    // The others told it of one that is still to commit.
    host.hears(DB, None);
    host.notify(s, DB, 4).unwrap();
    host.hears(DB, Some(9));
    assert_eq!(a.acquire(s, DB).unwrap(), 3);
    assert_eq!(a.valid(DB, s.env().now()), None);
    host.advance(s, DB, 3).unwrap();
    assert_eq!(a.acquire(s, DB).unwrap(), 4);
    assert_eq!(a.valid(DB, s.env().now()), Some(4));
}

#[test]
fn a_change_that_never_commits_is_forgotten() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let t = &mut other.session;
    let first = b.acquire(t, DB).unwrap();
    a.host.notify(&mut kit.session, DB, first + 1).unwrap();
    assert_eq!(b.acquire(t, DB).unwrap(), first);
    assert_eq!(b.valid(DB, t.env().now()), None);
    t.env().sleep(TTL as u64).unwrap();
    assert_eq!(b.acquire(t, DB).unwrap(), first);
    assert_eq!(b.valid(DB, t.env().now()), Some(first));
}

#[test]
fn a_change_by_states_waits_for_the_statements_at_an_older_version() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let (s, t) = (&mut kit.session, &mut other.session);
    a.acquire(s, DB).unwrap();
    let first = b.acquire(t, DB).unwrap();
    a.change(s, DB).unwrap();
    // Nobody runs at the old version, and its node gives it back.
    b.leave(t, DB).unwrap();
    let before = s.env().now();
    a.wait_for_committed(s, DB).unwrap();
    assert_eq!(s.env().now(), before);
    assert_eq!(a.acquire(s, DB).unwrap(), first + 1);
    // Now a statement does, and nobody ends it.
    b.start(t);
    b.acquire(t, DB).unwrap();
    a.change(s, DB).unwrap();
    b.leave(t, DB).unwrap();
    a.wait_for_committed(s, DB).unwrap();
    assert!(s.env().now() >= before + TTL);
}

/// The leases of a core, as the others see them.
fn seen(a: &Leases<MemoryHost>, s: &mut Session, holder: u64) -> Vec<(u64, i64)> {
    let all = a.host.leases(s, DB).unwrap();
    all.iter().filter(|l| l.holder == holder).map(|l| (l.version, l.expiry)).collect()
}

#[test]
fn a_change_waits_for_a_statement_however_long_it_lasts() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    b.start(&mut other.session);
    let first = b.acquire(&mut other.session, DB).unwrap();
    a.change(&mut kit.session, DB).unwrap();
    // The node of the statement goes on renewing its lease, though the version is no longer the last.
    for _ in 0..5 {
        other.clock.set(other.clock.get() + TTL / 2 + 1);
        b.renew(&mut other.session).unwrap();
    }
    b.check(&mut other.session).unwrap();
    let expiry = other.clock.get() + TTL;
    assert_eq!(seen(&a, &mut kit.session, 1), [(first, expiry)]);
    // Without its node, the lease runs out.
    a.change(&mut kit.session, DB).unwrap();
    assert!(kit.clock.get() >= expiry + MAX_SKEW);
}

#[test]
fn a_lease_that_ended_is_not_renewed() {
    let mut other = kit();
    let (a, b) = two();
    let s = &mut other.session;
    b.start(s);
    b.acquire(s, DB).unwrap();
    a.change(&mut kit().session, DB).unwrap();
    let before = seen(&a, s, 1);
    s.env().sleep(TTL as u64).unwrap();
    b.renew(s).unwrap();
    // The core has one of the last version too, for the next statement.
    assert_eq!(seen(&a, s, 1)[..1], before);
    assert_eq!(b.check(s).unwrap_err().code, states::T_R_SERIALIZATION_FAILURE);
}

#[test]
fn a_statement_that_waits_for_another_goes_on_at_the_newest_version() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let t = &mut other.session;
    let b = Rc::new(b);
    let counts = b.clone();
    t.slot::<SchemaInUse>().free = Some(Rc::new(move |versions| counts.free(versions)));
    b.start(t);
    let first = b.acquire(t, DB).unwrap();
    assert!(b.is_newest(t));
    a.change(&mut kit.session, DB).unwrap();
    // It learns of it with the next lock it gets, if it does not have to wait.
    assert!(!b.is_newest(t));
    t.slot::<SchemaInUse>().let_go();
    b.check(t).unwrap();
    assert_eq!(b.acquire(t, DB).unwrap(), first + 1);
    let before = kit.clock.get();
    a.change(&mut kit.session, DB).unwrap();
    assert_eq!(kit.clock.get(), before);
    // From then on it stays at the one it took.
    assert_eq!(b.acquire(t, DB).unwrap(), first + 1);
}

/// What is done while a request is in its way.
type During = Box<dyn FnOnce(&mut Session)>;

/// A core whose ranges fail, or that does something else while it waits for them.
#[derive(Default)]
struct Shaky {
    host: MemoryHost,
    /// How many of the next leases are written and answered with an error.
    lost: Cell<u32>,
    /// How many of the next ones are not taken out.
    kept: Cell<u32>,
    /// What happens before the next one is written again or taken out, and once it is asked for.
    at_renew: RefCell<Option<During>>,
    at_release: RefCell<Option<During>>,
    at_lease: RefCell<Option<During>>,
    /// And once every core is told that someone waits.
    at_want: RefCell<Option<During>>,
}

impl Shaky {
    fn new() -> (Rc<Shaky>, Rc<Leases<Shaky>>) {
        let host = Rc::new(Shaky { host: MemoryHost::new(), ..Shaky::default() });
        (host.clone(), Rc::new(Leases::new(host)))
    }

    /// The versions of its leases, as the others see them.
    fn seen(&self, s: &mut Session) -> Vec<u64> {
        self.host.leases(s, DB).unwrap().iter().map(|l| l.version).collect()
    }

    /// Whether this one of some fails.
    fn fails(left: &Cell<u32>) -> SqlResult<()> {
        let now = left.get();
        left.set(now.saturating_sub(1));
        if now == 0 { Ok(()) } else { Err(SqlError::internal("no range answers")) }
    }
}

fn run(during: &RefCell<Option<During>>, s: &mut Session) {
    if let Some(during) = during.take() {
        during(s);
    }
}

impl Host for Shaky {
    fn lease(&self, s: &mut Session, database: Oid, row: u64, expiry: i64) -> SqlResult<u64> {
        let version = self.host.lease(s, database, row, expiry)?;
        run(&self.at_lease, s);
        Shaky::fails(&self.lost).map(|()| version)
    }
    fn renew(
        &self,
        s: &mut Session,
        database: Oid,
        row: u64,
        version: u64,
        expiry: i64,
    ) -> SqlResult<()> {
        run(&self.at_renew, s);
        self.host.renew(s, database, row, version, expiry)
    }
    fn release(&self, s: &mut Session, database: Oid, row: u64) -> SqlResult<()> {
        run(&self.at_release, s);
        Shaky::fails(&self.kept)?;
        self.host.release(s, database, row)
    }
    fn leases(&self, s: &mut Session, database: Oid) -> SqlResult<Vec<Lease>> {
        self.host.leases(s, database)
    }
    fn committed(&self, s: &mut Session, database: Oid) -> SqlResult<u64> {
        self.host.committed(s, database)
    }
    fn advance(&self, s: &mut Session, database: Oid, from: u64) -> SqlResult<bool> {
        self.host.advance(s, database, from)
    }
    fn notify(&self, s: &mut Session, database: Oid, version: u64) -> SqlResult<()> {
        self.host.notify(s, database, version)
    }
    fn want(&self, s: &mut Session, database: Oid, committed: u64) {
        self.host.want(s, database, committed);
        run(&self.at_want, s);
    }
    fn notices(&self, database: Oid) -> Notices {
        self.host.notices(database)
    }
    fn reserve_oids(&self, s: &mut Session, count: u32) -> SqlResult<u32> {
        self.host.reserve_oids(s, count)
    }
}

/// A core whose statement began before a change that is done, and whoever changes the schema again.
fn behind() -> (Rc<Shaky>, Rc<Leases<Shaky>>, Rc<Leases<MemoryHost>>, Kit, Kit) {
    let (mut kit, mut other) = (kit(), kit());
    let (host, a) = Shaky::new();
    let b = Rc::new(Leases::new(Rc::new(host.host.core(1))));
    b.start(&mut other.session);
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), 0);
    a.change(&mut kit.session, DB).unwrap();
    b.leave(&mut other.session, DB).unwrap();
    (host, a, b, kit, other)
}

/// How long the next change waits.
fn next_change(a: &Leases<Shaky>, kit: &mut Kit) -> i64 {
    let before = kit.clock.get();
    a.change(&mut kit.session, DB).unwrap();
    kit.clock.get() - before
}

/// The core has nothing newer, and keeps the lease for its next statement until someone waits for it.
#[test]
fn a_lease_of_an_older_version_that_nobody_uses_goes_back_when_a_change_waits_for_it() {
    let (host, a, b, mut kit, mut other) = behind();
    b.end(&mut other.session);
    assert_eq!(host.seen(&mut kit.session), [0]);
    host.at_want.replace(Some(Box::new(move |_| b.leave_older(&mut other.session, DB).unwrap())));
    assert_eq!(next_change(&a, &mut kit), POLL.cast_signed());
}

#[test]
fn a_change_waits_for_a_statement_at_an_older_version_and_no_longer() {
    let (host, a, b, mut kit, mut other) = behind();
    let seen = host.clone();
    host.at_want.replace(Some(Box::new(move |s| {
        b.leave_older(&mut other.session, DB).unwrap();
        assert_eq!(seen.seen(s), [0]);
        b.end(&mut other.session);
    })));
    assert_eq!(next_change(&a, &mut kit), POLL.cast_signed());
}

/// Whoever changes the schema has read nothing of it since another core changed it, as when it commits what another session
/// prepared.
#[test]
fn a_change_does_not_wait_for_what_its_own_core_left_behind() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    a.acquire(&mut kit.session, DB).unwrap();
    b.change(&mut other.session, DB).unwrap();
    let before = kit.clock.get();
    a.change(&mut kit.session, DB).unwrap();
    assert_eq!(kit.clock.get(), before);
}

/// A node that was out did not hear that someone waits.
#[test]
fn who_waits_for_the_leases_of_older_versions_says_so_again() {
    let (host, a, b, mut kit, mut other) = behind();
    b.end(&mut other.session);
    let back = host.clone();
    host.at_want.replace(Some(Box::new(move |_| {
        let hears: During = Box::new(move |_| b.leave_older(&mut other.session, DB).unwrap());
        back.at_want.replace(Some(hears));
    })));
    assert_eq!(next_change(&a, &mut kit), WANT_AGAIN + POLL.cast_signed());
}

/// Its versions are nobody's, and no statement of it ends.
#[test]
fn what_a_session_that_is_gone_worked_at_goes_back_when_the_leases_are_renewed() {
    let (host, a, b, mut kit, mut other) = behind();
    let versions = other.session.slot::<SchemaInUse>().take();
    b.free(versions);
    assert_eq!(b.acquire(&mut kit.session, DB).unwrap(), 1);
    b.renew(&mut other.session).unwrap();
    assert_eq!(host.seen(&mut kit.session), [1]);
    assert_eq!(next_change(&a, &mut kit), 0);
}

/// The core knows of every row that can be there until its range says that it is not: nobody else would take it out, and a
/// change waits for it until it runs out.
#[test]
fn a_lease_that_is_not_taken_out_is_taken_out_later_and_no_statement_fails() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (host, a) = Shaky::new();
    a.start(s);
    let first = a.acquire(s, DB).unwrap();
    a.change(s, DB).unwrap();
    // The statement ends with a version that nobody else uses once another session has the last one.
    a.end(s);
    a.start(s);
    host.kept.set(2);
    assert_eq!(a.acquire(s, DB).unwrap(), first + 1);
    a.end(s);
    assert_eq!(host.seen(s), [first, first + 1]);
    a.renew(s).unwrap();
    assert_eq!(host.seen(s), [first + 1]);
    // Whoever is asked for them hears that they are still there.
    host.kept.set(1);
    a.leave(s, DB).unwrap_err();
    a.leave(s, DB).unwrap();
    assert!(host.seen(s).is_empty());
}

#[test]
fn a_lease_that_was_written_and_not_answered_for_is_taken_out() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (host, a) = Shaky::new();
    host.lost.set(1);
    a.acquire(s, DB).unwrap_err();
    assert_eq!(host.seen(s), [0]);
    // One that is asked for meanwhile is of another row.
    a.start(s);
    host.kept.set(1);
    assert_eq!(a.acquire(s, DB).unwrap(), 0);
    assert_eq!(host.seen(s), [0, 0]);
    a.renew(s).unwrap();
    assert_eq!(host.seen(s), [0]);
    a.check(s).unwrap();
}

/// Two statements of a core ask at once, and the second one has its answer first: both work under one lease, and what the
/// other wrote goes.
#[test]
fn two_leases_of_a_version_asked_for_at_once_leave_one() {
    let (mut kit, mut other) = (kit(), kit());
    let (host, a) = Shaky::new();
    let (meanwhile, long) = (a.clone(), Rc::new(RefCell::new(None)));
    let kept = long.clone();
    host.at_lease.replace(Some(Box::new(move |_| {
        meanwhile.start(&mut other.session);
        assert_eq!(meanwhile.acquire(&mut other.session, DB).unwrap(), 0);
        kept.replace(Some(other));
    })));
    let s = &mut kit.session;
    a.start(s);
    assert_eq!(a.acquire(s, DB).unwrap(), 0);
    assert_eq!(host.seen(s), [0]);
    a.end(s);
    a.leave(s, DB).unwrap();
    // The other one still works under it.
    assert_eq!(host.seen(s), [0]);
    let mut other = long.take().unwrap();
    a.check(&mut other.session).unwrap();
    a.end(&mut other.session);
    a.leave(s, DB).unwrap();
    assert!(host.seen(s).is_empty());
}

/// The ranges of a database do not answer, and the statements of the others go on.
#[test]
fn what_cannot_be_given_back_keeps_no_other_lease_from_being_renewed() {
    const OTHERS: std::ops::Range<u32> = 6..14;
    let mut kit = kit();
    let s = &mut kit.session;
    let (host, a) = Shaky::new();
    a.start(s);
    OTHERS.for_each(|d| assert_eq!(a.acquire(s, Oid(d)).unwrap(), 0));
    host.lost.set(1);
    a.acquire(s, DB).unwrap_err();
    s.env().sleep((TTL / 2 + 1).cast_unsigned()).unwrap();
    host.kept.set(1);
    a.renew(s).unwrap_err();
    s.env().sleep((TTL / 2).cast_unsigned()).unwrap();
    a.check(s).unwrap();
}

/// Taken out while it was being written again, it would be there once more after its range said that it was not.
#[test]
fn a_lease_given_back_while_it_is_renewed_is_taken_out_after() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (host, a) = Shaky::new();
    a.acquire(s, DB).unwrap();
    s.env().sleep((TTL / 2 + 1).cast_unsigned()).unwrap();
    let meanwhile = a.clone();
    host.at_renew.replace(Some(Box::new(move |s| meanwhile.leave(s, DB).unwrap())));
    a.renew(s).unwrap();
    assert!(host.seen(s).is_empty());
}

/// Its range answers after its end, and a change went on meanwhile: whoever works under it cannot commit.
#[test]
fn a_lease_renewed_after_its_end_is_worth_nothing() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (host, a) = Shaky::new();
    a.start(s);
    a.acquire(s, DB).unwrap();
    s.env().sleep((TTL / 2 + 1).cast_unsigned()).unwrap();
    let other = host.clone();
    host.at_renew.replace(Some(Box::new(move |s| {
        s.env().sleep(TTL.cast_unsigned()).unwrap();
        assert!(other.advance(s, DB, 0).unwrap());
    })));
    a.renew(s).unwrap();
    assert_eq!(a.check(s).unwrap_err().code, states::T_R_SERIALIZATION_FAILURE);
}

/// Nothing changed all that time: the version is still the committed one once the new lease is there.
#[test]
fn a_statement_whose_lease_ended_goes_on_under_a_new_one_of_the_same_version() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (host, a) = Shaky::new();
    a.start(s);
    a.acquire(s, DB).unwrap();
    s.env().sleep(TTL.cast_unsigned()).unwrap();
    a.check(s).unwrap_err();
    a.renew(s).unwrap();
    a.check(s).unwrap();
    assert_eq!(host.seen(s), [0]);
}

#[test]
fn a_lease_given_back_before_the_statement_uses_it_is_asked_for_again() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (host, leases) = Shaky::new();
    let first = leases.acquire(s, DB).unwrap();
    assert!(host.advance(s, DB, first).unwrap());
    host.notify(s, DB, first + 1).unwrap();
    // It gives back the lease of the first version as it takes that of the second.
    let told = leases.clone();
    host.at_release.replace(Some(Box::new(move |s| told.leave(s, DB).unwrap())));
    leases.start(s);
    assert_eq!(leases.acquire(s, DB).unwrap(), first + 1);
    leases.check(s).unwrap();
}

#[test]
fn a_version_that_only_a_long_statement_uses_is_not_the_newest() {
    let (mut kit, mut long, mut other) = (kit(), kit(), kit());
    let (a, b) = two();
    b.start(&mut long.session);
    let first = b.acquire(&mut long.session, DB).unwrap();
    a.change(&mut kit.session, DB).unwrap();
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first + 1);
    b.leave(&mut other.session, DB).unwrap();
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first + 1);
}
