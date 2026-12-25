//! Statements of the REST API and of the MCP server, which have no connection of the protocol (036 FR-013).

use core::net::{IpAddr, Ipv4Addr};
use std::rc::Rc;

use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_core::{Oid, SqlResult, states};
use teseladb_rel_session::ask::{self, Asker, Statement, Values};
use teseladb_rel_session::start::{Of, Proof, Site};
use teseladb_sqlwire::rel::auth::{CertNames, Given};
use teseladb_sqlwire::rel::hba::{self, Rule};

use crate::Deaf;
use crate::statements::Client;

/// A node with some rules, a directory with one password and an issuer whose tokens say of whom they are.
pub struct Ruled(pub &'static str);

impl Site for Ruled {
    fn rules(&self) -> Vec<Rule> {
        hba::parse(self.0, "rules").unwrap()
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
    fn check_directory(&self, _: &Rule, _: &str, password: &str) -> SqlResult<bool> {
        Ok(password == "of the directory")
    }
    fn check_token(&self, rule: &Rule, user: &str, token: &str) -> SqlResult<bool> {
        Ok(!rule.has_map() && token == format!("of {user}"))
    }
    fn asks_nobody(&self) -> bool {
        self.0.starts_with(INSECURE)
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
fn who_leaves_the_rows_for_later_is_idle_in_its_transaction() {
    let text = "select g from generate_series(1, 5) g";
    let mut c = Client::new();
    run(&mut c, text, &[], 2).unwrap();
    assert_eq!(ask::idle_limit(&mut c.session), None);

    let mut c = Client::new();
    run(&mut c, "set idle_in_transaction_session_timeout = '1min'", &[], 1).unwrap();
    run(&mut c, "set idle_session_timeout = '1s'", &[], 1).unwrap();
    let mut of = run(&mut c, text, &[], 2).unwrap();
    assert_eq!(ask::idle_limit(&mut c.session), Some(60_000_000));
    assert_eq!(next(&mut c, &mut of, 3, usize::MAX), ["1", "2", "3"]);
    assert_eq!(ask::idle_limit(&mut c.session), Some(60_000_000));

    // Its transaction ends before.
    let mut c = Client::new();
    run(&mut c, "set idle_in_transaction_session_timeout = '1h'", &[], 1).unwrap();
    run(&mut c, "set transaction_timeout = '1min'", &[], 1).unwrap();
    run(&mut c, text, &[], 2).unwrap();
    let left = ask::idle_limit(&mut c.session).unwrap();
    assert!((1..=60_000_000).contains(&left), "{left}");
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
fn who_asks_starts_as_its_role() {
    let mut c = Client::new();
    c.send("create role reader login");
    c.send("create role nobody");
    let enter = |user: &str, database: &str| {
        let mut c = c.another();
        let key = c.nodes.0[0].borrow_mut().enter(3, [7; 32], Deaf::default());
        let asker = Asker {
            user: user.into(),
            database: database.into(),
            settings: vec![("default_transaction_read_only".into(), "on".into())],
            address: Some((IpAddr::V4(Ipv4Addr::LOCALHOST), 9)),
            ..Asker::default()
        };
        let port = Rc::clone(&c.port);
        ask::enter(
            &mut c.session,
            &|| port.sent.take(),
            &Ruled("host all all all trust"),
            key,
            asker,
        )
        .map(|_| c)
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

/// Who asks from an address over TLS.
fn asks(user: &str, database: &str, address: &str) -> Asker {
    Asker {
        user: user.into(),
        database: database.into(),
        address: Some((address.parse().unwrap(), 9)),
        encrypted: true,
        ..Asker::default()
    }
}

/// With a certificate for a name.
fn certified(name: &str) -> Asker {
    let names = CertNames { common: Some(name.into()), whole: Some(format!("CN={name},O=x")) };
    Asker { certificate: Some(names), ..asks(name, PRODUCT_LOWER, HERE) }
}

fn password(text: &str) -> Given {
    Given::Password(text.into())
}

const HERE: &str = "10.1.2.3";
const THERE: &str = "192.0.2.1";

/// The rules that begin like this are of a node without security.
const INSECURE: &str = "# insecure";

/// Whether the rules let somebody in, or why not.
fn proves(
    c: &mut Client,
    rules: &'static str,
    asker: &Asker,
    given: &Given,
) -> Result<Proof, String> {
    let proved = ask::proves(&mut c.session, &Ruled(rules), asker, given, PRODUCT_LOWER).unwrap();
    proved.map_err(|e| match e.fields.detail {
        Some(detail) => format!("{}: {detail}", e.message),
        None => e.message,
    })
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
    let failed = |role: &str| format!("password authentication failed for user \"{role}\"");
    for method in ["scram-sha-256", "password", "md5"] {
        let rules: &'static str = format!("host all all all {method}").leak();
        let mut proves = |role: &str, given: &str| {
            let asker = asks(role, PRODUCT_LOWER, HERE);
            proves(&mut c, rules, &asker, &password(given)).map(drop)
        };
        assert_eq!((proves("ana", "hers"), proves("soon", "hers")), (Ok(()), Ok(())), "{method}");
        for (role, given, why) in [
            ("ana", "his", ""),
            ("ana", "", ""),
            ("late", "hers", ": User \"late\" has an expired password."),
            ("bare", "", ": User \"bare\" has no password assigned."),
            ("nobody", "hers", ": Role \"nobody\" does not exist."),
        ] {
            assert_eq!(proves(role, given), Err(failed(role) + why), "{method}");
        }
        assert_eq!(proves("shut", "hers"), Err("role \"shut\" is not permitted to log in".into()));
    }
}

#[test]
fn a_node_without_security_takes_whoever_says_which_role_it_is() {
    let mut c = Client::new();
    c.send("create role ana login password 'hers'");
    c.send("create role shut nologin");
    let mut proves = |rules, asker: &Asker, given: &Given| proves(&mut c, rules, asker, given);
    const OPEN: &str = "# insecure\nhost all all all trust";
    let ana = asks("ana", PRODUCT_LOWER, HERE);
    for given in ["hers", "his"] {
        assert!(proves(OPEN, &ana, &password(given)).is_ok(), "{given}");
        // With security the same rule and the same password are refused, as they always were.
        let refused = proves("host all all all trust", &ana, &password(given)).unwrap_err();
        assert_eq!(refused, "line 1 of pg_hba.conf asks user \"ana\" for another credential");
    }
    assert!(proves(OPEN, &ana, &Given::Token("of ana".into())).is_err());
    let shut = proves(OPEN, &asks("shut", PRODUCT_LOWER, HERE), &password("")).unwrap_err();
    assert_eq!(shut, "role \"shut\" is not permitted to log in");
    // A rule that asks for a password still does.
    const ASKS: &str = "# insecure\nhost all all all scram-sha-256";
    assert!(proves(ASKS, &ana, &password("his")).is_err());
    assert!(proves(ASKS, &ana, &password("hers")).is_ok());
}

#[test]
fn the_first_rule_that_fits_says_which_credential_is_good() {
    const RULES: &str = "hostssl all boss 10.0.0.0/8 scram-sha-256
host all boss all reject
hostssl all cared all cert
hostssl all whole all cert clientname=DN
hostssl all mapped all cert map=people
hostssl all paired all scram-sha-256 clientcert=verify-full
hostssl all walker all oauth issuer=\"https://i\" scope=\"s\"
hostssl all tracked all oauth issuer=\"https://i\" scope=\"s\" map=people
host all listed all ldap ldapserver=s ldapprefix=p
host all open all trust
hostssl kept keeper all scram-sha-256
";
    let mut c = Client::new();
    for name in [
        "boss", "cared", "whole", "mapped", "paired", "walker", "tracked", "listed", "open",
        "keeper",
    ] {
        let more = if name == "boss" { "superuser" } else { "" };
        c.send(&format!("create role {name} login {more} password 'known'"));
    }
    let known = password("known");
    let token = |of: &str| Given::Token(format!("of {of}"));
    let other = |line: i32, name: &str| {
        Err(format!("line {line} of pg_hba.conf asks user \"{name}\" for another credential"))
    };
    let at = |name: &str| asks(name, PRODUCT_LOWER, HERE);
    let mut proves = |asker: &Asker, given: &Given| proves(&mut c, RULES, asker, given).map(drop);

    assert_eq!(proves(&at("boss"), &known), Ok(()));
    let out = "pg_hba.conf rejects connection for host \"192.0.2.1\", user \"boss\", database";
    let refused = proves(&asks("boss", PRODUCT_LOWER, THERE), &known).unwrap_err();
    assert!(refused.starts_with(out), "{refused}");
    // The first rule is only for encrypted connections.
    let refused = proves(&Asker { encrypted: false, ..at("boss") }, &known).unwrap_err();
    assert!(refused.contains("rejects") && refused.ends_with("no encryption"), "{refused}");
    let refused = proves(&at("stranger"), &known).unwrap_err();
    assert!(refused.starts_with("no pg_hba.conf entry for host"), "{refused}");

    assert_eq!(proves(&certified("cared"), &Given::Certificate), Ok(()));
    let bad = |name: &str| Err(format!("certificate authentication failed for user \"{name}\""));
    for name in ["mapped", "whole"] {
        assert_eq!(proves(&certified(name), &Given::Certificate), bad(name));
    }
    let of_another = Asker { user: "cared".into(), ..certified("ana") };
    assert_eq!(proves(&of_another, &Given::Certificate), bad("cared"));
    assert_eq!(proves(&certified("cared"), &known), other(3, "cared"));
    let none = "connection requires a valid client certificate";
    assert_eq!(proves(&at("cared"), &known), Err(none.into()));
    assert_eq!(proves(&certified("paired"), &known), Ok(()));
    assert_eq!(proves(&at("paired"), &known), Err(none.into()));
    assert_eq!(proves(&certified("paired"), &Given::Certificate), other(6, "paired"));

    assert_eq!(proves(&at("walker"), &token("walker")), Ok(()));
    let failed = Err("OAuth bearer authentication failed for user \"walker\"".to_owned());
    assert_eq!(proves(&at("walker"), &token("ana")), failed);
    assert_eq!(proves(&at("walker"), &known), other(7, "walker"));
    let failed = Err("OAuth bearer authentication failed for user \"tracked\"".to_owned());
    assert_eq!(proves(&at("tracked"), &token("tracked")), failed);
    assert_eq!(proves(&at("boss"), &token("boss")), other(1, "boss"));

    assert_eq!(proves(&at("listed"), &password("of the directory")), Ok(()));
    let failed = Err("LDAP authentication failed for user \"listed\"".to_owned());
    assert_eq!(proves(&at("listed"), &known), failed);
    assert_eq!(proves(&at("listed"), &password("")), other(9, "listed"));
    // What comes with a credential is not let in without looking at it.
    assert_eq!(proves(&at("open"), &known), other(10, "open"));
    let refused = proves(&at("keeper"), &known).unwrap_err();
    assert!(refused.starts_with("no pg_hba.conf entry for host"), "{refused}");
}

#[test]
fn who_names_no_database_needs_the_rule_of_one_of_them() {
    const RULES: &str = "host kept keeper all scram-sha-256\nhost shut lost all scram-sha-256\n";
    let mut c = Client::new();
    for text in [
        "create role keeper login password 'known'",
        "create role lost login password 'known'",
        "create database shut allow_connections false",
        "create database kept",
    ] {
        c.send(text);
    }
    let known = password("known");
    let anywhere = |name: &str| asks(name, "", HERE);
    let proof = proves(&mut c, RULES, &anywhere("keeper"), &known).unwrap();
    assert!(proves(&mut c, RULES, &anywhere("keeper"), &password("other")).is_err());
    assert!(proves(&mut c, RULES, &anywhere("lost"), &known).is_err());
    // The statement still has to be in a database whose rule takes it.
    let enter = |rules: &'static str, database: &str, proof: Option<&Proof>| {
        let mut c = c.another();
        let key = c.nodes.0[0].borrow_mut().enter(3, [7; 32], Deaf::default());
        let asker = Asker { proof: proof.cloned(), ..asks("keeper", database, HERE) };
        let port = Rc::clone(&c.port);
        let entered = ask::enter(&mut c.session, &|| port.sent.take(), &Ruled(rules), key, asker);
        entered.map(drop).map_err(|e| (e.code, e.message))
    };
    assert_eq!(enter(RULES, "kept", Some(&proof)), Ok(()));
    let code = states::INVALID_AUTHORIZATION_SPECIFICATION;
    let (state, why) = enter(RULES, PRODUCT_LOWER, Some(&proof)).unwrap_err();
    assert!(state == code && why.starts_with("no pg_hba.conf entry"), "{why}");
    let asks = |line: i32| {
        let why = format!("line {line} of pg_hba.conf asks for a credential that did not come");
        Err((code, why))
    };
    assert_eq!(enter(RULES, "kept", None), asks(1));
    // Every rule that asks for the password of the role asks for the same.
    assert_eq!(
        enter("local all all trust\nhost all all all password", "kept", Some(&proof)),
        Ok(())
    );
    let of_directory = "host all all all ldap ldapserver=s ldapprefix=p";
    assert_eq!(enter(of_directory, "kept", Some(&proof)), asks(1));
    assert_eq!(enter("host all all all trust", "kept", Some(&proof)), asks(1));
    assert_eq!(enter("host all all all trust", "kept", None), Ok(()));
}

/// As the reference: the statement has its table, and what others do with the rest does not wait for it.
#[test]
fn a_statement_with_rows_left_holds_back_only_who_changes_its_table() {
    let mut c = Client::new();
    run(&mut c, "create table kept (n int)", &[], 1).unwrap();
    run(&mut c, "insert into kept select generate_series(1, 9)", &[], 1).unwrap();
    let mut of = run(&mut c, "select n from kept", &[], 2).unwrap();
    assert_eq!(next(&mut c, &mut of, 2, usize::MAX), ["1", "2"]);
    let mut other = c.another();
    other.send("set lock_timeout = '1s'; set statement_timeout = '3s'");
    let change = "alter table kept add m int";
    assert!(other.send(change).contains("ERROR: canceling statement due to lock timeout"));
    for name in ["one", "two", "three"] {
        assert_eq!(other.send(&format!("create schema {name}")), "[CREATE SCHEMA]\n");
        assert_eq!(other.send(&format!("create role {name}")), "[CREATE ROLE]\n");
    }
    assert_eq!(next(&mut c, &mut of, 9, usize::MAX), ["3", "4", "5", "6", "7", "8", "9"]);
    assert!(of.is_over());
    assert_eq!(other.send(change), "[ALTER TABLE]\n");
}
