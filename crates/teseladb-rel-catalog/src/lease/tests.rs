use super::*;
use crate::testing::kit;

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
    a.change(&mut kit.session, DB, false).unwrap();
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first + 1);
}

#[test]
fn a_statement_stays_at_its_version_and_holds_back_only_the_second_change() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    b.start(&mut other.session);
    let first = b.acquire(&mut other.session, DB).unwrap();
    let before = kit.clock.get();
    a.change(&mut kit.session, DB, false).unwrap();
    assert_eq!(kit.clock.get(), before);
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first);
    // The lease has to run out: nobody ends the statement.
    a.change(&mut kit.session, DB, false).unwrap();
    assert!(kit.clock.get() >= before + TTL + MAX_SKEW);
    other.clock.set(kit.clock.get());
    assert_eq!(b.check(&mut other.session).unwrap_err().code, states::T_R_SERIALIZATION_FAILURE);
    b.end(&mut other.session).unwrap();
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first + 2);
}

#[test]
fn an_exclusive_change_waits_for_the_statements_at_the_version_it_replaces() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    b.start(&mut other.session);
    b.acquire(&mut other.session, DB).unwrap();
    let before = kit.clock.get();
    a.change(&mut kit.session, DB, true).unwrap();
    assert!(kit.clock.get() >= before + TTL);
}

#[test]
fn a_lease_is_renewed_at_half_its_life_and_the_old_ones_go_back() {
    let mut kit = kit();
    let (a, _) = two();
    let s = &mut kit.session;
    a.acquire(s, DB).unwrap();
    a.change(s, DB, false).unwrap();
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
    a.host.notify(s, DB).unwrap();
    assert_eq!(b.acquire(t, DB).unwrap(), first);
    a.host.notify(s, DB).unwrap();
    assert!(a.host.advance(s, DB, first).unwrap());
    assert_eq!(b.acquire(t, DB).unwrap(), first + 1);
    // The second change is still to come.
    assert!(a.host.advance(s, DB, first + 1).unwrap());
    assert_eq!(b.acquire(t, DB).unwrap(), first + 2);
    assert_eq!(b.valid(DB, t.env().now()), Some(first + 2));
}

#[test]
fn the_first_lease_of_a_core_can_be_of_a_version_that_is_about_to_change() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    a.change(&mut kit.session, DB, false).unwrap();
    a.host.notify(&mut kit.session, DB).unwrap();
    let first = b.acquire(&mut other.session, DB).unwrap();
    assert!(a.host.advance(&mut kit.session, DB, first).unwrap());
    assert_eq!(b.acquire(&mut other.session, DB).unwrap(), first + 1);
}

#[test]
fn a_change_that_never_commits_is_forgotten() {
    let (mut kit, mut other) = (kit(), kit());
    let (a, b) = two();
    let t = &mut other.session;
    let first = b.acquire(t, DB).unwrap();
    a.host.notify(&mut kit.session, DB).unwrap();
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
    a.change(s, DB, false).unwrap();
    // Nobody runs at the old version, and its node gives it back.
    b.leave(t, DB, false).unwrap();
    let before = s.env().now();
    a.wait_for_committed(s, DB).unwrap();
    assert_eq!(s.env().now(), before);
    assert_eq!(a.acquire(s, DB).unwrap(), first + 1);
    // Now a statement does, and nobody ends it.
    b.start(t);
    b.acquire(t, DB).unwrap();
    a.change(s, DB, false).unwrap();
    b.leave(t, DB, false).unwrap();
    a.wait_for_committed(s, DB).unwrap();
    assert!(s.env().now() >= before + TTL);
}
