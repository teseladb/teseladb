//! The variables of a session in memory. The values and the messages are those a server of the reference gives.

use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};

use super::*;
use crate::testing::{Client, client};

pub(super) fn yes(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Bool(true)))
}

fn no(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Bool(false)))
}

/// A client whose role has every right.
pub(super) fn granted() -> Client {
    client(&[("pg_has_role_id_id", yes), ("has_parameter_privilege_id_name", yes)])
}

fn set(s: &mut Session, name: &str, value: &str) -> SqlResult<()> {
    set_from_client(s, name, Some(value), false)
}

pub(super) fn shown(s: &mut Session, name: &str) -> String {
    by_name(s, name).map_or_else(|e| e.message, |(_, value)| value)
}

pub(super) fn told(result: SqlResult<()>) -> (String, String, Option<String>) {
    let SqlError { code, message, fields, .. } = result.expect_err("it has to fail");
    (code.as_str().to_owned(), message, fields.detail)
}

fn begin(s: &mut Session) {
    s.txn().begin(s, Isolation::default(), false, false).expect("begin");
}

#[test]
fn a_change_goes_back_with_its_transaction() {
    let mut c = granted();
    let s = &mut c.kit.session;
    begin(s);
    set(s, "work_mem", "1MB").unwrap();
    s.txn().rollback(s).unwrap();
    assert_eq!(shown(s, "work_mem"), "4MB");
    begin(s);
    set(s, "work_mem", "2MB").unwrap();
    set_from_client(s, "work_mem", Some("3MB"), true).unwrap();
    assert_eq!(shown(s, "work_mem"), "3MB");
    s.txn().commit(s).unwrap();
    assert_eq!((shown(s, "work_mem"), s.guc.int("work_mem", 0)), ("2MB".to_owned(), 2048));
}

#[test]
fn a_change_goes_back_with_its_savepoint() {
    let mut c = granted();
    let s = &mut c.kit.session;
    begin(s);
    set(s, "work_mem", "1MB").unwrap();
    s.txn().sub_begin(s).unwrap();
    set(s, "work_mem", "2MB").unwrap();
    s.txn().sub_abort(s).unwrap();
    assert_eq!(shown(s, "work_mem"), "1MB");
    s.txn().sub_begin(s).unwrap();
    set_from_client(s, "work_mem", Some("5MB"), true).unwrap();
    s.txn().sub_commit(s).unwrap();
    assert_eq!(shown(s, "work_mem"), "5MB");
    s.txn().commit(s).unwrap();
    assert_eq!(shown(s, "work_mem"), "1MB");
}

#[test]
fn the_values_that_are_worked_out_are_those_of_the_reference() {
    let mut c = granted();
    let s = &mut c.kit.session;
    let cases = [
        ("datestyle", "sql, dmy", "SQL, DMY"),
        ("datestyle", "german", "German, DMY"),
        ("datestyle", "default", "ISO, MDY"),
        ("timezone", "europe/madrid", "Europe/Madrid"),
        ("timezone", "3.5", "<+03:30>-03:30"),
        ("timezone", "foo-3", "FOO-3"),
        ("timezone", "+02:00", "+02:00"),
        ("timezone", "a b-3", "A B-3"),
        ("timezone", "foo-3x", "FOO-3X"),
        ("timezone", "<>3", "<>3"),
        ("timezone", "foo-3bar,j60/2,300", "FOO-3BAR,J60/2,300"),
        ("timezone", ":europe/madrid", "Europe/Madrid"),
        ("timezone", "+2:5", "+2:5"),
        ("timezone", "a_b-3", "A_B-3"),
        ("timezone", "F-3", "F-3"),
        ("timezone", "foo:3", "FOO:3"),
        ("timezone", "+02:00EDT", "+02:00EDT"),
        ("timezone", "FOO167", "FOO167"),
        ("timezone", "est5edt,99,300", "EST5EDT,99,300"),
        ("timezone", "FOO-3 ", "FOO-3 "),
        ("client_encoding", "latin1", "LATIN1"),
        ("log_min_messages", "autovacuum:debug1, warning", "warning, autovacuum:debug1"),
        (
            "log_min_messages",
            "walsender:debug3, backend:error, FATAL, archiver:debug2",
            "fatal, archiver:debug2, backend:error, walsender:debug3",
        ),
        ("client_encoding", "unicode", "UTF8"),
        ("application_name", "a\t\u{f1}", "a\\x09\\xc3\\xb1"),
        ("a.b", "1", "1"),
    ];
    for (name, given, value) in cases {
        set(s, name, given).unwrap_or_else(|e| panic!("{name} = {given}: {}", e.message));
        assert_eq!(shown(s, name), value, "{name} = {given}");
    }
}

#[test]
fn a_change_that_is_refused_says_so_as_the_reference() {
    let mut c = granted();
    let s = &mut c.kit.session;
    let invalid =
        |name: &str, given: &str| format!("invalid value for parameter \"{name}\": \"{given}\"");
    let leap = format!("{} does not support leap seconds.", teseladb_names::rel::PRODUCT);
    let cases = [
        (
            "datestyle",
            "iso, sql",
            "22023",
            invalid("DateStyle", "iso, sql"),
            Some("Conflicting \"DateStyle\" specifications."),
        ),
        (
            "datestyle",
            "x",
            "22023",
            invalid("DateStyle", "x"),
            Some("Unrecognized key word: \"x\"."),
        ),
        ("timezone", "Nowhere", "22023", invalid("TimeZone", "Nowhere"), None),
        ("timezone", ":foo-3", "22023", invalid("TimeZone", ":foo-3"), None),
        ("timezone", "foo-3:70", "22023", invalid("TimeZone", "foo-3:70"), None),
        (
            "timezone",
            "+02:00:30",
            "22023",
            "time zone \"+02:00:30\" appears to use leap seconds".to_owned(),
            Some(&leap),
        ),
        (
            "timezone",
            "200",
            "22023",
            invalid("TimeZone", "200"),
            Some("UTC timezone offset is out of range."),
        ),
        (
            "search_path",
            "a,,b",
            "22023",
            invalid("search_path", "a,,b"),
            Some("List syntax is invalid."),
        ),
        ("role", "nobody", "22023", "role \"nobody\" does not exist".to_owned(), None),
        (
            "standard_conforming_strings",
            "off",
            "0A000",
            "non-standard string literals are not supported".to_owned(),
            None,
        ),
        (
            "log_min_messages",
            "warning, error",
            "22023",
            invalid("log_min_messages", "warning, error"),
            Some("Redundant specification of default log level."),
        ),
        (
            "output_plugin_libraries",
            "pgoutput,",
            "22023",
            invalid("output_plugin_libraries", "pgoutput,"),
            Some("List syntax is invalid."),
        ),
        (
            "nothing",
            "1",
            "42704",
            "unrecognized configuration parameter \"nothing\"".to_owned(),
            None,
        ),
        (
            "shared_buffers",
            "1",
            "55P02",
            "parameter \"shared_buffers\" cannot be changed without restarting the server"
                .to_owned(),
            None,
        ),
        ("block_size", "1", "55P02", "parameter \"block_size\" cannot be changed".to_owned(), None),
        (
            "archive_command",
            "x",
            "55P02",
            "parameter \"archive_command\" cannot be changed now".to_owned(),
            None,
        ),
        (
            "log_connections",
            "all",
            "55P02",
            "parameter \"log_connections\" cannot be set after connection start".to_owned(),
            None,
        ),
    ];
    for (name, given, code, message, detail) in cases {
        let expected = (code.to_owned(), message, detail.map(str::to_owned));
        assert_eq!(told(set(s, name, given)), expected, "{name} = {given}");
    }
    assert_eq!(
        told(set_from_client(s, "seed", None, false)).1,
        "parameter \"seed\" cannot be reset"
    );
}

#[test]
fn a_variable_of_superusers_needs_a_grant() {
    let mut c = client(&[("has_parameter_privilege_id_name", no)]);
    let s = &mut c.kit.session;
    let change = Change {
        name: "log_statement",
        value: Some("all"),
        context: Context::Userset,
        source: Source::Session,
        action: Action::Set,
    };
    let refused = super::set(s, change, true).map(|_| ());
    let message = "permission denied to set parameter \"log_statement\"".to_owned();
    assert_eq!(told(refused), ("42501".to_owned(), message, None));
}

#[test]
fn the_modes_do_not_change_once_the_transaction_has_read() {
    let mut c = granted();
    let s = &mut c.kit.session;
    begin(s);
    s.txn().statement_snapshot(s).unwrap();
    let late = told(set(s, "transaction_isolation", "serializable"));
    let message = "SET TRANSACTION ISOLATION LEVEL must be called before any query".to_owned();
    assert_eq!(late, ("25001".to_owned(), message, None));
    s.txn().rollback(s).unwrap();
    begin(s);
    s.txn().sub_begin(s).unwrap();
    let inside = told(set(s, "transaction_deferrable", "on"));
    let message =
        "SET TRANSACTION [NOT] DEFERRABLE cannot be called within a subtransaction".to_owned();
    assert_eq!(inside, ("25001".to_owned(), message, None));
}

#[test]
fn the_modes_shown_are_those_of_the_transaction() {
    let mut c = granted();
    let s = &mut c.kit.session;
    let modes = |s: &mut Session| {
        ["transaction_isolation", "transaction_read_only", "transaction_deferrable"]
            .map(|name| shown(s, name))
    };
    s.txn().begin(s, Isolation::Serializable, true, true).unwrap();
    assert_eq!(modes(s), ["serializable", "on", "on"]);
    set(s, "transaction_deferrable", "off").unwrap();
    assert_eq!(modes(s), ["serializable", "on", "off"]);
    s.txn().rollback(s).unwrap();
    begin(s);
    assert_eq!(modes(s), ["read committed", "off", "off"]);
}

#[test]
fn the_client_is_told_only_of_what_it_does_not_know() {
    let mut c = granted();
    set(&mut c.kit.session, "application_name", "one").unwrap();
    set(&mut c.kit.session, "work_mem", "1MB").unwrap();
    report_changes(&mut c.kit.session).unwrap();
    crate::channel::of(&mut c.kit.session).unwrap().flush(&mut c.kit.session).unwrap();
    assert_eq!(&*c.port.sent.take(), b"S\0\0\0\x19application_name\0one\0");
    set(&mut c.kit.session, "application_name", "one").unwrap();
    report_changes(&mut c.kit.session).unwrap();
    crate::channel::of(&mut c.kit.session).unwrap().flush(&mut c.kit.session).unwrap();
    assert!(c.port.sent.take().is_empty());
}

#[test]
fn everything_goes_back_with_reset_all() {
    let mut c = granted();
    let s = &mut c.kit.session;
    set(s, "work_mem", "1MB").unwrap();
    set(s, "enable_sort", "off").unwrap();
    reset_all(s).unwrap();
    assert_eq!(
        (shown(s, "work_mem"), shown(s, "enable_sort")),
        ("4MB".to_owned(), "on".to_owned())
    );
}

#[test]
fn the_variables_that_change_the_plans_are_shown_in_the_order_they_changed() {
    let mut c = granted();
    let s = &mut c.kit.session;
    let mut check = |changes: &[(&str, Option<&str>)], all: &[(&str, &str)]| {
        for (name, value) in changes {
            set_from_client(s, name, *value, false).unwrap();
        }
        let all = all.iter().map(|(n, v)| ((*n).to_owned(), Some((*v).to_owned())));
        assert_eq!(show_of_plans(s).unwrap(), all.collect::<Vec<_>>());
    };
    let first = [
        ("work_mem", Some("8MB")),
        ("enable_seqscan", Some("off")),
        ("random_page_cost", Some("2")),
        ("datestyle", Some("german")),
    ];
    let of_seqscan = ("enable_seqscan", "off");
    let of_page = ("random_page_cost", "2");
    check(&first, &[("work_mem", "8MB"), of_seqscan, of_page]);
    // One that was given stays in its place, and is not shown while it is as it was.
    check(&[("work_mem", Some("4MB"))], &[of_seqscan, of_page]);
    check(&[("work_mem", Some("9MB"))], &[("work_mem", "9MB"), of_seqscan, of_page]);
    check(&[("work_mem", None)], &[of_seqscan, of_page]);
    check(&[("work_mem", Some("9MB"))], &[of_seqscan, of_page, ("work_mem", "9MB")]);
}

#[test]
fn a_rule_of_a_zone_that_is_not_whole_is_refused() {
    let mut c = granted();
    let s = &mut c.kit.session;
    for given in [
        "+02:60",
        "+168:00",
        "FOO168",
        "+02:00:",
        "+",
        "-",
        "",
        "F1-3",
        "EST5,M3.5.0",
        "EST5EDT,M3.2.0",
        "EST5EDT,J400,J3",
        "EST5EDT;M3.2.0;M11.1.0",
    ] {
        let (_, text, _) = told(set(s, "timezone", given));
        assert_eq!(text, format!("invalid value for parameter \"TimeZone\": \"{given}\""));
    }
}
