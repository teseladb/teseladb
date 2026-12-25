//! What the sessions count and tell of themselves, as SQL gives it. The answers are those of the reference.

use teseladb_rel_core::Oid;
use teseladb_rel_nodes::explain::{Explaining, MemoryUse};
use teseladb_rel_session::stat;
use teseladb_rel_txn::deadlock::Wait;
use teseladb_rel_txn::locks::Object;

use crate::core::Coming;
use crate::statements::Client;

fn check(c: &mut Client, cases: &[(&str, &str)]) {
    for (text, answer) in cases {
        assert_eq!(c.send(text), *answer, "{text}");
    }
}

#[test]
fn the_use_of_a_table_is_counted_when_its_transaction_ends() {
    let mut c = Client::new();
    c.send("create table t (a int primary key, b text)");
    c.send("insert into t values (1, 'x'), (2, 'y'), (3, 'z')");
    c.send("update t set b = 'w' where a = 1");
    c.send("begin");
    c.send("delete from t where a = 2");
    let own = "select pg_stat_get_xact_tuples_deleted('t'::regclass), pg_stat_get_tuples_deleted('t'::regclass)";
    let names = "pg_stat_get_xact_tuples_deleted|pg_stat_get_tuples_deleted\n";
    check(&mut c, &[(own, &format!("{names}1|0\n[SELECT 1]\n")), ("rollback", "[ROLLBACK]\n")]);
    let all = "select pg_stat_get_tuples_inserted(o) i, pg_stat_get_tuples_updated(o) u, \
               pg_stat_get_tuples_deleted(o) d, pg_stat_get_live_tuples(o) l from (select 't'::regclass::oid o) x";
    check(&mut c, &[(all, "i|u|d|l\n3|1|1|3\n[SELECT 1]\n")]);
    check(
        &mut c,
        &[
            (
                "select pg_stat_reset_single_table_counters('t'::regclass)",
                "pg_stat_reset_single_table_counters\n\n[SELECT 1]\n",
            ),
            (all, "i|u|d|l\n0|0|0|0\n[SELECT 1]\n"),
            ("select pg_stat_get_stat_reset_time('t'::regclass) is null n", "n\nf\n[SELECT 1]\n"),
        ],
    );
}

#[test]
fn what_was_read_lasts_as_long_as_the_setting_says() {
    let mut c = Client::new();
    let mut other = c.another();
    c.send("create table t (a int)");
    let count = "select pg_stat_get_tuples_inserted('t'::regclass) n";
    let with = |n: i32| format!("n\n{n}\n[SELECT 1]\n");
    for (how, then) in [("cache", 0), ("none", 1), ("snapshot", 1)] {
        c.send(&format!("set stats_fetch_consistency = {how}"));
        c.send("begin");
        let before = c.send(count);
        other.send("insert into t values (1)");
        let after = c.send(count);
        assert_eq!(after == before, how != "none", "{how} {then}");
        c.send("select pg_stat_clear_snapshot()");
        assert_ne!(c.send(count), before);
        c.send("commit");
    }
    assert_eq!(c.send(count), with(3));
}

#[test]
fn a_session_sees_what_the_others_do() {
    let mut c = Client::new();
    let mut other = c.another();
    other.send("set application_name = 'the other'");
    other.send("begin");
    check(
        &mut c,
        &[
            (
                "select state, query, wait_event, backend_type from pg_stat_get_activity(null) where application_name = 'the other'",
                "state|query|wait_event|backend_type\nidle in transaction|begin|ClientRead|client backend\n[SELECT 1]\n",
            ),
            (
                "select pid = pg_backend_pid() me, query from pg_stat_get_activity(pg_backend_pid())",
                "me|query\nt|select pid = pg_backend_pid() me, query from pg_stat_get_activity(pg_backend_pid())\n[SELECT 1]\n",
            ),
            ("select count(*) from pg_stat_get_backend_idset()", "count\n2\n[SELECT 1]\n"),
            ("select pg_stat_get_db_numbackends(5) n", "n\n2\n[SELECT 1]\n"),
            (
                "select pg_stat_get_backend_activity(12345) a",
                "a\n<backend information not available>\n[SELECT 1]\n",
            ),
            (
                "select * from pg_stat_get_backend_subxact(12345)",
                "subxact_count|subxact_overflowed\nnull|null\n[SELECT 1]\n",
            ),
        ],
    );
}

#[test]
fn who_waits_for_a_lock_says_its_kind() {
    let mut c = Client::new();
    let other = c.another().backend();
    let database = c.session.database;
    let seen = |c: &mut Client| {
        c.send(&format!("select wait_event_type, wait_event from pg_stat_get_activity({other})"))
    };
    let idle = seen(&mut c);
    for (object, name) in [
        (Object::Advisory { database, high: 0, low: 1, kind: 1 }, "advisory"),
        (Object::Relation { database, relation: Oid(1259) }, "relation"),
        (Object::Transaction { xid: 9 }, "transactionid"),
        (Object::Virtual { xid: (4, 2) }, "virtualxid"),
    ] {
        let wait = Wait { object, mode: 8, on: Vec::new(), since_ms: 0, dying: false, older: None };
        c.nodes.0[0].borrow_mut().waiting(other, Some(wait), 0);
        let row = format!("wait_event_type|wait_event\nLock|{name}\n[SELECT 1]\n");
        assert_eq!(seen(&mut c), row);
    }
    c.nodes.0[0].borrow_mut().waiting(other, None, 0);
    assert_eq!(seen(&mut c), idle);
}

#[test]
fn the_functions_of_the_server_answer_as_the_reference() {
    let mut c = Client::new();
    let missing = format!(
        "pg_cancel_backend\nWARNING: PID 12345 is not a {} backend process\nf\n[SELECT 1]\n",
        teseladb_names::rel::PRODUCT
    );
    check(
        &mut c,
        &[
            ("select pg_cancel_backend(12345)", &missing),
            (
                "select pg_terminate_backend(1, -1)",
                "pg_terminate_backend\nERROR: \"timeout\" must not be negative\n",
            ),
            (
                "select pg_current_logfile('x')",
                "pg_current_logfile\nERROR: log format \"x\" is not supported\n",
            ),
            ("select pg_current_logfile()", "pg_current_logfile\nnull\n[SELECT 1]\n"),
            (
                "select count(*) from pg_stat_get_progress_info('zap')",
                "count\nERROR: invalid command name: \"zap\"\n",
            ),
            (
                "select pg_stat_have_stats('zaphod', 0, 0)",
                "pg_stat_have_stats\nERROR: invalid statistics kind: \"zaphod\"\n",
            ),
            ("select pg_stat_have_stats('lock', 0, 0) h", "h\nt\n[SELECT 1]\n"),
            (
                "select pg_stat_reset_shared('x')",
                "pg_stat_reset_shared\nERROR: unrecognized reset target: \"x\"\n",
            ),
            ("select pg_stat_reset_slru('nosuch')", "pg_stat_reset_slru\n\n[SELECT 1]\n"),
            (
                "select pg_stat_reset_replication_slot('x')",
                "pg_stat_reset_replication_slot\nERROR: replication slot \"x\" does not exist\n",
            ),
            (
                "select pg_stat_reset_subscription_stats(0)",
                "pg_stat_reset_subscription_stats\nERROR: invalid subscription OID 0\n",
            ),
            ("select current_query() q", "q\nselect current_query() q\n[SELECT 1]\n"),
            ("select pg_sleep(0.01), pg_sleep('nan')", "pg_sleep|pg_sleep\n|\n[SELECT 1]\n"),
            ("select count(*) from pg_get_wait_events()", "count\n287\n[SELECT 1]\n"),
            ("select count(*) from pg_config()", "count\n23\n[SELECT 1]\n"),
            ("select count(*) from pg_stat_get_io()", "count\n79\n[SELECT 1]\n"),
            ("select count(*) from pg_stat_get_lock()", "count\n12\n[SELECT 1]\n"),
            ("select count(*) from pg_stat_get_slru()", "count\n8\n[SELECT 1]\n"),
            ("select wal_records > 0 r from pg_stat_get_wal()", "r\nf\n[SELECT 1]\n"),
            (
                "select archived_count, last_archived_wal from pg_stat_get_archiver()",
                "archived_count|last_archived_wal\n0|null\n[SELECT 1]\n",
            ),
        ],
    );
}

#[test]
fn the_node_tells_how_it_is() {
    let mut c = Client::new();
    // Who runs the session counts its memory.
    c.session.slot::<Explaining>().memory = |_| Ok(MemoryUse { used: 5, allocated: 7 });
    let own = format!("select pg_log_backend_memory_contexts({}) l", c.backend());
    let missing = format!(
        "l\nWARNING: PID 12345 is not a {} server process\nf\n[SELECT 1]\n",
        teseladb_names::rel::PRODUCT
    );
    check(
        &mut c,
        &[
            (
                "select pid, conninfo from pg_stat_get_wal_receiver()",
                "pid|conninfo\nnull|null\n[SELECT 1]\n",
            ),
            (
                "select replay_end_lsn, pause_state from pg_stat_get_recovery()",
                "replay_end_lsn|pause_state\nnull|null\n[SELECT 1]\n",
            ),
            ("select count(*) from pg_stat_wal_receiver", "count\n0\n[SELECT 1]\n"),
            ("select count(*) from pg_stat_recovery", "count\n0\n[SELECT 1]\n"),
            (
                "select timeline_id, next_multixact_id, oldest_xid_dbid, next_oid >= 16384 o, checkpoint_lsn >= redo_lsn l from pg_control_checkpoint()",
                "timeline_id|next_multixact_id|oldest_xid_dbid|o|l\n1|1|1|t|t\n[SELECT 1]\n",
            ),
            (
                "select a.system_identifier = b.system_identifier e from pg_control_system() a, pg_control_system() b",
                "e\nt\n[SELECT 1]\n",
            ),
            (
                "select pg_is_in_recovery() r, pg_current_wal_lsn() > '0/0' w",
                "r|w\nf|t\n[SELECT 1]\n",
            ),
            (&own, "l\nt\n[SELECT 1]\n"),
            ("select pg_log_backend_memory_contexts(12345) l", &missing),
        ],
    );
}

#[test]
fn a_connection_is_counted_in_its_database_with_how_it_ends() {
    let mut c = Client::new();
    let mut other = c.another();
    stat::connected(&mut other.session, 0);
    other.send("select 1");
    stat::disconnected(&mut other.session, true);
    let ends = "select pg_stat_get_db_sessions(5) s, pg_stat_get_db_sessions_abandoned(5) a, \
                pg_stat_get_db_sessions_fatal(5) f, pg_stat_get_db_xact_commit(5) > 0 c, \
                pg_stat_get_db_session_time(5) > 0 t";
    check(&mut c, &[(ends, "s|a|f|c|t\n1|1|0|t|t\n[SELECT 1]\n")]);
}

#[test]
fn what_the_sessions_do_reaches_the_metrics_of_their_node() {
    let mut c = Client::new();
    stat::meter::connected(&mut c.session, "shop");
    let commits =
        |n| format!("teseladb_sql_transactions_total{{database=\"shop\",outcome=\"commit\"}} {n}");
    // The one in which the session began.
    let began = c.nodes.metrics();
    assert!(began.lines().any(|l| l == commits(1)), "{began}");
    c.send("create table t (a int primary key)");
    c.send("insert into t values (1); insert into t values (2)");
    c.send("insert into t values (1)");
    c.send("begin");
    c.send("select 1");
    // What a transaction in course did is told when it ends.
    let metrics = |c: &Client| c.nodes.metrics();
    let line = |text: &str, l: &str| text.lines().any(|x| x == l);
    assert!(!metrics(&c).contains("command=\"SELECT\""));
    c.send("rollback");
    let text = metrics(&c);
    for l in [
        "teseladb_sql_connections{database=\"shop\",state=\"idle\"} 1",
        "teseladb_sql_statements_total{database=\"shop\",command=\"INSERT\"} 2",
        "teseladb_sql_statements_total{database=\"shop\",command=\"SELECT\"} 1",
        "teseladb_sql_statement_seconds_count{database=\"shop\"} 6",
        "teseladb_sql_errors_total{database=\"shop\",class=\"23\"} 1",
        &commits(3),
        "teseladb_sql_transactions_total{database=\"shop\",outcome=\"rollback\"} 2",
        "teseladb_sql_retries_total{reason=\"serialization\"} 0",
    ] {
        assert!(line(&text, l), "{l} in\n{text}");
    }
}

#[test]
fn a_session_waits_for_a_place_of_the_log() {
    let mut c = Client::new();
    let own = c.send("select pg_current_wal_lsn() + 1000 a").lines().nth(1).map(str::to_owned);
    let own = format!("wait for lsn '{}' with (mode 'primary_flush')", own.expect("a place"));
    let far = c.send("select pg_current_wal_lsn() + 1000000000000 a");
    let far = far.lines().nth(1).expect("a place").to_owned();
    let options = |more: &str| format!("wait for lsn '0/1' with ({more})");
    let far = |more: &str| {
        format!("wait for lsn '{far}' with (timeout '10ms', mode 'primary_flush'{more})")
    };
    for (text, answer) in [
        (options("mode 'primary_flush'"), "status\nsuccess\n[WAIT]\n"),
        (own, "status\nsuccess\n[WAIT]\n"),
        ("wait for lsn '0/1'".to_owned(), "ERROR: recovery is not in progress\n"),
        (options("no_throw"), "status\nnot in recovery\n[WAIT]\n"),
        (options("mode 'zap'"), "ERROR: unrecognized value for WAIT option \"mode\": \"zap\"\n"),
        (options("no_throw, no_throw"), "ERROR: conflicting or redundant options\n"),
        (options("timeout -1"), "ERROR: timeout cannot be negative\n"),
        (options("timeout '1 zap'"), "ERROR: invalid timeout value: \"1 zap\"\n"),
        (options("zap"), "ERROR: option \"zap\" not recognized\n"),
        ("wait for lsn 'zap'".to_owned(), "ERROR: invalid input syntax for type pg_lsn: \"zap\"\n"),
        (far(", no_throw"), "status\ntimeout\n[WAIT]\n"),
        ("begin isolation level repeatable read".to_owned(), "[BEGIN]\n"),
        (options("mode 'primary_flush'"), "status\nsuccess\n[WAIT]\n"),
        ("select 1 a".to_owned(), "a\n1\n[SELECT 1]\n"),
        (
            options("mode 'primary_flush'"),
            "ERROR: WAIT cannot be executed while the current transaction holds a snapshot (This transaction runs at an isolation level higher than READ COMMITTED, so it holds a snapshot from its first query until it ends.)\n",
        ),
        ("rollback".to_owned(), "[ROLLBACK]\n"),
    ] {
        assert_eq!(c.send(&text), answer, "{text}");
    }
    let over = c.send(&far(""));
    assert!(over.starts_with("ERROR: timed out while waiting for target LSN "), "{over}");
    assert!(over.contains(" to be flushed; current primary_flush LSN "), "{over}");
}

/// The functions that read the values can change nothing of the table below, and what they drop is told. The commands and
/// the errors are those of `stats_import` of the reference.
#[test]
fn what_reads_the_statistics_cannot_change_their_table() {
    let mut c = Client::new();
    let mut run = |text: &str, wanted: &str| {
        let said = c.send(text);
        assert!(said.contains(wanted), "{text}: {said}");
    };
    let in_use = "because it is being used by active queries in this session";
    let cases = [
        ("alter table t alter id type int4range using int4range(1, 2)", in_use, in_use),
        (
            "drop domain d cascade",
            "could not restore statistics for column \"id\": it was dropped during the import",
            "",
        ),
        (
            "drop statistics e",
            "",
            "could not restore extended statistics object \"public.e\": it was dropped during the import",
        ),
    ];
    for (inside, of_column, of_expression) in cases {
        run("create table t (id uuid)", "CREATE TABLE");
        let body = format!("$$ begin {inside}; return true; end $$");
        run(
            &format!("create function f(uuid) returns boolean language plpgsql as {body}"),
            "CREATE",
        );
        run("create domain d as uuid check (f(value))", "CREATE");
        run("alter table t alter id type d", "ALTER");
        run("create statistics e on (coalesce(id, id)) from t", "CREATE");
        let wanted = [
            ("select pg_restore_attribute_stats('schemaname', 'public', 'relname', 't', 'attname', 'id', 'inherited', false,
              'null_frac', 0.5::real, 'most_common_vals', '{00000000-0000-0000-0000-000000000000}'::text,
              'most_common_freqs', '{1}'::real[])", of_column),
            ("select pg_restore_extended_stats('schemaname', 'public', 'relname', 't', 'statistics_schemaname', 'public',
              'statistics_name', 'e', 'inherited', false, 'exprs',
              '[{\"most_common_vals\": \"{00000000-0000-0000-0000-000000000000}\", \"most_common_freqs\": \"{1}\"}]'::jsonb)",
             of_expression),
        ];
        for (text, error) in wanted.iter().filter(|w| !w.1.is_empty()) {
            run(text, error);
            run("select 'has ' || (select count(*) from pg_statistic where starelid = 't'::regclass)
                 + (select count(*) from pg_statistic_ext_data)", "has 0");
        }
        // The table is not open any more.
        run("alter table t add n int", "ALTER");
        run("drop table t", "DROP");
        run("drop domain d cascade", "DROP");
        run("drop function f", "DROP");
    }
}

// The cases of stats_rewrite.sql of the reference.
#[test]
fn a_table_that_is_written_again_has_the_same_rows() {
    let mut c = Client::new();
    c.session.guc.set("max_prepared_transactions", "2");
    let one = ["alter table t alter column a type bigint"];
    let some = ["insert into t values (1)", "insert into t values (2)", one[0]];
    let abort = [&some[..], &["insert into t values (3)"]].concat();
    let multi = [
        &abort[..],
        &["insert into t values (4)", "alter table t alter column a type int"],
        &["insert into t values (5)"],
    ]
    .concat();
    let parts = [
        &["savepoint a"],
        &some[..],
        &["savepoint b", "insert into t values (3)", "alter table t alter column a type int"],
        &["savepoint c", "insert into t values (4)", "insert into t values (5)"],
        &["rollback to savepoint b"],
    ]
    .concat();
    for (does, end, answer) in [
        (&one[..], "commit", "1|1|0"),
        (&some, "commit", "3|3|0"),
        (&multi, "commit", "6|6|0"),
        (&one, "rollback", "1|1|0"),
        (&abort, "rollback", "4|1|3"),
        (&parts, "commit", "6|3|3"),
        (&one, "commit prepared 'x'", "1|1|0"),
        (&some, "commit prepared 'x'", "3|3|0"),
        (&multi, "commit prepared 'x'", "6|6|0"),
        (&one, "rollback prepared 'x'", "1|1|0"),
        (&abort, "rollback prepared 'x'", "4|1|3"),
        (&parts, "commit prepared 'x'", "6|3|3"),
    ] {
        c.send("create table t (a int) with (autovacuum_enabled = false)");
        c.send("insert into t values (1)");
        c.send("begin");
        for text in does {
            let answer = c.send(text);
            assert!(!answer.contains("ERROR"), "{text}: {answer}");
        }
        if end.contains("prepared") {
            assert_eq!(c.send("prepare transaction 'x'"), "[PREPARE TRANSACTION]\n");
        }
        let ended = c.send(end);
        assert!(!ended.contains("ERROR"), "{end}: {ended}");
        let look = "select pg_stat_get_tuples_inserted(o) i, pg_stat_get_live_tuples(o) l, \
                    pg_stat_get_dead_tuples(o) d from (select 't'::regclass::oid o) x";
        check(&mut c, &[(look, &format!("i|l|d\n{answer}\n[SELECT 1]\n"))]);
        c.send("drop table t");
    }
    // Its old rows are read once.
    c.send("create table t (a int) with (autovacuum_enabled = false)");
    c.send("insert into t values (1), (2)");
    c.send(one[0]);
    let look = "select pg_stat_get_numscans(o) s, pg_stat_get_tuples_returned(o) r, \
                pg_stat_get_tuples_inserted(o) i from (select 't'::regclass::oid o) x";
    check(&mut c, &[(look, "s|r|i\n1|2|2\n[SELECT 1]\n")]);
}

/// There are no workers to have here, so only what is asked for is counted.
#[test]
fn a_database_counts_the_workers_its_statements_ask_for() {
    let mut c = Client::new();
    c.send("create table t (a int); insert into t select generate_series(1, 100)");
    let read = "select parallel_workers_to_launch, parallel_workers_launched from pg_stat_database where datname = current_database()";
    let is = |wanted: u32| {
        format!("parallel_workers_to_launch|parallel_workers_launched\n{wanted}|0\n[SELECT 1]\n")
    };
    assert_eq!(c.send(read), is(0));
    c.send("set debug_parallel_query = on; set max_parallel_workers_per_gather = 2");
    c.send("set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0");
    let ask = "select count(*) from t";
    let plan = c.send(&format!("explain (costs off) {ask}"));
    assert!(plan.contains("Workers Planned: 2"), "{plan}");
    assert_eq!(c.send(ask), "count\n100\n[SELECT 1]\n");
    c.send("reset debug_parallel_query; set max_parallel_workers_per_gather = 0");
    c.send("select pg_stat_force_next_flush()");
    assert_eq!(c.send(read), is(2));
}

// The expected output of stats.sql of the reference.
#[test]
fn a_checkpoint_says_what_is_wrong_with_it_and_is_counted() {
    let mut c = Client::new();
    let wrong = c.send("checkpoint (wrong)");
    assert!(wrong.contains("unrecognized CHECKPOINT option \"wrong\""), "{wrong}");
    let wrong = c.send("checkpoint (mode wrong)");
    let text = "unrecognized value for CHECKPOINT option \"mode\": \"wrong\"";
    assert!(wrong.contains(text), "{wrong}");
    for good in ["checkpoint", "checkpoint (mode fast, flush_unlogged false)"] {
        assert_eq!(c.send(good), "[CHECKPOINT]\n");
    }
    let count = "select num_requested, num_done from pg_stat_checkpointer";
    assert_eq!(c.send(count), "num_requested|num_done\n2|2\n[SELECT 1]\n");
    c.send("create role other; set role other");
    let denied = c.send("checkpoint");
    assert!(denied.contains("permission denied to execute CHECKPOINT command"), "{denied}");
    c.send("reset role; grant pg_checkpoint to other; set role other");
    assert_eq!(c.send("checkpoint"), "[CHECKPOINT]\n");
}

#[test]
fn what_is_dropped_leaves_nothing_counted() {
    let mut c = Client::new();
    c.send("set track_functions = 'all'; create table t (a int); create sequence q");
    c.send("create function f() returns int language plpgsql as 'begin return 1; end'");
    c.send("create index i on t (a)");
    let number = |c: &mut Client, of: &str| {
        let answer = c.send(&format!("select {of}::oid::int n"));
        answer.lines().nth(1).unwrap_or_default().to_owned()
    };
    let calls = |n: &str| format!("n\n{n}\n[SELECT 1]\n");
    let f = number(&mut c, "'f'::regproc");
    let of_f = format!("select pg_stat_get_function_calls({f}) n");
    c.send("begin; select f()");
    assert_eq!(c.send(&of_f), calls("0"), "it was called and not told");
    c.send("commit");
    assert_eq!(c.send(&of_f), calls("1"));
    c.send("begin; drop function f(); rollback");
    assert_eq!(c.send(&of_f), calls("1"));
    c.send("begin; savepoint a; drop function f(); commit");
    assert_eq!(c.send(&of_f), calls("null"));

    let t = number(&mut c, "'t'::regclass");
    c.send("begin; insert into t values (1); drop table t");
    let rows = c.send(&format!("select pg_stat_get_xact_tuples_inserted({t}) n"));
    assert_eq!(rows, calls("0"));
    c.send("rollback; set enable_seqscan = off");

    let have = |c: &mut Client, of: &str| {
        c.send(&format!("select pg_stat_have_stats('relation', 5, {of}) n"))
    };
    c.send("begin; create index j on t (a)");
    let j = number(&mut c, "'j'::regclass");
    c.send("drop index i; select a from t where a = 3");
    assert_eq!(have(&mut c, &j), calls("t"));
    c.send("rollback");
    assert_eq!(have(&mut c, &j), calls("f"));

    let q = number(&mut c, "'q'::regclass");
    c.send(&format!("select pg_stat_reset_single_table_counters({q})"));
    let at = "select stats_reset is not null n from pg_statio_all_sequences where relname = 'q'";
    assert_eq!(c.send(at), calls("t"));
}

#[test]
fn what_was_read_is_forgotten_when_it_lasts_otherwise() {
    let mut c = Client::new();
    let there = "select pg_stat_get_snapshot_timestamp() is not null n";
    c.send("begin; set local stats_fetch_consistency = snapshot");
    c.send("select pg_stat_get_function_calls(0)");
    assert_eq!(c.send(there), "n\nt\n[SELECT 1]\n");
    c.send("set local stats_fetch_consistency = none");
    assert_eq!(c.send(there), "n\nf\n[SELECT 1]\n");
    let wrong = c.send("rollback; select pg_stat_have_stats('recovery_prefetch', 0, 0)");
    assert!(wrong.contains("invalid statistics kind: \"recovery_prefetch\""), "{wrong}");
    c.send("select pg_stat_reset_shared('recovery_prefetch')");
    let at = "select stats_reset is not null n from pg_stat_recovery_prefetch";
    assert_eq!(c.send(at), "n\nt\n[SELECT 1]\n");
}

#[test]
fn a_session_that_sleeps_says_it() {
    let mut c = Client::new();
    let (mut other, pid) = (c.another(), c.backend());
    let look = format!(
        "select state, wait_event_type t, wait_event e from pg_stat_activity where pid = {pid}"
    );
    let asked = look.clone();
    let sees =
        move || assert_eq!(other.send(&asked), "state|t|e\nactive|Timeout|PgSleep\n[SELECT 1]\n");
    c.port.coming.borrow_mut().push_back((0, Coming::Run(Box::new(sees))));
    c.send("select pg_sleep(0.2)");
    assert!(c.port.coming.borrow().is_empty(), "somebody looked while it slept");
    assert_eq!(c.send(&look), "state|t|e\nactive|null|null\n[SELECT 1]\n");
}
