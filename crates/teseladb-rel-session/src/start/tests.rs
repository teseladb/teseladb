use teseladb_rel_catalog::acl::{Acl, acl_default};
use teseladb_sqlwire::rel::cancel::{BackendId, LONG_KEY};
use teseladb_sqlwire::rel::password::build_secret;
use teseladb_sqlwire::rel::{PROTOCOL_3_0, frame::Frames};

use teseladb_rel_nodes::ObjectType;

use super::*;
use crate::testing::{self, TestPort, conversation::shown_all};

const NOW: i64 = 820_454_400_000_000;

struct Node {
    rules: &'static str,
}

impl Site for Node {
    fn rules(&self) -> Vec<Rule> {
        hba::parse(self.rules, "rules").expect("the rules")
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
    fn check_token(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
}

/// Adds a row to a catalog like another one with some columns changed.
fn like(s: &mut Session, catalog: Oid, oid: u32, changes: Vec<(i16, Option<Datum>)>) {
    let filter = [(1, Oid(oid).into())];
    let row = s.catalog().scan(s, catalog, &filter).expect("the rows").remove(0);
    let mut row = (*row).clone();
    for (column, value) in changes {
        row.0[column as usize - 1] = value;
    }
    s.catalog().insert(s, catalog, row).expect("a new row");
}

fn role(s: &mut Session, oid: u32, name: &str, mut changes: Vec<(i16, Option<Datum>)>) {
    changes.extend([
        (pg_authid::OID, Some(Oid(oid).into())),
        (pg_authid::ROLNAME, Some(Datum::text(name))),
    ]);
    if !changes.iter().any(|(c, _)| *c == pg_authid::ROLSUPER) {
        changes.push((pg_authid::ROLSUPER, Some(false.into())));
    }
    if !changes.iter().any(|(c, _)| *c == pg_authid::ROLREPLICATION) {
        changes.push((pg_authid::ROLREPLICATION, Some(false.into())));
    }
    like(s, pg_authid::AUTH_ID_RELATION_ID, 10, changes);
}

fn database(s: &mut Session, oid: u32, name: &str, mut changes: Vec<(i16, Option<Datum>)>) {
    changes.extend([
        (pg_database::OID, Some(Oid(oid).into())),
        (pg_database::DATNAME, Some(Datum::text(name))),
    ]);
    like(s, pg_database::DATABASE_RELATION_ID, 1, changes);
}

/// The roles and the databases the conversations were recorded with.
fn node() -> testing::Client {
    let mut table = teseladb_rel_core::FnTable::default();
    teseladb_rel_types::register(&mut table);
    teseladb_rel_catalog::register(&mut table);
    let mut client = testing::client_with(table);
    let s = &mut client.kit.session;
    (s.user, s.session_user, s.database) = (Oid::INVALID, Oid::INVALID, Oid::INVALID);
    crate::dispatch::install(s, testing::stages::stages());
    let owners = {
        let all = acl_default(ObjectType::ObjectDatabase, Oid(10)).expect("the privileges");
        Acl(all.0.into_iter().filter(|item| item.grantee.is_valid()).collect())
    };
    let owners = owners.to_datum().expect("an array");
    role(s, 20_001, "lane036_user", vec![]);
    role(s, 20_002, "lane036_nologin", vec![(pg_authid::ROLCANLOGIN, Some(false.into()))]);
    role(s, 20_003, "lane036_none", vec![(pg_authid::ROLCONNLIMIT, Some(0i32.into()))]);
    role(s, 20_004, "ref", vec![(pg_authid::ROLSUPER, Some(true.into()))]);
    database(s, 20_011, "lane036", vec![]);
    database(s, 20_012, "lane036_closed", vec![(pg_database::DATALLOWCONN, Some(false.into()))]);
    database(s, 20_013, "lane036_full", vec![(pg_database::DATCONNLIMIT, Some(0i32.into()))]);
    database(s, 20_014, "lane036_private", vec![(pg_database::DATACL, Some(owners))]);
    client
}

fn startup(line: &str) -> Startup {
    // The values can have spaces: a word without an equals sign goes on with the one before.
    let mut params: Vec<(String, String)> = Vec::new();
    for word in line.split(' ') {
        match (word.split_once('='), params.last_mut()) {
            (Some((name, value)), last)
                if last.as_ref().is_none_or(|(n, v)| n != "options" || !v.ends_with("-c")) =>
            {
                params.push((name.to_owned(), value.to_owned()));
            }
            (_, Some((_, value))) => {
                value.push(' ');
                value.push_str(word);
            }
            (_, None) => panic!("{line}"),
        }
    }
    let params: Vec<(&str, &str)> = params.iter().map(|(n, v)| (&**n, &**v)).collect();
    let mut frames = Frames::default();
    frames.push(&start::packet(PROTOCOL_3_0, &params));
    match start::Start::new(false).receive(&mut frames, &mut Vec::new()) {
        Ok(start::Step::Started(startup)) => *startup,
        other => panic!("{other:?}"),
    }
}

fn login(startup: Startup) -> Login {
    let key = CancelKey::new(BackendId::new(1, 1), startup.protocol, [7; LONG_KEY]);
    Login::new(startup, key)
}

fn told(s: &mut Session, port: &TestPort, e: &SqlError) -> Vec<String> {
    channel::of(s).unwrap().error(s, e).unwrap();
    channel::of(s).unwrap().flush(s).unwrap();
    shown_all(&port.sent.take())
}

/// The lines of the variables go in no order, and some values are of the machine.
fn comparable(lines: Vec<String>) -> Vec<String> {
    const OF_THE_MACHINE: [&str; 1] = ["< S TimeZone Europe/Madrid"];
    let mut lines: Vec<String> = lines
        .into_iter()
        .filter(|l| !OF_THE_MACHINE.contains(&&**l) && l != "< S TimeZone GMT" && l != "closed")
        .map(|l| l.replace("{product}", teseladb_names::rel::PRODUCT_LOWER))
        .collect();
    let (Some(from), Some(to)) = (
        lines.iter().position(|l| l.starts_with("< S")),
        lines.iter().rposition(|l| l.starts_with("< S")),
    ) else {
        return lines;
    };
    lines[from..=to].sort();
    lines
}

#[test]
fn a_client_comes_in_or_is_told_why_not() {
    let mut wrong = String::new();
    for conversation in include_str!("conversations.txt").trim_end().split("\n\n") {
        let mut lines = conversation.lines();
        let title = lines.next().expect("a title");
        let asked = lines.next().and_then(|l| l.strip_prefix("> ")).expect("what it asks");
        let expected = comparable(lines.map(|l| l.trim_end().to_owned()).collect());
        let mut c = node();
        let s = &mut c.kit.session;
        let client = Client { address: Some([127, 0, 0, 1].into()), ..Client::default() };
        let site = Node { rules: "host all all 127.0.0.1/32 trust" };
        let started = login(startup(asked)).begin(s, &site, client);
        let mut given = shown_all(&c.port.sent.take());
        match started {
            Ok(progress) => assert_eq!(progress, Progress::Ready),
            Err(e) => given.extend(told(s, &c.port, &e)),
        }
        let given: Vec<String> = given.iter().map(|l| format!("< {}", l.trim_end())).collect();
        let given = comparable(given);
        if given != expected {
            wrong +=
                &format!("{title}\n{}\n  and not\n{}\n\n", given.join("\n"), expected.join("\n"));
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

fn password(text: &str) -> Message {
    Message { tag: tag::AUTH, body: [text.as_bytes(), &[0]].concat() }
}

fn with_secret(until: Option<i64>) -> testing::Client {
    let mut c = node();
    let secret = Datum::text(build_secret("open", b"0123456789abcdef", 4096));
    let until = until.map(Datum::from);
    let changes = vec![(pg_authid::ROLPASSWORD, Some(secret)), (pg_authid::ROLVALIDUNTIL, until)];
    role(&mut c.kit.session, 20_005, "keeper", changes);
    c.port.now.set(NOW);
    c
}

fn try_password(c: &mut testing::Client, text: &str) -> Result<Vec<String>, SqlError> {
    let s = &mut c.kit.session;
    let site = Node { rules: "host all all all password" };
    let address = Some([127, 0, 0, 1].into());
    let server = Some(([10, 0, 0, 2], 5432).into());
    let client = Client { address, port: 4_000, server, ..Client::default() };
    let mut login = login(startup("user=keeper database=lane036"));
    assert_eq!(login.begin(s, &site, client)?, Progress::Wait);
    let ends = *s.slot::<Connection>();
    assert_eq!(ends.client, Some((Inet::v4([127, 0, 0, 1]), 4_000)));
    assert_eq!(ends.server, Some((Inet::v4([10, 0, 0, 2]), 5432)));
    assert_eq!(shown_all(&c.port.sent.take()), ["R 3"]);
    assert_eq!(login.answer(s, &site, &password(text))?, Progress::Ready);
    Ok(shown_all(&c.port.sent.take()))
}

#[test]
fn a_password_is_asked_for_and_only_the_log_knows_why_it_is_not_good() {
    let mut c = with_secret(None);
    assert_eq!(try_password(&mut c, "open").expect("it is the one")[0], "R 0");
    let failed = "password authentication failed for user \"keeper\"";
    let mut c = with_secret(None);
    assert_eq!(try_password(&mut c, "shut").expect_err("it is another").message, failed);
    let mut c = with_secret(Some(NOW - 1));
    let e = try_password(&mut c, "open").expect_err("it expired");
    assert_eq!((e.message.as_str(), e.fields.detail.as_deref()), (failed, None));
    let logged = c.port.logged.borrow();
    assert_eq!(logged.last().unwrap().message, "User \"keeper\" has an expired password.");
}

#[test]
fn a_password_that_ends_soon_is_told() {
    for (left, words) in [
        (3 * DAY + 5, "3 days"),
        (DAY, "1 day"),
        (2 * HOUR, "2 hours"),
        (61, "1 minute"),
        (59, "less than 1 minute"),
    ] {
        let mut c = with_secret(Some(NOW + left * MICROS));
        let answers = try_password(&mut c, "open").expect("it is good yet");
        let expected = format!(
            "N WARNING 01000 role password will expire soon | The password for role \"keeper\" will expire in {words}."
        );
        assert_eq!(answers[1], expected);
    }
    let mut c = with_secret(Some(NOW + 8 * DAY * MICROS));
    assert!(try_password(&mut c, "open").expect("it is good")[1].starts_with('S'));
}

#[test]
fn an_answer_of_another_kind_ends_the_start() {
    let mut c = with_secret(None);
    let s = &mut c.kit.session;
    let site = Node { rules: "host all all all password" };
    let client = Client { address: Some([127, 0, 0, 1].into()), ..Client::default() };
    let mut login = login(startup("user=keeper database=lane036"));
    login.begin(s, &site, client).expect("it is asked");
    let m = Message { tag: tag::QUERY, body: vec![0] };
    let e = login.answer(s, &site, &m).expect_err("it is a statement");
    assert_eq!(e.message, "expected password response, got message type 81");
    assert_eq!(e.severity, Severity::Fatal);
}

#[test]
fn what_is_known_of_the_client_is_left_for_who_connects_in_its_name() {
    let mut c = node();
    let s = &mut c.kit.session;
    let site = Node { rules: "host all all all trust" };
    let from = Client { address: Some([192, 0, 2, 1].into()), ..Client::default() };
    let mut login = login(startup("user=lane036_user database=lane036"));
    assert_eq!(login.begin(s, &site, from).unwrap(), Progress::Ready);
    let started = s.env().now() / 1_000_000 + 946_684_800;
    let served = s.slot::<Served>().clone();
    assert_eq!(served.user.as_deref(), Some("lane036_user"));
    assert_eq!((served.pid, served.started), (BackendId::new(1, 1).0, started));
    assert_eq!(served.scram, None);
}
