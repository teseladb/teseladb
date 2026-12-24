use teseladb_rel_core::Datum;

use crate::node::{Pause, Recovery};
use crate::testing::{TIME, ask, become_plain, kit};

const NOT_RECOVERING: &str = "55000: recovery is not in progress\n\
     HINT: Recovery control functions can only be executed during recovery.";
const RECOVERING: &str = "55000: recovery is in progress\n\
     HINT: WAL control functions cannot be executed during recovery.";

fn lsn(at: u64) -> Datum {
    Datum::Int8(at as i64)
}

#[test]
fn the_positions_are_those_of_the_node() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    assert_eq!(ask(s, "pg_current_wal_lsn", &[]), "1/02345678");
    assert_eq!(ask(s, "pg_current_wal_insert_lsn", &[]), "1/02345700");
    assert_eq!(ask(s, "pg_current_wal_flush_lsn", &[]), "1/02345600");
    assert_eq!(ask(s, "pg_walfile_name", &[lsn(0x1_0234_5678)]), "000000010000000100000002");
    let offset = |s: &mut _, at| ask(s, "pg_walfile_name_offset", &[lsn(at)]);
    assert_eq!(offset(s, 0x1_0234_5678), "000000010000000100000002|3430008");
    assert_eq!(offset(s, 0), "000000010000000000000000|0");
    let split = |s: &mut _, name: &str| ask(s, "pg_split_walfile_name", &[name.into()]);
    assert_eq!(split(s, "0000000100000001000000fF"), "511|1");
    assert_eq!(split(s, "invalid"), "22023: invalid WAL file name \"invalid\"");
    assert_eq!(
        split(s, "ñ00000010000000100000fF"),
        "22023: invalid WAL file name \"ñ00000010000000100000fF\""
    );
    assert_eq!(ask(s, "pg_wal_lsn_diff", &[lsn(0x10), lsn(1 << 32)]), "-4294967280");
}

#[test]
fn without_a_recovery_there_is_nothing_to_control() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    assert_eq!(ask(s, "pg_is_in_recovery", &[]), "f");
    for source in [
        "pg_last_wal_receive_lsn",
        "pg_last_wal_replay_lsn",
        "pg_last_xact_replay_timestamp",
        "pg_stat_get_recovery",
    ] {
        assert_eq!(ask(s, source, &[]), "", "{source}");
    }
    for source in [
        "pg_wal_replay_pause",
        "pg_wal_replay_resume",
        "pg_is_wal_replay_paused",
        "pg_get_wal_replay_pause_state",
    ] {
        assert_eq!(ask(s, source, &[]), NOT_RECOVERING, "{source}");
    }
    assert_eq!(ask(s, "pg_promote", &[true.into(), Datum::Int4(0)]), NOT_RECOVERING);
}

#[test]
fn a_recovery_is_paused_and_ended() {
    let (mut kit, node) = kit();
    let s = &mut kit.session;
    let recovery = Recovery {
        replayed_read: 0x10,
        replayed_end: 0x20,
        replayed_timeline: 1,
        replay_end: 0x30,
        replay_timeline: 1,
        last_transaction: TIME,
        ..Recovery::default()
    };
    node.recovery.set(Some(recovery));
    assert_eq!(ask(s, "pg_is_in_recovery", &[]), "t");
    assert_eq!(ask(s, "pg_last_wal_replay_lsn", &[]), "0/00000020");
    assert_eq!(ask(s, "pg_last_wal_receive_lsn", &[]), "0/00000021");
    assert_eq!(ask(s, "pg_current_wal_lsn", &[]), RECOVERING);
    assert_eq!(ask(s, "pg_switch_wal", &[]), RECOVERING);
    assert_eq!(
        ask(s, "pg_walfile_name", &[lsn(1)]),
        "55000: recovery is in progress\nHINT: pg_walfile_name() cannot be executed during recovery."
    );
    assert_eq!(ask(s, "pg_get_wal_replay_pause_state", &[]), "not paused");
    ask(s, "pg_wal_replay_pause", &[]);
    assert_eq!(ask(s, "pg_get_wal_replay_pause_state", &[]), "pause requested");
    assert_eq!(ask(s, "pg_is_wal_replay_paused", &[]), "t");
    node.recovery.set(Some(Recovery { pause: Pause::Paused, ..recovery }));
    assert_eq!(ask(s, "pg_get_wal_replay_pause_state", &[]), "paused");
    assert_eq!(
        ask(s, "pg_stat_get_recovery", &[]),
        "f|0/00000010|0/00000020|1|0/00000030|1|2025-12-31 00:00:00+00||paused"
    );
    ask(s, "pg_wal_replay_resume", &[]);
    assert_eq!(ask(s, "pg_is_wal_replay_paused", &[]), "f");

    let promote =
        |s: &mut _, wait: bool, seconds| ask(s, "pg_promote", &[wait.into(), Datum::Int4(seconds)]);
    assert_eq!(promote(s, true, 0), "22003: \"wait_seconds\" must not be negative or zero");
    assert_eq!(promote(s, false, 60), "t");
    node.promotes.set(false);
    assert_eq!(promote(s, true, 1), "f");
    assert_eq!(*node.asked.borrow(), ["promote None", "promote Some(1)"]);
    let notice = kit.notices.borrow_mut().pop().unwrap();
    assert_eq!(notice.message, "server did not promote within 1 second");
    node.recovery.set(Some(Recovery { promoted: true, ..recovery }));
    assert_eq!(
        ask(s, "pg_wal_replay_pause", &[]),
        "55000: standby promotion is ongoing\n\
         HINT: pg_wal_replay_pause() cannot be executed after promotion is triggered."
    );
    become_plain(s);
    assert_eq!(ask(s, "pg_stat_get_recovery", &[]), "");
}

#[test]
fn a_session_has_one_backup() {
    let (mut kit, node) = kit();
    let s = &mut kit.session;
    let start = |s: &mut _, label: &str| ask(s, "pg_backup_start", &[label.into(), true.into()]);
    let stop = |s: &mut _| ask(s, "pg_backup_stop", &[true.into()]);
    let none = "55000: backup is not in progress\nHINT: Did you call pg_backup_start()?";
    assert_eq!(stop(s), none);
    assert_eq!(start(s, &"x".repeat(1025)), "22023: backup label too long (max 1024 bytes)");
    assert_eq!(start(s, "one"), "1/02000000");
    assert_eq!(start(s, "two"), "55000: a backup is already in progress in this session");
    assert_eq!(stop(s), "1/02345600|LABEL|");
    assert_eq!(stop(s), none);
    assert_eq!(*node.asked.borrow(), ["backup one true"]);
}

#[test]
fn a_restore_point_needs_its_log() {
    let (mut kit, node) = kit();
    let s = &mut kit.session;
    let point = |s: &mut _, name: &str| ask(s, "pg_create_restore_point", &[name.into()]);
    let long = "22023: value too long for restore point (maximum 63 characters)";
    assert_eq!(point(s, &"x".repeat(64)), long);
    assert_eq!(point(s, "here"), "1/02345700");
    assert_eq!(*node.asked.borrow(), ["restore point here"]);
    assert_eq!(
        ask(s, "pg_switch_wal", &[]),
        "0A000: switching to another file of the log is not supported by this server"
    );
    s.guc.set("wal_level", "minimal");
    let hint = "HINT: \"wal_level\" must be set to \"replica\" or \"logical\" at server start.";
    let what = "55000: WAL level not sufficient for creating a restore point";
    assert_eq!(point(s, "here"), format!("{what}\n{hint}"));
    assert_eq!(
        ask(s, "pg_backup_start", &["b".into(), false.into()]),
        format!("55000: WAL level not sufficient for making an online backup\n{hint}")
    );
    assert_eq!(
        ask(s, "pg_log_standby_snapshot", &[]),
        "55000: pg_log_standby_snapshot() can only be used if \"wal_level\" >= \"replica\""
    );
}

#[test]
fn a_session_without_a_node_says_so() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    s.slot::<crate::Administration>().0 = None;
    let said = ask(s, "pg_current_wal_lsn", &[]);
    assert_eq!(said, "0A000: this session does not run in a node");
}
