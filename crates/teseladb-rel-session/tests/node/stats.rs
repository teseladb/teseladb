//! What the sessions count and tell of themselves, as SQL gives it. The answers are those of the reference.

use teseladb_rel_nodes::explain::{Explaining, MemoryUse};
use teseladb_rel_session::stat;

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
