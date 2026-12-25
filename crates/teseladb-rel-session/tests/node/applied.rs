//! What a subscription applies in tables that are not as those of its publisher, what it skips and the sequences it copies. The
//! cases are those of the tests of the subscriptions of the reference.

use teseladb_rel_session::logical::apply::launcher::Launcher;
use teseladb_rel_session::logical::workers::Work;

use crate::applying::{asked, following, joined, look, work, worker};
use crate::sender::check;
use crate::statements::Client;
use crate::subscription::both;

/// Applies what there is, and gives what was left in the log after the start of the worker.
fn apply(here: &mut Client) -> Vec<String> {
    let jobs = look(here, &mut Launcher::default());
    let said = work(worker(here, &jobs[0]), &jobs[0]);
    said[1..].to_vec()
}

const ENDED: &str = "data stream from publisher has ended";

#[test]
fn who_leaves_the_workers_to_another_looks_again_in_a_while_or_when_it_is_told() {
    let (_there, mut here) = following("");
    let mut launcher = Launcher::default();
    assert!(launcher.is_due(&mut here.session).unwrap());
    launcher.yields(&mut here.session).unwrap();
    assert!(!launcher.is_due(&mut here.session).unwrap());
    here.send("alter subscription s disable");
    here.send("alter subscription s enable");
    assert!(launcher.is_due(&mut here.session).unwrap());
    launcher.yields(&mut here.session).unwrap();
    assert!(!launcher.is_due(&mut here.session).unwrap());
    here.port.rest(5_000_000);
    assert!(launcher.is_due(&mut here.session).unwrap());
}

#[test]
fn a_transaction_is_skipped_by_the_place_where_it_ended() {
    let (mut there, mut here) = following(", disable_on_error");
    here.send("insert into t values (1, 'here')");
    there.send("insert into t values (1, 'there'), (2, 'there')");
    there.send("insert into t values (3, 'three')");
    let jobs = look(&mut here, &mut Launcher::default());
    let c = worker(&mut here, &jobs[0]);
    let port = c.port.clone();
    work(c, &jobs[0]);
    let contexts = port.contexts.take().concat();
    let (_, at) = contexts.split_once(", finished at ").expect("the place");
    let skip = format!("alter subscription s skip (lsn = '{at}')");
    let skipped = "select subskiplsn = '0/0' as none from pg_subscription";
    check(
        &mut here,
        &[
            (&skip, "[ALTER SUBSCRIPTION]"),
            (skipped, "none\nf\n[SELECT 1]"),
            ("alter subscription s enable", "[ALTER SUBSCRIPTION]"),
        ],
    );
    assert_eq!(
        apply(&mut here),
        [
            &format!("logical replication starts skipping transaction at LSN {at}"),
            &format!("logical replication completed skipping transaction at LSN {at}"),
            ENDED,
        ]
    );
    check(
        &mut here,
        &[
            ("select * from t order by a", "a|b\n1|here\n3|three\n[SELECT 2]"),
            (skipped, "none\nt\n[SELECT 1]"),
        ],
    );
}

#[test]
fn the_values_come_in_the_binary_form_when_they_are_asked_so() {
    let table =
        ["create table t (a int primary key, b numeric, c timestamptz, d int[], e text, f float8)"];
    let (mut there, mut here) = joined(&table, &table, ", binary");
    there.send("set timezone = 'UTC'");
    here.send("set timezone = 'UTC'");
    let row = "1, 1.50, '2026-12-25 01:02:03.000004+00', '{1,null,3}', 'ñ', 0.1";
    there.send(&format!("insert into t values ({row}), (2, null, null, null, null, null)"));
    there.send("update t set e = 'two', b = 'NaN' where a = 2");
    assert_eq!(apply(&mut here), [ENDED]);
    let rows = "a|b|c|d|e|f\n1|1.50|2026-12-25 01:02:03.000004+00|{1,NULL,3}|ñ|0.1\n2|NaN|null|null|two|null\n[SELECT 2]";
    check(&mut here, &[("select * from t order by a", rows)]);
}

/// What the publisher does not have is of the table of the subscription, not of the partition.
#[test]
fn the_rows_go_to_the_partition_that_takes_them() {
    let theirs = ["create table t (a int primary key, b text)"];
    let ours = [
        "create table t (b text, x int default 7, a int primary key) partition by range (a)",
        "create table low (a int not null, x int default 8, b text)",
        "alter table t attach partition low for values from (0) to (10)",
        "create table high partition of t for values from (10) to (20)",
    ];
    let (mut there, mut here) = joined(&theirs, &ours, "");
    there.send("insert into t values (1, 'one'), (2, 'two'), (11, 'eleven')");
    there.send("update t set b = 'uno' where a = 1");
    there.send("update t set a = 12 where a = 2");
    there.send("delete from t where a = 11");
    assert_eq!(apply(&mut here), [ENDED]);
    let rows = "select tableoid::regclass, a, b, x from t order by a";
    check(&mut here, &[(rows, "tableoid|a|b|x\nlow|1|uno|7\nhigh|12|two|7\n[SELECT 2]")]);
}

#[test]
fn a_table_without_a_key_is_followed_by_its_whole_rows() {
    let table = ["create table t (a int, b text)", "alter table t replica identity full"];
    let (mut there, mut here) = joined(&table, &table, "");
    there.send("insert into t values (1, null), (1, null), (2, 'two'), (3, 'three')");
    there.send("update t set b = 'dos' where a = 2");
    there.send("delete from t where a = 3");
    there.send("delete from t where ctid = (select min(ctid) from t where a = 1)");
    assert_eq!(apply(&mut here), [ENDED]);
    check(&mut here, &[("select * from t order by a", "a|b\n1|null\n2|dos\n[SELECT 2]")]);
}

/// Has the sequences copied, and gives what was left in the log after the start of the worker.
fn copied(here: &mut Client) -> Vec<String> {
    let said = apply(here);
    assert_eq!(said, [ENDED]);
    let jobs = asked(here);
    let [job] = &jobs[..] else { panic!("{jobs:?}") };
    assert_eq!(job.work, Work::Sequences);
    work(worker(here, job), job)[1..].to_vec()
}

const FINISHED: &str =
    "logical replication sequence synchronization worker for subscription \"s\" has finished";

// The cases of 036_sequences of the reference.
#[test]
fn the_sequences_have_the_values_of_their_publisher() {
    let (mut there, mut here, _) = both();
    let next = |name: &str| format!("select count(nextval('{name}')) from generate_series(1, 100)");
    let read = |name: &str| format!("select last_value, is_called from {name}");
    let is = |value: &str| format!("last_value|is_called\n{value}\n[SELECT 1]");
    let quoted = "\"regress'quote\"";
    for text in ["create sequence s1", &format!("create sequence {quoted}")] {
        there.send(text);
        here.send(text);
    }
    here.send("create sequence s2; create sequence s3");
    there.send(&next("s1"));
    there.send(&next("\"regress''quote\""));
    there.send("create publication p for all sequences");
    here.send("create subscription s connection 'host=a' publication p");
    assert_eq!(copied(&mut here), [FINISHED]);
    let states = "select distinct srsubstate from pg_subscription_rel";
    check(
        &mut here,
        &[
            (&read("s1"), &is("100|t")),
            (&read(quoted), &is("100|t")),
            (states, "srsubstate\nr\n[SELECT 1]"),
        ],
    );

    there.send("create sequence s2");
    there.send(&next("s2"));
    there.send(&next("s1"));
    here.send("alter subscription s refresh publication");
    assert_eq!(copied(&mut here), [FINISHED]);
    check(&mut here, &[(&read("s1"), &is("100|t")), (&read("s2"), &is("100|t"))]);

    there.send("create sequence s3");
    there.send(&next("s3"));
    there.send(&next("s2"));
    here.send("alter subscription s refresh sequences");
    assert_eq!(copied(&mut here), [FINISHED]);
    check(
        &mut here,
        &[
            (&read("s1"), &is("200|t")),
            (&read("s2"), &is("200|t")),
            (&read("s3"), &is("1|f")),
            ("alter subscription s refresh publication with (copy_data = false)", "*"),
            (&read("s3"), &is("1|f")),
        ],
    );

    there.send("drop sequence s3");
    there.send("alter sequence s2 increment by 2");
    here.send("alter subscription s refresh sequences");
    assert_eq!(
        copied(&mut here),
        [
            "mismatched or renamed sequence on subscriber (\"public.s2\")",
            "missing sequence on publisher (\"public.s3\")",
            "logical replication sequence synchronization failed for subscription \"s\"",
        ]
    );
}
