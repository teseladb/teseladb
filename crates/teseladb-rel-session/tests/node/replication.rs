//! The slots and the origins of the replication, over the keys that the nodes share. The answers are those of the reference
//! for the same statements.

use teseladb_rel_session::dispatch;
use teseladb_rel_session::logical::slots::obsolete::invalidate;

use crate::statements::Client;

const SLOTS: &str = "select slot_name from pg_get_replication_slots() order by 1";

/// The columns of a query are told before it fails: only the error counts then.
fn told(c: &mut Client, text: &str, answer: &str) {
    let sent = c.send(text);
    let from = if answer.starts_with("ERROR") { sent.find("ERROR") } else { None };
    assert_eq!(&sent[from.unwrap_or(0)..], answer, "{text}");
}

#[test]
fn an_origin_is_of_who_takes_it() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| told(&mut c, text, answer);
    check(
        "select pg_replication_origin_create('pg_x')",
        "ERROR: replication origin name \"pg_x\" is reserved (Origin names \"any\", \"none\", and names starting with \"pg_\" are reserved.)\n",
    );
    check(
        "select pg_replication_origin_create('None')",
        "ERROR: replication origin name \"None\" is reserved (Origin names \"any\", \"none\", and names starting with \"pg_\" are reserved.)\n",
    );
    check("select pg_replication_origin_create('l29a') > 0", "?column?\nt\n[SELECT 1]\n");
    check(
        "select pg_replication_origin_create('l29a')",
        "ERROR: duplicate key value violates unique constraint \"pg_replication_origin_roname_index\" (Key (roname)=(l29a) already exists.)\n",
    );
    check(
        "select pg_replication_origin_oid('nope')",
        "pg_replication_origin_oid\nnull\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_progress('nope', true)",
        "ERROR: replication origin \"nope\" does not exist\n",
    );
    check(
        "select pg_replication_origin_progress('l29a', true)",
        "pg_replication_origin_progress\nnull\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_session_progress(true)",
        "ERROR: no replication origin is configured\n",
    );
    check(
        "select pg_replication_origin_session_reset()",
        "ERROR: no replication origin is configured\n",
    );
    check(
        "select pg_replication_origin_xact_setup('0/1', now())",
        "ERROR: no replication origin is configured\n",
    );
    check(
        "select pg_replication_origin_advance('l29a', '0/AB')",
        "pg_replication_origin_advance\n\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_progress('l29a', true)",
        "pg_replication_origin_progress\n0/000000AB\n[SELECT 1]\n",
    );
    check(
        "select external_id, remote_lsn, local_lsn from pg_show_replication_origin_status()",
        "external_id|remote_lsn|local_lsn\nl29a|0/000000AB|0/00000000\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_session_setup('l29a', 77)",
        "ERROR: replication origin with ID 1 is not active for PID 77\n",
    );
    check(
        "select pg_replication_origin_session_setup('l29a')",
        "pg_replication_origin_session_setup\n\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_session_setup('l29a')",
        "ERROR: cannot setup replication origin when one is already setup\n",
    );
    check(
        "select pg_replication_origin_session_is_setup()",
        "pg_replication_origin_session_is_setup\nt\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_session_progress(false)",
        "pg_replication_origin_session_progress\n0/000000AB\n[SELECT 1]\n",
    );
    let mut other = c.another();
    for (text, answer) in [
        (
            "select pg_replication_origin_advance('l29a', '0/AC')",
            "replication origin with ID 1 is already active for PID",
        ),
        (
            "select pg_replication_origin_drop('l29a')",
            "could not drop replication origin with ID 1, in use by PID",
        ),
    ] {
        let told = other.send(text);
        assert!(told.contains(&format!("ERROR: {answer} ")), "{text}: {told}");
    }
    let mut check = |text: &str, answer: &str| told(&mut c, text, answer);
    check(
        "select pg_replication_origin_session_reset()",
        "pg_replication_origin_session_reset\n\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_session_is_setup()",
        "pg_replication_origin_session_is_setup\nf\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_drop('l29a')",
        "pg_replication_origin_drop\n\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_origin_drop('l29a')",
        "ERROR: replication origin \"l29a\" does not exist\n",
    );
    check(
        "select pg_replication_origin_create(repeat('x', 513))",
        "ERROR: replication origin name is too long (Replication origin names must be no longer than 512 bytes.)\n",
    );
}

#[test]
fn a_transaction_says_how_far_its_origin_was_replayed() {
    let mut c = Client::new();
    let progress = "select pg_replication_origin_session_progress(false) as at";
    c.send("create table t (a int); select pg_replication_origin_create('o')");
    c.send("select pg_replication_origin_session_setup('o')");
    let write = |c: &mut Client, at: &str, end: &str| {
        c.send("begin");
        c.send(&format!("select pg_replication_origin_xact_setup('{at}', now())"));
        c.send("insert into t values (1)");
        c.send(end);
        c.send(progress)
    };
    assert_eq!(write(&mut c, "0/10", "commit"), "at\n0/00000010\n[SELECT 1]\n");
    assert_eq!(write(&mut c, "0/20", "rollback"), "at\n0/00000010\n[SELECT 1]\n");
    assert_eq!(
        c.send(
            "select remote_lsn, local_lsn > '0/0' as here from pg_show_replication_origin_status()"
        ),
        "remote_lsn|here\n0/00000010|t\n[SELECT 1]\n"
    );
    // The end of the session leaves it.
    dispatch::end(&mut c.session).expect("the end");
    assert_eq!(
        c.another().send("select pg_replication_origin_drop('o')"),
        "pg_replication_origin_drop\n\n[SELECT 1]\n"
    );
}

#[test]
fn a_slot_is_kept_until_it_is_dropped_or_its_session_ends() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| told(&mut c, text, answer);
    check(
        "select pg_create_physical_replication_slot('L29')",
        "ERROR: replication slot name \"L29\" contains invalid character\n",
    );
    check(
        "select pg_create_physical_replication_slot('')",
        "ERROR: replication slot name \"\" is too short\n",
    );
    check(
        "select pg_create_physical_replication_slot('pg_conflict_detection')",
        "ERROR: replication slot name \"pg_conflict_detection\" is reserved\n",
    );
    check(
        "select pg_create_physical_replication_slot('l29p', false, true)",
        "pg_create_physical_replication_slot\n(l29p,)\n[SELECT 1]\n",
    );
    check(
        "select slot_name, plugin, slot_type, datoid, temporary, active, xmin, catalog_xmin, restart_lsn, confirmed_flush_lsn, wal_status, safe_wal_size, two_phase, two_phase_at, inactive_since is null, conflicting, invalidation_reason, failover, synced, slotsync_skip_reason from pg_get_replication_slots()",
        "slot_name|plugin|slot_type|datoid|temporary|active|xmin|catalog_xmin|restart_lsn|confirmed_flush_lsn|wal_status|safe_wal_size|two_phase|two_phase_at|?column?|conflicting|invalidation_reason|failover|synced|slotsync_skip_reason\nl29p|null|physical|null|t|t|null|null|null|null|null|null|f|null|f|null|null|f|f|null\n[SELECT 1]\n",
    );
    check(
        "select pg_create_physical_replication_slot('l29p', false, true)",
        "ERROR: replication slot \"l29p\" already exists\n",
    );
    check(
        "select ((pg_create_physical_replication_slot('l29p', true, true)).lsn is not null) as reserved",
        "reserved\nt\n[SELECT 1]\n",
    );
    check(
        "select slot_name, active, restart_lsn is null as none, wal_status from pg_get_replication_slots()",
        "slot_name|active|none|wal_status\nl29p|t|f|reserved\n[SELECT 1]\n",
    );
    check(
        "select slot_name, lsn is null as none from pg_copy_physical_replication_slot('l29p', 'l29q')",
        "slot_name|none\nl29q|t\n[SELECT 1]\n",
    );
    check(
        "select pg_copy_logical_replication_slot('l29p', 'l29r')",
        "ERROR: cannot copy logical replication slot \"l29p\" as a physical replication slot\n",
    );
    check(
        "select pg_create_physical_replication_slot('l29p', false, true)",
        "pg_create_physical_replication_slot\n(l29p,)\n[SELECT 1]\n",
    );
    check(
        "select pg_replication_slot_advance('l29p', '0/1')",
        "ERROR: replication slot \"l29p\" cannot be advanced (This slot has never previously reserved WAL, or it has been invalidated.)\n",
    );
    check("select pg_replication_slot_advance('nope', '0/0')", "ERROR: invalid target WAL LSN\n");
    check(
        "select pg_replication_slot_advance('nope', '0/1')",
        "ERROR: replication slot \"nope\" does not exist\n",
    );
    check(
        "select pg_drop_replication_slot('nope')",
        "ERROR: replication slot \"nope\" does not exist\n",
    );
    check(
        "select pg_copy_physical_replication_slot('nope', 'l29q')",
        "ERROR: replication slot \"nope\" does not exist\n",
    );
    check(
        "select pg_sync_replication_slots()",
        "ERROR: replication slots can only be synchronized to a standby server\n",
    );
    check(
        "select pg_create_logical_replication_slot('l29l', 'no_such_plugin')",
        "ERROR: library \"no_such_plugin\" may not be used as an output plugin\n",
    );
    check(
        "select pg_create_logical_replication_slot('l29l', 'pgoutput', true, false, true)",
        "ERROR: cannot enable failover for a temporary replication slot\n",
    );
    check(
        "select slot_name, lsn > '0/0' as at from pg_create_logical_replication_slot('l29l', 'pgoutput')",
        "slot_name|at\nl29l|t\n[SELECT 1]\n",
    );
    check(
        "select slot_name, plugin, slot_type, datoid, active, restart_lsn = confirmed_flush_lsn as same, conflicting from pg_get_replication_slots()",
        "slot_name|plugin|slot_type|datoid|active|same|conflicting\nl29l|pgoutput|logical|5|f|t|f\n[SELECT 1]\n",
    );
    check(
        "select slot_name from pg_copy_logical_replication_slot('l29l', 'l29m', true)",
        "slot_name\nl29m\n[SELECT 1]\n",
    );
    check("select pg_drop_replication_slot('l29l')", "pg_drop_replication_slot\n\n[SELECT 1]\n");
    check(
        "select slot_name, temporary, active from pg_get_replication_slots()",
        "slot_name|temporary|active\nl29m|t|t\n[SELECT 1]\n",
    );
    let mut other = c.another();
    let told = other.send("select pg_drop_replication_slot('l29m')");
    assert!(told.contains("ERROR: replication slot \"l29m\" is active for PID "), "{told}");
    other.send("select pg_create_physical_replication_slot('stays')");
    dispatch::end(&mut c.session).expect("the end");
    assert_eq!(other.send(SLOTS), "slot_name\nstays\n[SELECT 1]\n");
}

#[test]
fn a_slot_that_nobody_uses_is_marked_after_a_while() {
    const HOUR: i64 = 3_600_000_000;
    let mut c = Client::new();
    c.send("select pg_create_physical_replication_slot('idle', true)");
    c.send("select pg_create_physical_replication_slot('empty')");
    c.send("select pg_create_physical_replication_slot('mine', true, true)");
    let state = "select slot_name, wal_status, invalidation_reason from pg_get_replication_slots() order by 1";
    let before = "slot_name|wal_status|invalidation_reason\nempty|null|null\nidle|reserved|null\nmine|reserved|null\n[SELECT 3]\n";
    invalidate(&mut c.session).expect("a look");
    assert_eq!(c.send(state), before);
    c.session.guc.set("idle_replication_slot_timeout", "60");
    c.port.rest(HOUR / 2);
    c.session.guc.set("idle_replication_slot_timeout", "3600");
    invalidate(&mut c.session).expect("a look");
    assert_eq!(c.send(state), before);
    c.port.rest(HOUR);
    c.port.logged.take();
    invalidate(&mut c.session).expect("a look");
    // The one that needs nothing stays, and the one that a session has is marked once the session leaves it.
    assert_eq!(
        c.send(state),
        "slot_name|wal_status|invalidation_reason\nempty|null|null\nidle|lost|idle_timeout\nmine|reserved|null\n[SELECT 3]\n"
    );
    assert_eq!(
        c.port.logged.take(),
        [
            "invalidating obsolete replication slot \"idle\"",
            "terminating process 1 to release replication slot \"mine\"",
        ]
    );
    told(
        &mut c,
        "select pg_replication_slot_advance('idle', '0/1')",
        "ERROR: can no longer access replication slot \"idle\" (This replication slot has been invalidated due to \"idle_timeout\".)\n",
    );
}

#[test]
fn a_slot_lasts_as_long_as_the_history_that_the_ranges_keep() {
    const DAY_MS: u64 = 86_400_000;
    const STATE: &str = "select slot_name, wal_status, restart_lsn is null as none, invalidation_reason from pg_get_replication_slots() order by 1";
    const HEAD: &str = "slot_name|wal_status|none|invalidation_reason";
    const PEEK: &str = "select count(*) from pg_logical_slot_peek_binary_changes('old', null, null, 'proto_version', '1', 'publication_names', 'p')";
    let mut c = Client::new();
    c.send("create table t (a int primary key)");
    c.send("create publication p for table t");
    c.send("select pg_create_logical_replication_slot('old', 'pgoutput')");
    c.send("insert into t values (1)");
    c.cluster.pass(3_000);
    told(&mut c, STATE, &format!("{HEAD}\nold|reserved|f|null\n[SELECT 1]\n"));
    told(&mut c, PEEK, "count\n4\n[SELECT 1]\n");

    // A second of history leaves the slot without its changes, and nobody gets some of them only.
    c.cluster.keep_history(1_000);
    c.cluster.pass(3_000);
    told(&mut c, STATE, &format!("{HEAD}\nold|lost|f|null\n[SELECT 1]\n"));
    let sent = c.send(PEEK);
    assert!(sent.contains("ERROR: requested WAL segment 0000000"), "{sent}");
    assert!(sent.contains(" has already been removed"), "{sent}");

    // What the ranges forgot does not come back with more history.
    c.cluster.keep_history(DAY_MS);
    c.cluster.pass(3_000);
    c.send("select pg_create_logical_replication_slot('young', 'pgoutput')");
    c.cluster.pass(3_000);
    let both = |old: &str| format!("{HEAD}\nold|lost|{old}\nyoung|reserved|f|null\n[SELECT 2]\n");
    told(&mut c, STATE, &both("f|null"));
    c.port.logged.take();
    invalidate(&mut c.session).expect("a look");
    assert_eq!(c.port.logged.take(), ["invalidating obsolete replication slot \"old\""]);
    told(&mut c, STATE, &both("t|wal_removed"));
    told(
        &mut c,
        PEEK,
        "ERROR: can no longer access replication slot \"old\" (This replication slot has been invalidated due to \"wal_removed\".)\n",
    );
}
