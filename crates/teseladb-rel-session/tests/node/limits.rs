//! The limits of a database that its owner cannot change (036 FR-016).

use core::net::IpAddr;
use std::rc::Rc;

use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_core::{Oid, SqlResult, states};
use teseladb_rel_session::ask::{self, Asker};
use teseladb_rel_session::limits::{Door, holds_nobody_back, tokens_per_second};
use teseladb_rel_session::start::{Of, Site};
use teseladb_sqlwire::rel::PROTOCOL_3_0;
use teseladb_sqlwire::rel::auth::Given;
use teseladb_sqlwire::rel::cancel::{BackendId, CancelKey};
use teseladb_sqlwire::rel::hba::{self, Rule};

use crate::statements::Client;

/// How long a core goes on with what it knows of a database, in microseconds.
const LASTS: i64 = 30_000_000;

fn good(c: &mut Client, texts: &[&str]) {
    for text in texts {
        let sent = c.send(text);
        assert!(!sent.contains("ERROR"), "{text}: {sent}");
    }
}

/// A client whose database is of a role that is no superuser, which has a table with rows.
fn made() -> Client {
    let mut c = Client::new();
    good(
        &mut c,
        &[
            "create role ana login",
            &format!("alter database {PRODUCT_LOWER} owner to ana"),
            "grant all on schema public to ana",
            "set session authorization ana",
            "create table t (a int, b text)",
            "insert into t select i, repeat('x', 500) from generate_series(1, 20) i",
        ],
    );
    c
}

fn as_superuser(c: &Client, text: &str) {
    let sent = c.another().send(text);
    assert!(!sent.contains("ERROR"), "{text}: {sent}");
}

#[test]
fn a_database_over_its_size_takes_no_more_data() {
    let mut c = made();
    c.send("create table small (a int primary key); insert into small values (1)");
    c.send("create table child (a int references small on delete set null)");
    c.send("insert into child values (1)");
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.database_size_limit = '1kB'"),
    );
    // What the core knew is good for a while.
    good(&mut c, &["insert into t values (21, 'y')"]);
    c.port.rest(LASTS);
    let refused =
        format!("ERROR: database \"{PRODUCT_LOWER}\" is over its size limit (The limit is 1kB.)\n");
    for text in [
        "insert into t values (22, 'y')",
        "update t set b = 'z' where a = 1",
        "create table u as select * from t",
        "create index on t (a)",
        "create index concurrently on t (a)",
        "alter table t add primary key (a)",
        "do $$ begin execute 'create index on t (b)'; end $$",
        "select lo_from_bytea(0, 'abc')",
    ] {
        assert!(c.send(text).contains(&refused), "{text}");
    }
    // The rows of a copy go through the same place.
    c.port.coming.borrow_mut().extend([(b'd', &b"30\tz\n"[..]), (b'c', b"")].map(|(tag, body)| {
        let message = teseladb_sqlwire::rel::frame::Message { tag, body: body.to_vec() };
        (0, crate::core::Coming::Message(message))
    }));
    assert!(c.send("copy t from stdin").contains(&refused));
    c.port.coming.borrow_mut().clear();
    good(
        &mut c,
        &[
            "select count(*) from t",
            "create temp table own as select * from t",
            "insert into own values (1, 'a')",
            "delete from small",
            "delete from t where a < 10",
            "reindex table t",
            "vacuum t",
            "vacuum full t",
            "truncate t",
            "drop table t",
        ],
    );
    assert_eq!(c.send("select a from child"), "a\nnull\n[SELECT 1]\n");
}

#[test]
fn a_superuser_has_no_limit_and_a_higher_one_makes_room() {
    let mut c = made();
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.database_size_limit = 1"),
    );
    c.port.rest(LASTS);
    assert!(c.send("insert into t values (1, 'y')").contains("over its size limit"));
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.database_size_limit = '1GB'"),
    );
    assert!(c.send("insert into t values (1, 'y')").contains("over its size limit"));
    c.port.rest(LASTS);
    good(&mut c, &["insert into t values (1, 'y')"]);
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.database_size_limit = 1"),
    );
    let mut other = c.another();
    other.port.rest(LASTS * 9);
    good(&mut other, &["insert into t values (1, 'y')", "create index on t (a)"]);
}

#[test]
fn a_node_that_never_saw_the_database_has_its_limit() {
    let mut c = made();
    as_superuser(&c, "alter role all set teseladb.database_size_limit = '1kB'");
    let mut far = c.elsewhere();
    far.send("set session authorization ana");
    assert!(far.send("insert into t values (1, 'y')").contains("over its size limit"));
    // That of the database goes before the one of all of them.
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.database_size_limit = 0"),
    );
    far.port.rest(LASTS);
    good(&mut far, &["insert into t values (1, 'y')"]);
    c.port.rest(LASTS);
    good(&mut c, &["insert into t values (1, 'y')"]);
}

#[test]
fn the_owner_of_a_database_changes_no_limit() {
    let mut c = made();
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.database_size_limit = '1GB'"),
    );
    let limits = [
        ("database_size_limit", "0"),
        ("database_connection_limit", "5"),
        ("allowed_networks", "'10.0.0.0/8'"),
        ("embedding_tokens_per_second", "9"),
        ("rest_enabled", "off"),
        ("mcp_enabled", "off"),
    ];
    for (name, value) in limits {
        let denied = format!("ERROR: permission denied to set parameter \"teseladb.{name}\"\n");
        for text in [
            format!("set teseladb.{name} = {value}"),
            format!("alter database {PRODUCT_LOWER} set teseladb.{name} = {value}"),
            format!("alter database {PRODUCT_LOWER} reset teseladb.{name}"),
            format!("alter role ana set teseladb.{name} = {value}"),
        ] {
            assert_eq!(c.send(&text), denied, "{text}");
        }
    }
    good(
        &mut c,
        &[
            &format!("alter database {PRODUCT_LOWER} set work_mem = '1MB'"),
            &format!("alter database {PRODUCT_LOWER} reset all"),
        ],
    );
    assert_eq!(
        c.send("select setconfig from pg_db_role_setting"),
        "setconfig\n{teseladb.database_size_limit=1GB}\n[SELECT 1]\n"
    );
    let wrong = c.another().send(&format!(
        "alter database {PRODUCT_LOWER} set teseladb.allowed_networks = '10.0.0.1/8, a'"
    ));
    let detail = "\"10.0.0.1/8\" is not a network in CIDR notation.";
    let message = "invalid value for parameter \"teseladb.allowed_networks\": \"10.0.0.1/8, a\"";
    assert_eq!(wrong, format!("ERROR: {message} ({detail})\n"));
}

#[test]
fn only_who_has_no_rows_locked_waits_for_its_turn() {
    let mut c = made();
    good(&mut c, &["begin", "insert into t values (21, 'y')", "select count(*) from t"]);
    assert!(holds_nobody_back(&mut c.session), "nobody waits for a new row");
    for text in [
        "update t set b = 'z' where a = 1",
        "delete from t where a = 1",
        "select * from t where a = 2 for update",
    ] {
        good(&mut c, &["commit", "begin"]);
        assert!(holds_nobody_back(&mut c.session), "{text}");
        good(&mut c, &[text]);
        assert!(!holds_nobody_back(&mut c.session), "{text}");
    }
    good(&mut c, &["rollback"]);
    assert!(holds_nobody_back(&mut c.session));
}

/// A node with some sessions of the database.
struct Full(i64);

/// A node whose rules ask for a password.
struct Asks;

impl Site for Asks {
    fn rules(&self) -> Vec<Rule> {
        hba::parse("local all all scram-sha-256", "rules").expect("rules")
    }
    fn connections(&self, _: Of) -> SqlResult<i64> {
        Ok(1)
    }
    fn count(&self, _: Oid, _: Oid) -> SqlResult<()> {
        Ok(())
    }
    fn places(&self) -> i64 {
        100
    }
    fn is_at(&self, _: IpAddr, _: &str) -> bool {
        false
    }
    fn interfaces(&self) -> Vec<(IpAddr, u8)> {
        Vec::new()
    }
    fn check_directory(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
    fn check_token(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
}

impl Site for Full {
    fn rules(&self) -> Vec<Rule> {
        hba::parse("local all all trust\nhost all all all trust", "rules").expect("rules")
    }
    fn connections(&self, _: Of) -> SqlResult<i64> {
        Ok(self.0)
    }
    fn count(&self, _: Oid, _: Oid) -> SqlResult<()> {
        Ok(())
    }
    fn places(&self) -> i64 {
        100
    }
    fn is_at(&self, _: IpAddr, _: &str) -> bool {
        false
    }
    fn interfaces(&self) -> Vec<(IpAddr, u8)> {
        Vec::new()
    }
    fn check_directory(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
    fn check_token(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
}

/// Starts a session as a role from an address, with some sessions in its database; what it says if it cannot.
fn enter(c: &Client, user: &str, address: Option<&str>, sessions: i64) -> Result<(), String> {
    let mut c = c.another();
    let port = Rc::clone(&c.port);
    let asker = Asker {
        user: user.to_owned(),
        database: PRODUCT_LOWER.to_owned(),
        address: address.map(|a| (a.parse().expect("an address"), 1)),
        ..Asker::default()
    };
    let key = CancelKey::new(BackendId(1), PROTOCOL_3_0, [7; 32]);
    let entered = ask::enter(&mut c.session, &|| port.sent.take(), &Full(sessions), key, asker);
    entered.map(|_| ()).map_err(|e| {
        let expected = [states::INVALID_AUTHORIZATION_SPECIFICATION, states::TOO_MANY_CONNECTIONS];
        assert!(expected.contains(&e.code), "{e:?}");
        e.message
    })
}

#[test]
fn a_session_comes_from_the_networks_of_its_database() {
    let c = made();
    assert_eq!(enter(&c, "ana", Some("192.0.2.1"), 1), Ok(()));
    let networks = "'10.0.0.0/8, 2001:db8::/32'";
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.allowed_networks = {networks}"),
    );
    let refused =
        format!("database \"{PRODUCT_LOWER}\" does not accept connections from this address");
    for (address, enters) in [
        (Some("10.1.2.3"), true),
        (Some("::ffff:10.1.2.3"), true),
        (Some("2001:db8::7"), true),
        (Some("192.0.2.1"), false),
        (Some("2001:db9::7"), false),
        (None, false),
    ] {
        let expected = if enters { Ok(()) } else { Err(refused.clone()) };
        assert_eq!(enter(&c, "ana", address, 1), expected, "{address:?}");
    }
    assert_eq!(enter(&c, PRODUCT_LOWER, Some("192.0.2.1"), 1), Ok(()));
}

#[test]
fn a_database_closes_the_doors_of_the_http_port() {
    let c = made();
    let start = |user: &str, database: &str, door: Option<Door>| {
        let mut c = c.another();
        let port = Rc::clone(&c.port);
        let (user, database) = (user.to_owned(), database.to_owned());
        let asker = Asker { user, database, door, ..Asker::default() };
        let key = CancelKey::new(BackendId(1), PROTOCOL_3_0, [7; 32]);
        ask::enter(&mut c.session, &|| port.sent.take(), &Full(1), key, asker).map(|_| c)
    };
    let enter = |user: &str, door: Option<Door>| {
        let entered = start(user, PRODUCT_LOWER, door).map(drop);
        entered.map_err(|e| {
            assert_eq!(e.code, states::INSUFFICIENT_PRIVILEGE);
            e.message
        })
    };
    let said = |of: &str| {
        Err(format!("database \"{PRODUCT_LOWER}\" does not accept statements from {of}"))
    };
    let mut open = start("ana", PRODUCT_LOWER, Some(Door::Rest)).expect("a session");
    assert_eq!(ask::goes_on(&mut open.session, Door::Rest), Ok(()));
    as_superuser(&c, &format!("alter database {PRODUCT_LOWER} set teseladb.rest_enabled = off"));
    assert_eq!(enter("ana", Some(Door::Rest)), said("the REST API"));
    // What goes on is asked again each time.
    let stopped = ask::goes_on(&mut open.session, Door::Rest).map_err(|e| e.message);
    assert_eq!(stopped, said("the REST API"));
    for door in [Some(Door::Mcp), None] {
        assert_eq!(enter("ana", door), Ok(()), "{door:?}");
    }
    assert_eq!(enter(PRODUCT_LOWER, Some(Door::Rest)), Ok(()));
    as_superuser(&c, "alter role all set teseladb.mcp_enabled = off");
    as_superuser(&c, &format!("alter database {PRODUCT_LOWER} reset teseladb.rest_enabled"));
    assert_eq!(enter("ana", Some(Door::Mcp)), said("the MCP server"));
    assert_eq!(enter("ana", Some(Door::Rest)), Ok(()));
}

#[test]
fn the_doors_of_a_database_are_looked_at_before_the_session_is_in_it() {
    let c = made();
    as_superuser(&c, "alter role ana password 'hers'");
    let proves = || {
        let mut c = c.another();
        c.session.database = Oid::INVALID;
        let (user, database) = ("ana".to_owned(), PRODUCT_LOWER.to_owned());
        let asker = Asker { user, database, door: Some(Door::Rest), ..Asker::default() };
        let given = Given::Password("hers".to_owned());
        let proved = ask::proves(&mut c.session, &Asks, &asker, &given, PRODUCT_LOWER);
        proved.map(|proof| proof.is_ok()).map_err(|e| (e.code, e.message))
    };
    assert_eq!(proves(), Ok(true));
    as_superuser(&c, &format!("alter database {PRODUCT_LOWER} set teseladb.rest_enabled = on"));
    assert_eq!(proves(), Ok(true));
    as_superuser(&c, &format!("alter database {PRODUCT_LOWER} set teseladb.rest_enabled = off"));
    let shut = format!("database \"{PRODUCT_LOWER}\" does not accept statements from the REST API");
    assert_eq!(proves(), Err((states::INSUFFICIENT_PRIVILEGE, shut)));
}

#[test]
fn a_database_has_so_many_sessions_and_the_lower_limit_counts() {
    let c = made();
    let refused = Err(format!("too many connections for database \"{PRODUCT_LOWER}\""));
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.database_connection_limit = 3"),
    );
    assert_eq!(enter(&c, "ana", None, 3), Ok(()));
    assert_eq!(enter(&c, "ana", None, 4), refused);
    assert_eq!(enter(&c, PRODUCT_LOWER, None, 4), Ok(()));
    as_superuser(&c, &format!("alter database {PRODUCT_LOWER} connection limit 2"));
    assert_eq!(enter(&c, "ana", None, 3), refused);
    as_superuser(&c, &format!("alter database {PRODUCT_LOWER} connection limit 9"));
    assert_eq!(enter(&c, "ana", None, 4), refused);
}

#[test]
fn the_tokens_of_a_database_are_known_by_its_sessions() {
    let mut c = made();
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.embedding_tokens_per_second = 50"),
    );
    c.port.rest(LASTS);
    let mut other = c.another();
    for (session, rate) in [(&mut c.session, 50), (&mut other.session, 0)] {
        teseladb_rel_txn::xact::block::start_transaction_command(session).expect("a transaction");
        assert_eq!(tokens_per_second(session).expect("a rate"), rate);
        teseladb_rel_txn::xact::block::commit_transaction_command(session).expect("its end");
    }
}

/// The rows of a statement that go in one batch, new and changed, have the limits of one by itself.
#[test]
fn the_rows_written_together_have_the_same_limits() {
    let mut c = made();
    good(
        &mut c,
        &[
            "create table k (a int primary key, n int)",
            "insert into k select i, 0 from generate_series(1, 9) i",
        ],
    );
    let rows = |first: i32| format!("select i, 1 from generate_series({first}, {}) i", first + 2);
    let writes = [
        // Whether it changes rows that were there, whose locks hold others back.
        (format!("insert into k {} on conflict (a) do update set n = 1", rows(1)), true),
        (format!("insert into k {} on conflict (a) do update set n = 1", rows(21)), false),
        (format!("insert into k {} on conflict do nothing", rows(24)), false),
        (
            format!(
                "merge into k using ({}) s(a, n) on k.a = s.a when matched then update set n = 2",
                rows(4)
            ),
            true,
        ),
        (
            format!(
                "merge into k using ({}) s(a, n) on k.a = s.a when not matched then insert values (s.a, 1)",
                rows(27)
            ),
            false,
        ),
        ("update k set n = 3 where a < 4".to_owned(), true),
    ];
    for (text, holds) in &writes {
        good(&mut c, &["begin", text]);
        assert_eq!(holds_nobody_back(&mut c.session), !holds, "{text}");
        good(&mut c, &["rollback"]);
    }
    good(&mut c, &["begin", "delete from k where a < 4"]);
    assert!(!holds_nobody_back(&mut c.session));
    good(&mut c, &["rollback"]);
    as_superuser(
        &c,
        &format!("alter database {PRODUCT_LOWER} set teseladb.database_size_limit = '1kB'"),
    );
    c.port.rest(LASTS);
    for (text, _) in &writes {
        assert!(c.send(text).contains("is over its size limit"), "{text}");
    }
    // What frees room goes on.
    good(
        &mut c,
        &[
            "merge into k using generate_series(1, 3) i on k.a = i when matched then delete",
            "delete from k where a < 8",
        ],
    );
    assert_eq!(c.send("select count(*) from k"), "count\n2\n[SELECT 1]\n");
}
