//! 025 lane R47 (decision of 30-11-2026): a backup at a mark takes the users, roles and API keys
//! of that mark, never those of now. Group 0 keeps, for each batch of the security state, the
//! batch that undoes it, with its mark; `security_at` undoes those above the mark, and refuses a
//! mark the history no longer reaches (dropped, replaced by a restore, or before the snapshot a
//! node started from without it).

use teseladb_bson::Document;
use teseladb_hlc::Hlc;
use teseladb_meta::command::{Group0Command, NodeAddrs, RestoredSecurity};
use teseladb_meta::group0::{Group0Result, Group0Sm, SNAPSHOT_VERSION_WITHOUT_DROPPED_AT};
use teseladb_meta::security::{Expect, Principal, Security, SecurityOp};
use teseladb_meta::security_log::{SecurityAtError, SecurityLog, security_at, undo_of};
use teseladb_multiraft::{ApplyCtx, StateMachine};
use teseladb_types::GroupId;

fn mark(index: u64) -> Hlc {
    Hlc { physical: 1_000 + index, logical: 0 }
}

fn run(sm: &mut Group0Sm, cmd: &Group0Command) -> Group0Result {
    let index = sm.applied_index() + 1;
    let ctx = ApplyCtx { group: GroupId(0), index, term: 1, ts: mark(index) };
    sm.apply(&cmd.encode(), &ctx).unwrap()
}

fn cluster() -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 2, ..NodeAddrs::default() },
        cert_fingerprint: [0; 32],
    };
    run(&mut sm, &boot);
    sm
}

fn doc(kind: Principal, name: &str, tag: &str) -> Vec<u8> {
    Document::new()
        .with("_id", format!("admin.{name}"))
        .with(kind.name_field(), name)
        .with("db", "admin")
        .with("tag", tag)
        .to_bytes()
        .unwrap()
}

fn put(kind: Principal, name: &str, expect: Expect, tag: &str) -> SecurityOp {
    SecurityOp::put(kind, expect, doc(kind, name, tag)).unwrap()
}

fn tags(s: &Security, kind: Principal) -> Vec<Vec<u8>> {
    s.list(kind, None).into_iter().map(<[u8]>::to_vec).collect()
}

#[test]
fn a_backup_at_a_mark_takes_the_users_and_roles_of_that_mark() {
    let (u, r) = (Principal::User, Principal::Role);
    let mut sm = cluster();
    let ok = Group0Result::Ok;
    // At the first mark: ann (v1) and the role ops.
    let first = Group0Command::Security(vec![
        put(u, "ann", Expect::Absent, "v1"),
        put(r, "ops", Expect::Absent, "role"),
    ]);
    assert_eq!(run(&mut sm, &first), ok);
    let at_first = mark(sm.applied_index());
    let state_first = sm.security.clone();
    // Then ann changes twice in one batch, bob comes, the role goes.
    let second = Group0Command::Security(vec![
        put(u, "ann", Expect::Present, "v2"),
        put(u, "ann", Expect::Present, "v3"),
        put(u, "bob", Expect::Absent, "b"),
        SecurityOp::remove(r, doc(r, "ops", "role")).unwrap(),
    ]);
    assert_eq!(run(&mut sm, &second), ok);
    let at_second = mark(sm.applied_index());
    let state_second = sm.security.clone();
    // A refused batch leaves no history.
    let refused = Group0Command::Security(vec![put(u, "bob", Expect::Absent, "again")]);
    assert_ne!(run(&mut sm, &refused), ok);
    assert_eq!(sm.security_log.records.len(), 2);

    let back = security_at(&sm.security, &sm.security_log, at_first).unwrap();
    assert_eq!(tags(&back, u), tags(&state_first, u));
    assert_eq!(tags(&back, r), tags(&state_first, r));
    let now = security_at(&sm.security, &sm.security_log, at_second).unwrap();
    assert_eq!(tags(&now, u), tags(&state_second, u));
    assert_eq!(now.version, sm.security.version);
    // Before the first batch: nobody.
    let empty = security_at(&sm.security, &sm.security_log, mark(1)).unwrap();
    assert!(tags(&empty, u).is_empty() && tags(&empty, r).is_empty());

    // The snapshot keeps the history; one without it starts at its last mark.
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).unwrap();
    assert_eq!(copy.security_log, sm.security_log);
    let mut old = Group0Sm::default();
    old.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_DROPPED_AT)).unwrap();
    assert!(old.security_log.records.is_empty());
    let refused = security_at(&old.security, &old.security_log, at_first);
    assert!(matches!(refused, Err(SecurityAtError::BelowHistory { .. })), "{refused:?}");
    let last = old.ddl.applied_mark.expect("the snapshot knows its last mark");
    assert_eq!(old.security_log.floor, last);
    assert!(security_at(&old.security, &old.security_log, last).is_ok());
}

/// A snapshot that knew no mark (before the catalog log, version 16 and older) leaves the
/// history's floor unknown, not at the beginning: every mark is refused until the first entry the
/// copy applies, whose mark becomes the floor.
#[test]
fn a_snapshot_without_marks_refuses_every_mark_until_the_first_entry() {
    use teseladb_meta::ddl_log::UNKNOWN_FLOOR;
    use teseladb_meta::group0::SNAPSHOT_VERSION_WITHOUT_DDL;
    let u = Principal::User;
    let mut sm = cluster();
    let first = Group0Command::Security(vec![put(u, "ann", Expect::Absent, "v1")]);
    assert_eq!(run(&mut sm, &first), Group0Result::Ok);
    let now = mark(sm.applied_index());
    let mut old = Group0Sm::default();
    old.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_DDL)).unwrap();
    assert_eq!(old.ddl.applied_mark, None);
    assert_eq!(*old.security_log, SecurityLog::starting_at(None));
    assert!(old.security_log.floor_unknown());
    let refused = security_at(&old.security, &old.security_log, now);
    assert_eq!(refused, Err(SecurityAtError::BelowHistory { floor: UNKNOWN_FLOOR }));
    // The first entry sets the floor; its mark on is answered, below it is refused.
    let second = Group0Command::Security(vec![put(u, "bob", Expect::Absent, "b")]);
    assert_eq!(run(&mut old, &second), Group0Result::Ok);
    let floor = mark(old.applied_index());
    assert_eq!(old.security_log.floor, floor);
    let back = security_at(&old.security, &old.security_log, floor).unwrap();
    assert_eq!(tags(&back, u), tags(&old.security, u));
    let refused = security_at(&old.security, &old.security_log, now);
    assert_eq!(refused, Err(SecurityAtError::BelowHistory { floor }));
}

#[test]
fn a_restore_replaces_the_history_and_a_mark_before_it_is_refused() {
    let u = Principal::User;
    let mut sm = cluster();
    let first = Group0Command::Security(vec![put(u, "ann", Expect::Absent, "v1")]);
    assert_eq!(run(&mut sm, &first), Group0Result::Ok);
    let before = mark(sm.applied_index());
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::default(),
        indexes: Box::default(),
        security: Some(Box::new(RestoredSecurity::default())),
    };
    assert_eq!(run(&mut sm, &restore), Group0Result::Ok);
    let restored = mark(sm.applied_index());
    assert!(sm.security_log.records.is_empty());
    let refused = security_at(&sm.security, &sm.security_log, before);
    assert_eq!(refused, Err(SecurityAtError::BelowHistory { floor: restored }));
    assert!(security_at(&sm.security, &sm.security_log, restored).is_ok());
}

#[test]
fn the_oldest_batches_go_past_the_limit_and_raise_the_floor() {
    let u = Principal::User;
    let mut log = SecurityLog::default();
    let big = "x".repeat(512 * 1024);
    let mut s = Security::default();
    let mut i = 0_u64;
    while log.floor == (Hlc { physical: 0, logical: 0 }) {
        i += 1;
        let op = put(u, &format!("u{i}"), Expect::Absent, &big);
        let undo = undo_of(&s, std::slice::from_ref(&op));
        s.apply(&[op]).unwrap();
        log.record(mark(i), undo);
        assert!(log.bytes() <= teseladb_meta::security_log::MAX_BYTES);
    }
    assert_eq!(log.floor, mark(1));
    assert!(matches!(security_at(&s, &log, mark(0)), Err(SecurityAtError::BelowHistory { .. })));
    let back = security_at(&s, &log, mark(1)).unwrap();
    assert_eq!(back.users.len(), 1);
}
