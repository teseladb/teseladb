//! The changes of the tables as a slot gives them. The messages are those of the reference for the same statements, but for
//! what no two servers have the same: the positions, the times and the numbers of the transactions and of the tables.

use crate::statements::Client;

/// The messages of the peek of a slot in hexadecimal, a line for each, with what is of each server out.
fn peek(c: &mut Client, function: &str, options: &str) -> Vec<String> {
    let text = format!(
        "select encode(data, 'hex') from {function}('s', null, null, 'proto_version', '1', 'publication_names', 'p'{options})"
    );
    let sent = c.send(&text);
    let mut lines = sent.lines();
    assert_eq!(lines.next(), Some("encode"), "{sent}");
    let mut messages: Vec<&str> = lines.collect();
    let end = messages.pop().unwrap_or_default();
    assert_eq!(end, format!("[SELECT {}]", messages.len()), "{sent}");
    messages.into_iter().map(without).collect()
}

/// A message without what changes from one server to another.
fn without(message: &str) -> String {
    let (tag, body) = message.split_at(2);
    match tag {
        // The position, the time and the number of the transaction.
        "42" => format!("{tag}{}", &body[40..]),
        // Two positions and the time, after a byte.
        "43" => format!("{tag}{}{}", &body[..2], &body[50..]),
        "4d" => format!("{tag}{}{}", &body[..2], &body[18..]),
        // The number of the table or of the type.
        "49" | "55" | "44" | "52" | "59" => format!("{tag}{}", &body[8..]),
        _ => message.to_owned(),
    }
}

fn run(c: &mut Client, text: &str) {
    let sent = c.send(text);
    assert!(!sent.contains("ERROR"), "{text}: {sent}");
}

const TABLES: &str = "create schema lane36p;
create table lane36p.k (a int primary key, b text, c bool, d numeric(10,2));
create table lane36p.f (a int, b text);
alter table lane36p.f replica identity full;
create table lane36p.g (a int primary key, b int generated always as (a * 2) stored, c text);
create table lane36p.other (a int primary key);
create publication p for table lane36p.k, lane36p.f, lane36p.g (a, c)";

const K: &str = "526c616e65333670006b0064000401610000000017ffffffff00620000000019ffffffff00630000000010ffffffff006400000006a4000a0006";

#[test]
fn a_slot_gives_what_was_committed() {
    let mut c = Client::new();
    for text in TABLES.split(";\n") {
        run(&mut c, text);
    }
    run(&mut c, "select pg_create_logical_replication_slot('s', 'pgoutput')");
    run(&mut c, "insert into lane36p.k values (1, 'uno', true, 1.5), (2, null, null, null)");
    run(&mut c, "insert into lane36p.other values (1)");
    let first = [
        "42",
        K,
        "494e00047400000001317400000003756e6f7400000001747400000004312e3530",
        "494e00047400000001326e6e6e",
        "4300",
    ];
    const PEEK: &str = "pg_logical_slot_peek_binary_changes";
    const GET: &str = "pg_logical_slot_get_binary_changes";
    assert_eq!(peek(&mut c, PEEK, ""), first);
    assert_eq!(peek(&mut c, GET, ""), first);
    assert_eq!(peek(&mut c, GET, ""), [""; 0]);

    run(&mut c, "update lane36p.k set b = 'one' where a = 1");
    run(&mut c, "update lane36p.k set a = 3 where a = 1");
    run(&mut c, "delete from lane36p.k where a = 3");
    run(&mut c, "insert into lane36p.f values (7, 'x')");
    run(&mut c, "update lane36p.f set b = 'y'");
    run(&mut c, "delete from lane36p.f");
    run(&mut c, "insert into lane36p.g (a, c) values (5, 'g')");
    let all = peek(&mut c, GET, "");
    let changes: Vec<&str> =
        all.iter().map(String::as_str).filter(|m| *m != "42" && *m != "4300").collect();
    assert_eq!(
        changes,
        [
            K,
            "554e000474000000013174000000036f6e657400000001747400000004312e3530",
            "554b00047400000001316e6e6e4e000474000000013374000000036f6e657400000001747400000004312e3530",
            "444b00047400000001336e6e6e",
            "526c616e6533367000660066000201610000000017ffffffff01620000000019ffffffff",
            "494e0002740000000137740000000178",
            "554f00027400000001377400000001784e0002740000000137740000000179",
            "444f0002740000000137740000000179",
            "526c616e6533367000670064000201610000000017ffffffff00630000000019ffffffff",
            "494e0002740000000135740000000167",
        ]
    );
    assert_eq!(all.len(), changes.len() + 14);
}

#[test]
fn a_slot_reads_each_change_with_the_tables_of_then() {
    let mut c = Client::new();
    run(&mut c, "create table t (a int primary key, b int)");
    run(&mut c, "create publication p for all tables");
    run(&mut c, "select pg_create_logical_replication_slot('s', 'pgoutput')");
    run(&mut c, "insert into t values (1, 10)");
    run(&mut c, "alter table t add column c text default 'z'");
    run(&mut c, "insert into t values (2, 20, 'w')");
    // The rows are written again, and none of them changes.
    run(&mut c, "alter table t alter column b type bigint");
    run(&mut c, "insert into t values (3, 30, 'v')");
    run(&mut c, "drop table t");
    let two = "527075626c69630074006400";
    let sent = peek(&mut c, "pg_logical_slot_get_binary_changes", "");
    assert_eq!(
        sent,
        [
            "42",
            &format!("{two}0201610000000017ffffffff00620000000017ffffffff"),
            "494e000274000000013174000000023130",
            "4300",
            "42",
            &format!("{two}0301610000000017ffffffff00620000000017ffffffff00630000000019ffffffff"),
            "494e000374000000013274000000023230740000000177",
            "4300",
            "42",
            &format!("{two}0301610000000017ffffffff00620000000014ffffffff00630000000019ffffffff"),
            "494e000374000000013374000000023330740000000176",
            "4300",
        ]
    );
}

#[test]
fn the_call_in_the_filter_of_a_publication_has_the_arguments_it_leaves_out() {
    let mut c = Client::new();
    run(&mut c, "create table f (b text)");
    run(&mut c, "create publication p for table f where (parse_ident(b) = '{x}')");
    run(&mut c, "select pg_create_logical_replication_slot('s', 'pgoutput')");
    run(&mut c, "insert into f values ('w'), ('x'), ('y')");
    let sent = peek(&mut c, "pg_logical_slot_get_binary_changes", "");
    let rows: Vec<&String> = sent.iter().filter(|m| m.starts_with("49")).collect();
    assert_eq!(rows, ["494e0001740000000178"]);
}

#[test]
fn a_publication_chooses_rows_and_says_them_as_of_their_root() {
    let mut c = Client::new();
    run(&mut c, "create table m (a int, b int, primary key (a, b)) partition by list (b)");
    run(&mut c, "create table m1 partition of m for values in (1)");
    run(&mut c, "create table w (a int primary key, b int)");
    run(&mut c, "alter table w replica identity full");
    run(
        &mut c,
        "create publication p for table m, w where (b > 5) with (publish_via_partition_root = true)",
    );
    run(&mut c, "select pg_create_logical_replication_slot('s', 'pgoutput')");
    run(&mut c, "insert into m values (7, 1)");
    run(&mut c, "insert into w values (1, 1), (2, 9)");
    run(&mut c, "update w set b = 8 - b");
    let sent = peek(&mut c, "pg_logical_slot_get_binary_changes", "");
    let changes: Vec<&str> =
        sent.iter().map(String::as_str).filter(|m| !m.starts_with("52")).collect();
    assert_eq!(
        changes,
        [
            "42",
            "494e0002740000000137740000000131",
            "4300",
            "42",
            "494e0002740000000132740000000139",
            "4300",
            "42",
            "494e0002740000000131740000000137",
            "444f0002740000000132740000000139",
            "4300",
        ]
    );
}

#[test]
fn what_is_asked_of_a_slot_is_checked() {
    let mut c = Client::new();
    run(&mut c, "select pg_create_logical_replication_slot('s', 'pgoutput')");
    run(&mut c, "select pg_create_physical_replication_slot('f')");
    let mut fails = |text: &str, error: &str| {
        let sent = c.send(text);
        let from = sent.find("ERROR").unwrap_or(0);
        assert_eq!(&sent[from..], format!("ERROR: {error}\n"), "{text}");
    };
    fails(
        "select * from pg_logical_slot_peek_changes('s', null, null, 'proto_version', '1', 'publication_names', 'p')",
        "logical decoding output plugin \"pgoutput\" produces binary output, but function \"pg_logical_slot_peek_changes(name,pg_lsn,integer,text[])\" expects textual data",
    );
    fails(
        "select * from pg_logical_slot_peek_binary_changes('s', null, null, 'proto_version', '9', 'publication_names', 'p')",
        "client sent proto_version=9 but server only supports protocol 4 or lower",
    );
    fails(
        "select * from pg_logical_slot_peek_binary_changes('s', null, null, 'proto_version')",
        "array must have even number of elements",
    );
    fails(
        "select * from pg_logical_slot_peek_binary_changes(null, null, null)",
        "slot name must not be null",
    );
    fails(
        "select * from pg_logical_slot_peek_binary_changes('f', null, null)",
        "cannot use physical replication slot for logical decoding",
    );
}

#[test]
fn a_slot_gives_the_messages_and_the_tables_that_were_emptied() {
    let mut c = Client::new();
    for text in TABLES.split(";\n") {
        run(&mut c, text);
    }
    run(&mut c, "insert into lane36p.k values (4, null, null, null)");
    run(&mut c, "select pg_create_logical_replication_slot('s', 'pgoutput')");
    run(&mut c, "select pg_logical_emit_message(false, 'pre', 'now')");
    run(&mut c, "begin");
    run(&mut c, "select pg_logical_emit_message(true, 'pre', 'in')");
    run(&mut c, "truncate lane36p.k, lane36p.other, lane36p.f restart identity cascade");
    run(&mut c, "insert into lane36p.k values (4, null, null, null)");
    run(&mut c, "commit");
    run(&mut c, "begin");
    run(&mut c, "select pg_logical_emit_message(true, 'pre', 'never')");
    run(&mut c, "rollback");
    const PEEK: &str = "pg_logical_slot_peek_binary_changes";
    const F: &str = "526c616e6533367000660066000201610000000017ffffffff01620000000019ffffffff";
    let sent = peek(&mut c, PEEK, ", 'messages', 'true'");
    let is_truncate = |m: &&String| m.starts_with("54");
    let head: Vec<&str> = sent.iter().filter(|m| !is_truncate(m)).map(String::as_str).collect();
    assert_eq!(
        head,
        [
            "4d0070726500000000036e6f77",
            "42",
            "4d017072650000000002696e",
            K,
            F,
            "494e00047400000001346e6e6e",
            "4300",
        ]
    );
    // Two tables, with `CASCADE` and `RESTART IDENTITY`.
    let truncate = sent.iter().find(is_truncate).unwrap();
    assert!(truncate.starts_with("540000000203") && truncate.len() == 28, "{truncate}");
    // Without asking for the messages they are not there.
    let sent = peek(&mut c, PEEK, "");
    assert_eq!(sent.len(), 6, "{sent:?}");
    assert_eq!((sent[0].as_str(), sent[1].as_str()), ("42", K));
}

/// The partition a row goes to has to take the updates too. The answers are those of the reference.
#[test]
fn an_insert_that_may_update_looks_at_the_key_of_the_partition() {
    let mut c = Client::new();
    run(&mut c, "create table m (a int unique, b int) partition by range (a)");
    run(&mut c, "create table m1 partition of m for values from (1) to (10)");
    run(&mut c, "create table m2 partition of m for values from (10) to (20)");
    run(&mut c, "alter table m2 replica identity full");
    run(&mut c, "create publication p for all tables");
    let updates = "on conflict (a) do update set b = 2";
    let refused = c.send(&format!("insert into m values (1, 1) {updates}"));
    let error = "ERROR: cannot update table \"m1\" because it does not have a replica identity and \
                 publishes updates";
    assert!(refused.starts_with(error), "{refused}");
    run(&mut c, "insert into m values (1, 1) on conflict do nothing");
    run(&mut c, &format!("insert into m values (10, 1), (10, 3) {}", "on conflict do nothing"));
    run(&mut c, &format!("insert into m values (10, 1) {updates}"));
    let rows = c.send("select * from m order by a");
    assert_eq!(rows, "a|b\n1|1\n10|2\n[SELECT 2]\n");
}
