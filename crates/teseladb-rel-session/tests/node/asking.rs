//! Statements of the REST API and of the MCP server, which have no connection of the protocol (036 FR-013).

use core::net::{IpAddr, Ipv4Addr};
use std::rc::Rc;

use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_core::{Oid, SqlResult, states};
use teseladb_rel_session::ask::{self, Asker, Statement, Values};
use teseladb_rel_session::start::{Of, Site};
use teseladb_sqlwire::rel::hba::Rule;

use crate::Deaf;
use crate::statements::Client;

/// A node whose rules let nobody in, which does not count for who proved who it is.
struct Closed;

impl Site for Closed {
    fn rules(&self) -> Vec<Rule> {
        Vec::new()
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

fn run(c: &mut Client, text: &str, values: &[Option<&str>], wanted: usize) -> SqlResult<Statement> {
    let port = Rc::clone(&c.port);
    Statement::run(&mut c.session, &|| port.sent.take(), text, values, wanted)
}

fn next(c: &mut Client, of: &mut Statement, wanted: usize, bytes: usize) -> Vec<String> {
    let port = Rc::clone(&c.port);
    let rows = of.next(&mut c.session, &|| port.sent.take(), wanted, bytes).unwrap();
    rows.iter().map(shown).collect()
}

fn shown(row: &Values) -> String {
    let value = |v: &Option<Vec<u8>>| {
        v.as_ref().map_or("null".into(), |v| String::from_utf8_lossy(v).into_owned())
    };
    row.iter().map(value).collect::<Vec<_>>().join("|")
}

fn all(c: &mut Client, text: &str) -> Vec<String> {
    let mut of = run(c, text, &[], 100).unwrap();
    next(c, &mut of, 100, usize::MAX)
}

#[test]
fn a_statement_is_answered_with_its_columns_its_rows_and_its_tag() {
    let mut c = Client::new();
    let text = "select $1::int + 1 as n, $2::varchar(7) as t";
    let mut of = run(&mut c, text, &[Some("4"), None], 10).unwrap();
    let told: Vec<_> =
        of.columns.iter().map(|c| (c.name.as_str(), c.kind.0, c.type_name.as_str())).collect();
    assert_eq!(told, [("n", 23, "integer"), ("t", 1043, "character varying(7)")]);
    assert_eq!(next(&mut c, &mut of, 10, usize::MAX), ["5|null"]);
    assert!(of.is_over());
    assert_eq!(of.tag.as_deref(), Some("SELECT 1"));

    let of = run(&mut c, "create table asked (a int)", &[], 10).unwrap();
    assert!(of.columns.is_empty() && of.is_over());
    assert_eq!(of.tag.as_deref(), Some("CREATE TABLE"));
}

#[test]
fn the_rows_come_in_batches_while_the_statement_goes_on() {
    let mut c = Client::new();
    let text = "select g from generate_series(1, 5) g";
    let mut of = run(&mut c, text, &[], 2).unwrap();
    assert_eq!(next(&mut c, &mut of, 0, usize::MAX), [""; 0]);
    assert_eq!(next(&mut c, &mut of, 3, usize::MAX), ["1", "2", "3"]);
    assert!(!of.is_over());
    // A batch has one row at least, however large it is.
    assert_eq!(next(&mut c, &mut of, 3, 0), ["4"]);
    assert_eq!(next(&mut c, &mut of, 3, usize::MAX), ["5"]);
    assert!(of.is_over());

    // One that is left does not stand in the way of the next one.
    run(&mut c, text, &[], 2).unwrap();
    let port = Rc::clone(&c.port);
    ask::leave(&mut c.session, &|| port.sent.take()).unwrap();
    assert_eq!(all(&mut c, "select 1"), ["1"]);
}

#[test]
fn an_error_undoes_the_statement_and_the_session_goes_on() {
    let mut c = Client::new();
    run(&mut c, "create table asked (a int primary key)", &[], 1).unwrap();
    let e = run(&mut c, "insert into asked values (1), (1)", &[], 1).unwrap_err();
    assert_eq!(e.code, states::UNIQUE_VIOLATION);
    // What only fails at the end of the transaction is an error of the statement too.
    let text = "create table later (a int unique deferrable initially deferred)";
    run(&mut c, text, &[], 1).unwrap();
    let e = run(&mut c, "insert into later values (1), (1)", &[], 1).unwrap_err();
    assert_eq!(e.code, states::UNIQUE_VIOLATION);
    let text = "select (select count(*) from asked), (select count(*) from later)";
    assert_eq!(all(&mut c, text), ["0|0"]);
}

#[test]
fn a_session_that_ends_commits_nothing() {
    let mut c = Client::new();
    run(&mut c, "create table cut (a int)", &[], 1).unwrap();
    run(&mut c, "set transaction_timeout = '10ms'", &[], 1).unwrap();
    let text = "with w as (insert into cut values (1) returning a) select a, pg_sleep(1) from w";
    let e = run(&mut c, text, &[], 1).unwrap_err();
    assert_eq!(e.code, states::TRANSACTION_TIMEOUT);
    assert_eq!(all(&mut c, "select count(*) from cut"), ["0"]);
}

#[test]
fn a_copy_has_no_answer_here() {
    let mut c = Client::new();
    let e = run(&mut c, "copy (select 1) to stdout", &[], 1).unwrap_err();
    assert_eq!(e.code, states::FEATURE_NOT_SUPPORTED);
    assert_eq!(all(&mut c, "select 1"), ["1"]);
}

#[test]
fn who_proved_who_it_is_starts_as_its_role() {
    let mut c = Client::new();
    c.send("create role reader login");
    c.send("create role nobody");
    let enter = |user: &str, database: &str| {
        let mut c = c.another();
        let key = c.nodes.0[0].borrow_mut().enter(3, [7; 32], Deaf);
        let asker = Asker {
            user: user.into(),
            database: database.into(),
            settings: vec![("default_transaction_read_only".into(), "on".into())],
            address: Some((IpAddr::V4(Ipv4Addr::LOCALHOST), 9)),
            encrypted: false,
        };
        let port = Rc::clone(&c.port);
        ask::enter(&mut c.session, &|| port.sent.take(), &Closed, key, asker).map(|()| c)
    };
    let mut reader = enter("reader", PRODUCT_LOWER).unwrap();
    let text = "select current_user, inet_client_addr(), current_setting('transaction_read_only')";
    assert_eq!(all(&mut reader, text), ["reader|127.0.0.1|on"]);
    let e = run(&mut reader, "create table t (a int)", &[], 1).unwrap_err();
    assert_eq!(e.code, states::READ_ONLY_SQL_TRANSACTION);
    for (user, database, message) in [
        ("nobody", PRODUCT_LOWER, "role \"nobody\" is not permitted to log in"),
        ("absent", PRODUCT_LOWER, "role \"absent\" does not exist"),
        ("reader", "absent", "database \"absent\" does not exist"),
    ] {
        let e = enter(user, database).err().unwrap();
        assert_eq!(e.message, message);
    }
}

#[test]
fn a_password_proves_only_a_role_that_can_start_a_session() {
    let mut c = Client::new();
    for text in [
        "create role ana login password 'hers'",
        "create role shut nologin password 'hers'",
        "create role late login password 'hers' valid until '1970-01-01'",
        "create role soon login password 'hers' valid until 'infinity'",
        "create role bare login",
    ] {
        c.send(text);
    }
    let mut proves = |role, password| ask::proves(&mut c.session, role, password).unwrap();
    assert!(proves("ana", "hers") && proves("soon", "hers"));
    let refused = [
        ("ana", "his"),
        ("ana", ""),
        ("shut", "hers"),
        ("late", "hers"),
        ("bare", ""),
        ("nobody", "hers"),
        ("nobody", ""),
    ];
    for (role, password) in refused {
        assert!(!proves(role, password), "{role} {password}");
    }
}
