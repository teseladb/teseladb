//! The subscriptions, with a publisher at the end of a wire in memory. The errors are those of the reference.

use std::rc::Rc;

use teseladb_rel_core::remote::Network;
use teseladb_rel_session::remote::Client as Dialer;

use crate::remote::{Told, Wires};
use crate::sender::check;
use crate::statements::Client;

const NOT_CONNECTED: &str =
    "WARNING: subscription was created, but is not connected\n[CREATE SUBSCRIPTION]";
const ALTERED: &str = "[ALTER SUBSCRIPTION]";
const DROPPED: &str = "[DROP SUBSCRIPTION]";

/// A server that others can subscribe to, and one that can.
pub fn both() -> (Client, Client, Rc<Told>) {
    let (there, mut here) = (Client::new(), Client::new());
    let told = Rc::<Told>::default();
    let wires = Wires(told.clone(), Some(Rc::new(there.another())));
    here.session.slot::<Network>().0 = Some(Rc::new(Dialer(Rc::new(wires))));
    (there, here, told)
}

#[test]
fn the_options_of_a_subscription_have_to_go_together() {
    let mut c = Client::new();
    let create = |with: &str| {
        format!("create subscription s2 connection 'dbname=no' publication testpub with ({with})")
    };
    check(
        &mut c,
        &[
            ("begin", "[BEGIN]"),
            (
                "create subscription s connection 'testconn' publication testpub with (create_slot)",
                "ERROR: CREATE SUBSCRIPTION ... WITH (create_slot = true) cannot run inside a transaction block",
            ),
            ("commit", "[ROLLBACK]"),
            (
                "create subscription s connection 'testconn' publication testpub",
                "ERROR: invalid connection string syntax: missing \"=\" after \"testconn\" in connection info string",
            ),
            (
                "create subscription s connection 'i_dont_exist=param' publication testpub",
                "ERROR: invalid connection string syntax: invalid connection option \"i_dont_exist\"",
            ),
            (
                "create subscription s connection 'dbname=no' publication foo, testpub, foo with (connect = false)",
                "ERROR: publication name \"foo\" used more than once",
            ),
            (
                "create subscription s connection 'dbname=no' publication testpub with (connect = false)",
                NOT_CONNECTED,
            ),
            (
                "create subscription s connection 'dbname=no' publication testpub with (connect = false)",
                "ERROR: subscription \"s\" already exists",
            ),
        ],
    );
    for (with, error) in [
        (
            "connect = false, copy_data = true",
            "connect = false and copy_data = true are mutually exclusive options",
        ),
        (
            "connect = false, enabled = true",
            "connect = false and enabled = true are mutually exclusive options",
        ),
        (
            "connect = false, create_slot = true",
            "connect = false and create_slot = true are mutually exclusive options",
        ),
        (
            "slot_name = none, enabled = true",
            "slot_name = NONE and enabled = true are mutually exclusive options",
        ),
        (
            "slot_name = none, enabled = false, create_slot = true",
            "slot_name = NONE and create_slot = true are mutually exclusive options",
        ),
        ("slot_name = none", "subscription with slot_name = NONE must also set enabled = false"),
        (
            "slot_name = none, enabled = false",
            "subscription with slot_name = NONE must also set create_slot = false",
        ),
        (
            "slot_name = none, create_slot = false",
            "subscription with slot_name = NONE must also set enabled = false",
        ),
        ("connect = false, origin = foo", "unrecognized origin value: \"foo\""),
        ("connect = false, binary = foo", "binary requires a Boolean value"),
        ("connect = false, streaming = foo", "streaming requires a Boolean value or \"parallel\""),
        ("connect = false, two_phase = foo", "two_phase requires a Boolean value"),
        (
            "connect = false, max_retention_duration = -1",
            "option \"max_retention_duration\" cannot be negative",
        ),
        ("connect = false, retain_dead_tuples", "retain_dead_tuples is not supported"),
        ("connect = false, binary, binary", "conflicting or redundant options"),
        ("connect = false, refresh", "unrecognized subscription parameter: \"refresh\""),
    ] {
        assert_eq!(c.send(&create(with)), format!("ERROR: {error}\n"), "{with}");
    }
    check(
        &mut c,
        &[(
            &create("connect = false, max_retention_duration = 1000, slot_name = none"),
            &format!(
                "NOTICE: max_retention_duration is ineffective when retain_dead_tuples is disabled\n{NOT_CONNECTED}"
            ),
        )],
    );
}

#[test]
fn a_subscription_that_is_not_connected_changes() {
    let mut c = Client::new();
    let made = "select subslotname, subenabled, subbinary, substream, subtwophasestate, subconninfo, subsynccommit, subpublications, suborigin, subskiplsn, subwalrcvtimeout from pg_subscription";
    let names = "subslotname|subenabled|subbinary|substream|subtwophasestate|subconninfo|subsynccommit|subpublications|suborigin|subskiplsn|subwalrcvtimeout";
    let create =
        "create subscription s connection 'dbname=no' publication testpub with (connect = false)";
    check(
        &mut c,
        &[
            (create, NOT_CONNECTED),
            (
                made,
                &format!(
                    "{names}\ns|f|f|p|d|dbname=no|off|{{testpub}}|any|0/00000000|-1\n[SELECT 1]"
                ),
            ),
            (
                "alter subscription s connection 'foobar'",
                "ERROR: invalid connection string syntax: missing \"=\" after \"foobar\" in connection info string",
            ),
            ("alter subscription s set publication p2, p3 with (refresh = false)", ALTERED),
            ("alter subscription s connection 'dbname=no2'", ALTERED),
            (
                "alter subscription s set (slot_name = 'newname', synchronous_commit = local)",
                ALTERED,
            ),
            (
                "alter subscription s set (slot_name = '')",
                "ERROR: replication slot name \"\" is too short",
            ),
            (
                "alter subscription none connection 'dbname=no'",
                "ERROR: subscription \"none\" does not exist",
            ),
            (
                "alter subscription s set (create_slot = false)",
                "ERROR: unrecognized subscription parameter: \"create_slot\"",
            ),
            (
                "alter subscription s set (synchronous_commit = foobar)",
                "ERROR: invalid value for parameter \"synchronous_commit\": \"foobar\"",
            ),
            (
                "alter subscription s set (wal_receiver_timeout = 'foobar')",
                "ERROR: invalid value for parameter \"wal_receiver_timeout\": \"foobar\"",
            ),
            (
                "alter subscription s set (wal_receiver_timeout = '80s', streaming = off, origin = none, binary, two_phase)",
                ALTERED,
            ),
            ("alter subscription s skip (lsn = '0/12345')", ALTERED),
            ("alter subscription s skip (lsn = '0/0')", "ERROR: invalid WAL location (LSN): 0/0"),
            (
                made,
                &format!(
                    "{names}\nnewname|f|t|f|p|dbname=no2|local|{{p2,p3}}|none|0/00012345|80s\n[SELECT 1]"
                ),
            ),
            ("alter subscription s skip (lsn = none)", ALTERED),
            (
                "alter subscription s add publication p2 with (refresh = false)",
                "ERROR: publication \"p2\" is already in subscription \"s\"",
            ),
            (
                "alter subscription s add publication p1, p1 with (refresh = false)",
                "ERROR: publication name \"p1\" used more than once",
            ),
            ("alter subscription s add publication p1 with (refresh = false)", ALTERED),
            (
                "alter subscription s drop publication p1, p2, p3 with (refresh = false)",
                "ERROR: cannot drop all the publications from a subscription",
            ),
            (
                "alter subscription s drop publication p4 with (refresh = false)",
                "ERROR: publication \"p4\" is not in subscription \"s\"",
            ),
            ("alter subscription s drop publication p1, p2 with (refresh = false)", ALTERED),
            ("select subpublications from pg_subscription", "subpublications\n{p3}\n[SELECT 1]"),
            (
                "alter subscription s refresh publication",
                "ERROR: ALTER SUBSCRIPTION ... REFRESH PUBLICATION is not allowed for disabled subscriptions",
            ),
            (
                "alter subscription s add publication p1",
                "ERROR: ALTER SUBSCRIPTION with refresh is not allowed for disabled subscriptions",
            ),
            ("alter subscription s enable", ALTERED),
            (
                "alter subscription s set (slot_name = none)",
                "ERROR: cannot set slot_name = NONE for enabled subscription",
            ),
            (
                "alter subscription s set (failover)",
                "ERROR: cannot set option \"failover\" for enabled subscription",
            ),
            ("begin", "[BEGIN]"),
            (
                "alter subscription s set publication p with (refresh = true)",
                "ERROR: ALTER SUBSCRIPTION with refresh cannot run inside a transaction block",
            ),
            ("rollback", "[ROLLBACK]"),
            ("begin", "[BEGIN]"),
            (
                "drop subscription s",
                "ERROR: DROP SUBSCRIPTION cannot run inside a transaction block",
            ),
            ("rollback", "[ROLLBACK]"),
            ("alter subscription s disable", ALTERED),
            ("alter subscription s set (slot_name = none)", ALTERED),
            (
                "alter subscription s enable",
                "ERROR: cannot enable subscription that does not have a slot name",
            ),
            ("begin", "[BEGIN]"),
            ("drop subscription s", DROPPED),
            ("commit", "[COMMIT]"),
            (
                "drop subscription if exists s",
                &format!("NOTICE: subscription \"s\" does not exist, skipping\n{DROPPED}"),
            ),
            ("drop subscription s", "ERROR: subscription \"s\" does not exist"),
            ("select count(*) from pg_replication_origin", "count\n0\n[SELECT 1]"),
        ],
    );
}

#[test]
fn a_subscription_asks_its_publisher() {
    let (mut there, mut here, told) = both();
    for text in [
        "create table t (a int primary key)",
        "create table u (a int primary key)",
        "create publication p for table t",
        "create publication q for table t, u",
    ] {
        there.send(text);
    }
    let create = "create subscription s connection 'host=a' publication p, none";
    let slots = "select slot_name, plugin, failover from pg_get_replication_slots()";
    let states = "select srrelid::regclass, srsubstate from pg_subscription_rel";
    check(
        &mut here,
        &[
            (
                "create subscription s connection 'host=nowhere' publication p",
                "ERROR: subscription \"s\" could not connect to the publisher: could not translate host name \"nowhere\" to address: Name or service not known",
            ),
            (
                "create subscription s connection 'password=foo sslkeylogfile=x' publication p",
                "ERROR: permission denied to set connection option \"sslkeylogfile\"",
            ),
            (
                create,
                "WARNING: publication \"none\" does not exist on the publisher\nERROR: relation \"public.t\" does not exist",
            ),
            ("create table t (a int primary key); create table u (a int primary key)", "*"),
            (
                create,
                "WARNING: publication \"none\" does not exist on the publisher\nNOTICE: created replication slot \"s\" on publisher\n[CREATE SUBSCRIPTION]",
            ),
            (states, "srrelid|srsubstate\nt|i\n[SELECT 1]"),
        ],
    );
    assert_eq!(there.send(slots), "slot_name|plugin|failover\ns|pgoutput|f\n[SELECT 1]\n");
    check(
        &mut here,
        &[
            ("alter subscription s set publication q with (copy_data = false)", ALTERED),
            (&format!("{states} order by 1"), "srrelid|srsubstate\nt|i\nu|r\n[SELECT 2]"),
            ("alter subscription s refresh sequences", ALTERED),
            ("alter subscription s set publication p", ALTERED),
            (states, "srrelid|srsubstate\nt|i\n[SELECT 1]"),
            ("alter subscription s disable", ALTERED),
            ("alter subscription s set (failover)", ALTERED),
        ],
    );
    assert_eq!(there.send(slots), "slot_name|plugin|failover\ns|pgoutput|t\n[SELECT 1]\n");
    // The slot of a table that is not ready may be there, or not.
    let dropped = format!("NOTICE: dropped replication slot \"s\" on publisher\n{DROPPED}");
    check(&mut here, &[("drop subscription s", &dropped)]);
    assert_eq!(there.send(slots), "slot_name|plugin|failover\n[SELECT 0]\n");
    assert_eq!(here.send(states), "srrelid|srsubstate\n[SELECT 0]\n");
    let orders = told.orders.borrow();
    let last = orders.iter().rev().take(2).collect::<Vec<_>>();
    assert_eq!(last[0], "DROP_REPLICATION_SLOT \"s\" WAIT");
    assert!(last[1].starts_with("DROP_REPLICATION_SLOT \"pg_") && last[1].contains("_sync_"));
}

#[test]
fn a_slot_that_cannot_be_dropped_keeps_its_subscription() {
    let (_there, mut here, _) = both();
    check(
        &mut here,
        &[
            (
                "create subscription s connection 'host=nowhere' publication p with (connect = false)",
                NOT_CONNECTED,
            ),
            (
                "drop subscription s",
                "ERROR: could not connect to publisher when attempting to drop replication slot \"s\": could not translate host name \"nowhere\" to address: Name or service not known",
            ),
            ("alter subscription s connection 'host=a'", ALTERED),
            (
                "drop subscription s",
                "ERROR: could not drop replication slot \"s\" on publisher: ERROR:  replication slot \"s\" does not exist",
            ),
            ("alter subscription s set (slot_name = none)", ALTERED),
            ("drop subscription s", DROPPED),
        ],
    );
}
