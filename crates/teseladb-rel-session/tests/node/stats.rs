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
