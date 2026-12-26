//! Statements as a client sends them, through every stage, over the ranges in memory.

use std::cell::RefCell;
use std::fmt::Write;
use std::rc::Rc;

use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_catalog::lease::{Host, Notices};
use teseladb_rel_core::session::SystemUser;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_session::background;
use teseladb_rel_session::channel::Port;
use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_rel_session::node::{self, Activity, Answer, Ask, Peers, Sessions};
use teseladb_rel_session::wiring::Core;
use teseladb_rel_session::{guc, portal};
use teseladb_rel_txn::xact::block;
use teseladb_sqlwire::rel::frame::Message;

use crate::cluster::TestCluster;
use crate::core::{Coming, Mute, core_of};
use crate::{Deaf, Nodes};

/// A connection to a cluster made for it.
pub struct Client {
    pub session: Session,
    pub port: Rc<Mute>,
    pub core: Rc<Core>,
    pub cluster: Rc<TestCluster>,
    pub nodes: Nodes,
}

impl Client {
    pub fn new() -> Client {
        Client::with(&[])
    }

    /// One to a cluster with some settings.
    pub fn with(settings: &[(&str, &str)]) -> Client {
        let settings: Vec<_> =
            settings.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
        let (cluster, initial) = (TestCluster::new(), initial().expect("the catalogs"));
        let nodes = Nodes::new();
        let core = Rc::new(core_of(&cluster, &initial, &nodes));
        core.found(&initial, cluster.clone(), Mute::new()).expect("made");
        Client::of(core, cluster, nodes, (Oid(5), settings), &[])
    }

    /// Another one to the same node.
    pub fn another(&self) -> Client {
        self.inside(self.session.database)
    }

    /// Another one to the same node, in a database.
    pub fn inside(&self, database: Oid) -> Client {
        self.joined(database, &[])
    }

    /// Another one to the same node, that asks for the values of some variables as it connects.
    pub fn asking(&self, asked: &[(String, String)]) -> Client {
        self.joined(self.session.database, asked)
    }

    /// One to the second node of the cluster, which has its own memory.
    pub fn elsewhere(&self) -> Client {
        self.in_node(2)
    }

    /// One to a node of the cluster other than the first, as if it had just started.
    pub fn in_node(&self, number: usize) -> Client {
        let initial = initial().expect("the catalogs");
        let nodes = self.nodes.at(number - 1);
        let cluster = self.cluster.afar();
        let core = Rc::new(core_of(&cluster, &initial, &nodes));
        let place = (self.session.database, self.port.settings.borrow().clone());
        Client::of(core, cluster, nodes, place, &[])
    }

    fn joined(&self, database: Oid, asked: &[(String, String)]) -> Client {
        let place = (database, self.port.settings.borrow().clone());
        Client::of(self.core.clone(), self.cluster.clone(), self.nodes.clone(), place, asked)
    }

    fn of(
        core: Rc<Core>,
        cluster: Rc<TestCluster>,
        nodes: Nodes,
        (database, settings): (Oid, Vec<(String, String)>),
        asked: &[(String, String)],
    ) -> Client {
        let mut c = Client::outside(core, cluster, nodes, settings);
        let (backend, node) = (c.port.backend(), &c.nodes.0[c.nodes.1]);
        node.borrow_mut().note(backend, |a| (a.user, a.database) = (Oid(10), database));
        let session = &mut c.session;
        session.database = database;
        // As a connection starts, in a transaction of its own.
        block::start_transaction_command(session).expect("a transaction");
        guc::start(session, teseladb_names::rel::PRODUCT_LOWER, asked).expect("the settings");
        block::commit_transaction_command(session).expect("its end");
        c.port.sent.take();
        c
    }

    /// One that did not say yet who it is nor its database.
    fn outside(
        core: Rc<Core>,
        cluster: Rc<TestCluster>,
        nodes: Nodes,
        settings: Vec<(String, String)>,
    ) -> Client {
        let key = nodes.0[nodes.1].borrow_mut().enter(3, [7; 32], Deaf::default());
        // Its locks are its own.
        let cluster = cluster.seat();
        cluster.sit(nodes.1 as u64 + 1);
        let port = Mute::numbered(key.backend.0);
        *port.settings.borrow_mut() = settings;
        let (session, _) = core.session(cluster.clone(), port.clone());
        Client { session, port, core, cluster, nodes }
    }

    /// Another one to the same core, which did not start yet.
    pub fn arriving(&self) -> Client {
        let settings = self.port.settings.borrow().clone();
        Client::outside(self.core.clone(), self.cluster.clone(), self.nodes.clone(), settings)
    }

    /// The number of its session.
    pub fn backend(&self) -> i32 {
        self.port.backend()
    }

    /// What it was sent since the last time.
    pub fn sent(&self) -> Vec<u8> {
        self.port.sent.take()
    }

    /// The same, a line for each message.
    pub fn heard(&self) -> String {
        shown(&self.sent())
    }

    /// Sends a text and gives what comes back, a line for each message.
    pub fn send(&mut self, text: &str) -> String {
        self.message(b'Q', &[text.as_bytes(), b"\0"].concat())
    }

    /// Sends a text that ends the connection and gives what comes back.
    pub fn last(&mut self, text: &str) -> String {
        let body = [text.as_bytes(), b"\0"].concat();
        let flow = dispatch::handle(&mut self.session, &Message { tag: b'Q', body });
        assert_eq!(flow, Flow::End, "{text}");
        shown(&self.port.sent.take())
    }

    /// Sends a message and gives what comes back.
    pub fn message(&mut self, tag: u8, body: &[u8]) -> String {
        let flow = dispatch::handle(&mut self.session, &Message { tag, body: body.to_vec() });
        assert_eq!(flow, Flow::Next, "{}", text(body));
        shown(&self.port.sent.take())
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The messages of the server: the names of the columns, the rows, the tags and the errors.
fn shown(mut bytes: &[u8]) -> String {
    let mut out = String::new();
    while let [tag, a, b, c, d, rest @ ..] = bytes {
        let length = u32::from_be_bytes([*a, *b, *c, *d]) as usize - 4;
        let (body, rest) = rest.split_at(length);
        bytes = rest;
        match tag {
            b'T' | b'D' => {
                let mut values = Vec::new();
                let mut at = 2;
                while at < body.len() {
                    if *tag == b'T' {
                        let end = at + body[at..].iter().position(|b| *b == 0).unwrap();
                        values.push(text(&body[at..end]));
                        at = end + 19;
                        continue;
                    }
                    let length = i32::from_be_bytes(body[at..at + 4].try_into().unwrap());
                    at += 4;
                    values.push(match usize::try_from(length) {
                        Ok(length) => text(&body[at..at + length]),
                        Err(_) => "null".into(),
                    });
                    at += usize::try_from(length).unwrap_or(0);
                }
                writeln!(out, "{}", values.join("|")).unwrap();
            }
            b'C' => writeln!(out, "[{}]", text(&body[..length - 1])).unwrap(),
            b'A' => writeln!(out, "heard {}", text(&body[4..]).replace('\0', " ")).unwrap(),
            b'E' | b'N' => {
                let fields: Vec<_> = body.split(|b| *b == 0).filter(|f| !f.is_empty()).collect();
                let of = |k: u8| fields.iter().find(|f| f[0] == k).map(|f| text(&f[1..]));
                let detail = of(b'D').map(|d| format!(" ({d})")).unwrap_or_default();
                let (level, message) = (of(b'S').unwrap(), of(b'M').unwrap());
                writeln!(out, "{level}: {message}{detail}").unwrap();
            }
            _ => {}
        }
    }
    out
}

/// Leaves something for when the session waits for another.
pub fn when_it_waits(cluster: &Rc<TestCluster>, run: impl FnOnce() + 'static) {
    const LOOK_MS: u64 = 20;
    let again = cluster.clone();
    cluster.later(
        LOOK_MS,
        move || {
            if again.is_waiting() { run() } else { when_it_waits(&again, run) }
        },
    );
}

#[test]
fn a_notice_is_sent_before_the_statement_waits() {
    let mut c = Client::new();
    c.send("create table t (a int, b text)");
    c.send("insert into t values (1, 'a')");
    c.send("create table e (a int); create table \"\u{e9}\" (a int)");
    for (encoding, word) in [("utf8", "\u{e9}"), ("latin1", "e"), ("latin1", "\u{e9}")] {
        let mut other = c.another();
        other.send("begin");
        assert_eq!(other.send("update t set b = 'b'"), "[UPDATE 1]\n");
        assert_eq!(c.send(&format!("set client_encoding = {encoding}")), "[SET]\n");
        let while_waiting = Rc::new(RefCell::new(Vec::new()));
        let (seen, port) = (while_waiting.clone(), c.port.clone());
        when_it_waits(&c.cluster, move || {
            seen.borrow_mut().append(&mut port.sent.borrow_mut());
            other.send("commit");
        });
        let make = format!("create table if not exists \"{word}\" (a int)");
        let text = format!("{make}; update t set b = 'c'; {make}");
        let after = c.port.clone();
        let body = match encoding {
            "latin1" => text.chars().map(|c| c as u8).chain([0]).collect(),
            _ => [text.as_bytes(), b"\0"].concat(),
        };
        let flow = dispatch::handle(&mut c.session, &Message { tag: b'Q', body });
        assert_eq!(flow, Flow::Next);
        let word = if encoding == "latin1" && word != "e" { "\u{fffd}" } else { word };
        let notice = format!("NOTICE: relation \"{word}\" already exists, skipping\n");
        // The tag of the first statement waits for more, or for the end.
        assert_eq!(shown(&while_waiting.take()), notice);
        let rest = format!("[CREATE TABLE]\n[UPDATE 1]\n{notice}[CREATE TABLE]\n");
        assert_eq!(shown(&after.sent.take()), rest);
    }
}

#[test]
fn a_query_goes_through_every_stage() {
    let mut c = Client::new();
    assert_eq!(c.send("select 1 + 2 as n, 'a' || 'b'"), "n|?column?\n3|ab\n[SELECT 1]\n");
    assert_eq!(
        c.send("select relname from pg_class where relname = 'pg_class'"),
        "relname\npg_class\n[SELECT 1]\n"
    );
    assert_eq!(c.send("select 1/0"), "ERROR: division by zero\n");
}

#[test]
fn the_columns_are_told_once_for_each_statement() {
    let mut c = Client::new();
    let texts = [
        ("select relname from pg_class where relname in ('pg_class', 'pg_type')", 1),
        ("select relname from pg_class where relname = 'none'", 1),
        ("select 1 as told; select 2 as told", 2),
        ("show work_mem", 1),
    ];
    for (text, times) in texts {
        let body = [text.as_bytes(), b"\0"].concat();
        assert_eq!(dispatch::handle(&mut c.session, &Message { tag: b'Q', body }), Flow::Next);
        let sent = c.port.sent.take();
        let (mut at, mut told) = (0, 0);
        while at < sent.len() {
            told += usize::from(sent[at] == b'T');
            at += 1 + u32::from_be_bytes(sent[at + 1..at + 5].try_into().unwrap()) as usize;
        }
        assert_eq!(told, times, "{text}");
    }
}

#[test]
fn the_catalogs_are_read_with_joins_groups_and_cursors() {
    let mut c = Client::new();
    let by_kind = "select n.nspname, count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace \
                   where c.relkind = 'r' and c.relname = 'pg_class' group by 1 order by 1";
    assert_eq!(c.send(by_kind), "nspname|count\npg_catalog|1\n[SELECT 1]\n");
    assert_eq!(c.send("begin"), "[BEGIN]\n");
    let declared = c.send(
        "declare c cursor for select typname from pg_type where typlen = 1 order by typname desc",
    );
    assert_eq!(declared, "[DECLARE CURSOR]\n");
    assert_eq!(c.send("fetch 2 from c"), "typname\nchar\nbool\n[FETCH 2]\n");
    assert_eq!(c.send("fetch 2 from c"), "typname\n[FETCH 0]\n");
    assert_eq!(c.send("commit"), "[COMMIT]\n");
}

#[test]
fn prepared_statements_take_their_values() {
    let mut c = Client::new();
    let made = c.send("prepare p (oid, int) as select typname, $2 + 1 from pg_type where oid = $1");
    assert_eq!(made, "[PREPARE]\n");
    assert_eq!(c.send("execute p('23', 23)"), "typname|?column?\nint4|24\n[SELECT 1]\n");
    assert_eq!(c.send("execute p('25', 25)"), "typname|?column?\ntext|26\n[SELECT 1]\n");
}

#[test]
fn the_values_of_execute_are_of_the_types_of_the_statement() {
    let mut c = Client::new();
    c.send("prepare p (oid, int) as select typname, $2 + 1 from pg_type where oid = $1");
    let cases = [
        (
            "execute p('23')",
            "wrong number of parameters for prepared statement \"p\" (Expected 2 parameters but got 1.)",
        ),
        (
            "execute p('23', now())",
            "parameter $2 of type timestamp with time zone cannot be coerced to the expected type integer",
        ),
        ("execute p('23', 'x')", "invalid input syntax for type integer: \"x\""),
        ("execute p('23', (select 1))", "cannot use subquery in EXECUTE parameter"),
    ];
    for (text, message) in cases {
        assert_eq!(c.send(text), format!("ERROR: {message}\n"));
    }
    assert_eq!(c.send("execute p('23', 2.6)"), "typname|?column?\nint4|4\n[SELECT 1]\n");
}

#[test]
fn a_change_of_the_current_row_needs_a_cursor_on_one() {
    let mut c = Client::new();
    let namespace = Oid(2615);
    let row = |c: &mut Client, name: &str| {
        let row = portal::current_row(&mut c.session, name, namespace);
        row.map(|row| row.is_some()).map_err(|e| format!("{} {}", e.code.as_str(), e.message))
    };
    let missing = "34000 cursor \"c\" does not exist".to_owned();
    assert_eq!(row(&mut c, "c"), Err(missing));
    c.send("begin");
    c.send("declare c cursor for select oid from pg_namespace where nspname = 'public'");
    let unplaced = "24000 cursor \"c\" is not positioned on a row".to_owned();
    assert_eq!(row(&mut c, "c"), Err(unplaced));
    assert_eq!(c.send("fetch c"), "oid\n2200\n[FETCH 1]\n");
    assert_eq!(row(&mut c, "c"), Ok(true));
    c.send("declare h cursor with hold for select oid from pg_namespace");
    c.send("commit");
    let held = "24000 cursor \"h\" is held from a previous transaction".to_owned();
    assert_eq!(row(&mut c, "h"), Err(held));
}

#[test]
fn the_commands_of_the_tables_know_where_they_are() {
    let mut c = Client::new();
    assert_eq!(c.send("analyze pg_namespace"), "[ANALYZE]\n");
    c.send("begin");
    let inside = "ERROR: VACUUM cannot run inside a transaction block\n";
    assert_eq!(c.send("vacuum pg_namespace"), inside);
}

#[test]
fn a_table_is_made_filled_changed_and_read() {
    let mut c = Client::new();
    let cases = [
        ("create table t (a int primary key, b text, c numeric(5,2))", "[CREATE TABLE]\n"),
        (
            "insert into t values (1, 'one', 1.5), (2, 'two', null), (3)",
            "ERROR: VALUES lists must all be the same length\n",
        ),
        ("insert into t values (1, 'one', 1.5), (2, 'two', null)", "[INSERT 0 2]\n"),
        ("insert into t (a) values (3)", "[INSERT 0 1]\n"),
        ("select * from t order by a", "a|b|c\n1|one|1.50\n2|two|null\n3|null|null\n[SELECT 3]\n"),
        (
            "insert into t values (1, 'again')",
            "ERROR: duplicate key value violates unique constraint \"t_pkey\" (Key (a)=(1) already exists.)\n",
        ),
        (
            "update t set b = b || '!', c = c + 1 where a <= 2 returning a, b, c",
            "a|b|c\n1|one!|2.50\n2|two!|null\n[UPDATE 2]\n",
        ),
        ("delete from t where a = 3", "[DELETE 1]\n"),
        ("select count(*), sum(c), max(b) from t", "count|sum|max\n2|2.50|two!\n[SELECT 1]\n"),
        ("create index t_b on t (b)", "[CREATE INDEX]\n"),
        ("select a from t where b = 'two!'", "a\n2\n[SELECT 1]\n"),
    ];
    for (text, expected) in cases {
        assert_eq!(c.send(text), expected, "{text}");
    }
}

#[test]
fn a_returning_reads_the_row_that_was_written() {
    let mut c = Client::new();
    c.send("create table t (a int primary key, b int)");
    c.send("insert into t values (1, 10), (2, 20), (3, null)");
    let cases = [
        (
            "update t set b = b + 1 returning a, b + 1 as n, b, old.b + 1 as o",
            "a|n|b|o\n1|12|11|11\n2|22|21|21\n3|null|null|null\n[UPDATE 3]\n",
        ),
        (
            "update t set b = b + 1 from (values (1, 5), (2, 6)) v(x, y) where a = v.x \
             returning b + 1 as n, v.y + 1 as y",
            "n|y\n13|6\n23|7\n[UPDATE 2]\n",
        ),
        (
            "merge into t using (values (1, 5), (4, 6)) v(x, y) on a = v.x when matched then \
             update set b = b + v.y when not matched then insert values (v.x, v.y) \
             returning merge_action() as m, b + v.y as n, v.y",
            "m|n|y\nUPDATE|22|5\nINSERT|12|6\n[MERGE 2]\n",
        ),
        (
            "insert into t values (1, 7) on conflict (a) do update set b = t.b + excluded.b \
             returning b + 1 as n",
            "n\n25\n[INSERT 0 1]\n",
        ),
        ("select b, count(*) from t group by b, a having a = 1", "b|count\n24|1\n[SELECT 1]\n"),
    ];
    for (text, expected) in cases {
        assert_eq!(c.send(text), expected, "{text}");
    }
}

#[test]
fn a_view_whose_rows_are_not_those_of_its_tables_is_not_locked() {
    let mut c = Client::new();
    c.send("create table t (a int primary key, b int)");
    let cases = [
        ("select b, count(*) from t group by b", "update", "GROUP BY clause"),
        ("select distinct b from t", "share", "DISTINCT clause"),
        ("select sum(b) as s from t", "no key update", "aggregate functions"),
        ("select a, sum(b) over () as s from t", "key share", "window functions"),
        (
            "select generate_series(1, 2) as g from t",
            "update",
            "set-returning functions in the target list",
        ),
        ("select 1 as one from t having true", "update", "HAVING clause"),
    ];
    for (query, strength, what) in cases {
        c.send(&format!("create view v as {query}"));
        let expected =
            format!("ERROR: FOR {} is not allowed with {what}\n", strength.to_uppercase());
        assert_eq!(c.send(&format!("select * from v for {strength}")), expected, "{query}");
        assert_eq!(c.send("drop view v"), "[DROP VIEW]\n");
    }
}

#[test]
fn a_savepoint_takes_away_only_what_came_after_it() {
    let mut c = Client::new();
    c.send("create table t (a int primary key)");
    for text in ["begin", "insert into t values (4)", "savepoint s", "insert into t values (5)"] {
        assert!(!c.send(text).contains("ERROR"), "{text}");
    }
    assert_eq!(c.send("rollback to s"), "[ROLLBACK]\n");
    assert_eq!(c.send("commit"), "[COMMIT]\n");
    assert_eq!(c.send("select a from t"), "a\n4\n[SELECT 1]\n");
}

#[test]
fn the_rows_of_a_table_change_in_transactions() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| assert_eq!(c.send(text), answer, "{text}");
    check("create table t (a int primary key, b text, c numeric(5,2))", "[CREATE TABLE]\n");
    check("insert into t values (1, 'one', 1.5), (2, 'two', null)", "[INSERT 0 2]\n");
    check(
        "insert into t values (1, 'again')",
        "ERROR: duplicate key value violates unique constraint \"t_pkey\" (Key (a)=(1) already exists.)\n",
    );
    check(
        "update t set b = b || '!', c = c + 1 returning a, b, c",
        "a|b|c\n1|one!|2.50\n2|two!|null\n[UPDATE 2]\n",
    );
    check("create index t_b on t (b)", "[CREATE INDEX]\n");
    check("begin", "[BEGIN]\n");
    check("insert into t values (4, 'four', 4)", "[INSERT 0 1]\n");
    check("savepoint s", "[SAVEPOINT]\n");
    check("delete from t", "[DELETE 3]\n");
    check("rollback to s", "[ROLLBACK]\n");
    check("commit", "[COMMIT]\n");
    check("select a from t order by b desc", "a\n2\n1\n4\n[SELECT 3]\n");
    check("vacuum t", "[VACUUM]\n");
}

#[test]
fn a_view_is_rewritten() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| assert_eq!(c.send(text), answer, "{text}");
    check("create table t (id int primary key, v text)", "[CREATE TABLE]\n");
    check("create view big as select id, upper(v) as u from t where id > 1", "[CREATE VIEW]\n");
    check("insert into t values (1, 'one'), (2, 'two')", "[INSERT 0 2]\n");
    check("update t set v = 'dos' where id = 2", "[UPDATE 1]\n");
    check("select * from big", "id|u\n2|DOS\n[SELECT 1]\n");
}

#[test]
fn the_privileges_of_a_setting_need_one_that_can_be() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| assert_eq!(c.send(text), answer, "{text}");
    check("grant set on parameter work_mem to public", "[GRANT]\n");
    check("grant set on parameter none.such to public", "[GRANT]\n");
    check(
        "grant set on parameter nosuch to public",
        "ERROR: unrecognized configuration parameter \"nosuch\"\n",
    );
    check(
        "grant set on parameter \"a b.c\" to public",
        "ERROR: invalid configuration parameter name \"a b.c\" (Custom parameter names must be two or more simple identifiers separated by dots.)\n",
    );
    check(
        "select parname from pg_parameter_acl order by 1",
        "parname\nnone.such\nwork_mem\n[SELECT 2]\n",
    );
}

#[test]
fn a_published_table_says_which_row_changes() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| assert_eq!(c.send(text), answer, "{text}");
    check("create table t (id int, v text)", "[CREATE TABLE]\n");
    check("create publication p for table t", "[CREATE PUBLICATION]\n");
    check("insert into t values (1, 'one')", "[INSERT 0 1]\n");
    check(
        "update t set v = 'x'",
        "ERROR: cannot update table \"t\" because it does not have a replica identity and publishes updates\n",
    );
    check("alter table t add primary key (id)", "[ALTER TABLE]\n");
    check("update t set v = 'x'", "[UPDATE 1]\n");
}

#[test]
fn a_temporary_table_is_empty_after_each_transaction() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| assert_eq!(c.send(text), answer, "{text}");
    check("create temp table t (a int) on commit delete rows", "[CREATE TABLE]\n");
    check("begin", "[BEGIN]\n");
    check("insert into t values (1)", "[INSERT 0 1]\n");
    check("select a from t", "a\n1\n[SELECT 1]\n");
    check("commit", "[COMMIT]\n");
    check("select a from t", "a\n[SELECT 0]\n");
    check("begin", "[BEGIN]\n");
    check("create temp table u (a int) on commit drop", "[CREATE TABLE]\n");
    check("commit", "[COMMIT]\n");
    check("select a from u", "ERROR: relation \"u\" does not exist\n");
}

#[test]
fn a_table_that_changed_much_is_analyzed_by_the_node() {
    let mut c = Client::new();
    let rows = "select reltuples from pg_class where relname = 'much'";
    c.send("create table much (a int); create table little (a int)");
    c.send("insert into much select generate_series(1, 100); insert into little values (1)");
    assert_eq!(c.send(rows), "reltuples\n-1\n[SELECT 1]\n");
    let mut session = || Ok(c.core.session(c.cluster.clone(), Mute::new()).0);
    let (errors, nap) = background::analyze(&mut session, &|_| true).expect("the databases");
    assert_eq!((errors, nap), (Vec::new(), background::NAP));
    assert_eq!(c.send(rows), "reltuples\n100\n[SELECT 1]\n");
    let little = c.send("select reltuples from pg_class where relname = 'little'");
    assert_eq!(little, "reltuples\n-1\n[SELECT 1]\n");
    // The node is told of it although no client did it.
    let told = "select n_live_tup, n_mod_since_analyze, analyze_count, autoanalyze_count, \
                last_autoanalyze is null as never from pg_stat_user_tables where relname = 'much'";
    let names = "n_live_tup|n_mod_since_analyze|analyze_count|autoanalyze_count|never";
    assert_eq!(c.send(told), format!("{names}\n100|0|0|1|f\n[SELECT 1]\n"));
}

#[test]
fn the_catalogs_of_a_new_cluster_are_analyzed_when_it_is_made() {
    let mut c = Client::new();
    let left = "select relname from pg_class where relkind = 'r' and reltuples < 0";
    let counted = "select reltuples = (select count(*) from pg_proc) as counted from pg_class where relname = 'pg_proc'";
    let known = "select count(*) from pg_stats where tablename = 'pg_proc' and attname = 'proname'";
    for database in [1, 4, 5] {
        let mut c = c.inside(Oid(database));
        assert_eq!(c.send(left), "relname\npg_statistic\n[SELECT 1]\n", "{database}");
        assert_eq!(c.send(counted), "counted\nt\n[SELECT 1]\n", "{database}");
        assert_eq!(c.send(known), "count\n1\n[SELECT 1]\n", "{database}");
    }
    // What is worked out of the rows in memory is what comes out of the ranges.
    let sizes = "select sum(relpages) from pg_class where relkind in ('r', 'i') and relname <> 'pg_statistic'";
    let total = |said: String| -> f64 { said.lines().nth(1).unwrap().parse().unwrap() };
    let before = total(c.send(sizes));
    c.send("analyze");
    let after = total(c.send(sizes));
    assert!((after / before - 1.0).abs() < 0.1, "{before} pages, and then {after}");
}

/// What a node does by itself once it starts, with nothing changed: it looks at what it has and analyzes nothing.
#[test]
fn a_new_cluster_leaves_no_work_for_later() {
    let mut c = Client::new();
    let stamp = "select string_agg(xmin::text, ',' order by oid) from pg_class";
    let before = c.send(stamp);
    c.cluster.reads();
    let mut session = || Ok(c.core.session(c.cluster.clone(), Mute::new()).0);
    let done = background::analyze(&mut session, &|_| true).expect("the databases");
    let asked = c.cluster.reads().len();
    assert_eq!(done, (Vec::new(), background::NAP));
    assert_eq!(c.send(stamp), before);
    assert!(asked <= 50, "{asked} reads");
}

/// The requests of a round of the background work of a node, by kind, from a node that did not make the changes.
fn round(far: &Client) -> Vec<(&'static str, usize)> {
    far.cluster.heard();
    let mut session = || Ok(far.core.session(far.cluster.clone(), Mute::new()).0);
    let (errors, _) = background::analyze(&mut session, &|_| true).expect("the databases");
    assert_eq!(errors, []);
    let mut kinds = std::collections::BTreeMap::new();
    for (kind, _) in far.cluster.heard() {
        *kinds.entry(kind).or_insert(0) += 1;
    }
    kinds.into_iter().collect()
}

/// What a round costs does not depend on how many tables there are, nor on a change of the schema.
#[test]
fn a_round_asks_nothing_of_a_table_that_did_not_change() {
    let mut c = Client::new();
    let far = c.elsewhere();
    let first = round(&far);
    let asked: usize = first.iter().map(|(_, n)| n).sum();
    assert!(asked <= 45, "{first:?}");
    let few =
        ["insert into t0 values (1, 1)", "create index on t1 (b)", "alter table t2 add c int"];
    for n in 0..20 {
        c.send(&format!("create table t{n} (a int primary key, b int)"));
    }
    // A catalog that changed almost enough to be analyzed is asked how much it did.
    c.send("analyze");
    assert_eq!(round(&far), first);
    for change in few {
        c.send(change);
        assert_eq!(round(&far), first, "{change}");
    }
}

/// To look at how much a table changed is not a change.
#[test]
fn a_table_that_nobody_changes_is_never_analyzed() {
    let mut c = Client::new();
    c.send("create table still (a int); insert into still values (1)");
    let far = c.elsewhere();
    for _ in 0..60 {
        round(&far);
    }
    let rows = "select reltuples from pg_class where relname = 'still'";
    assert_eq!(c.send(rows), "reltuples\n-1\n[SELECT 1]\n");
}

/// A database is a copy of its template, with the statistics that this one has.
#[test]
fn a_new_database_has_the_statistics_of_its_template() {
    let mut c = Client::new();
    assert_eq!(c.send("create database other"), "[CREATE DATABASE]\n");
    let made = c.send("select oid from pg_database where datname = 'other'");
    let mut other = c.inside(Oid(made.lines().nth(1).unwrap().parse().unwrap()));
    let left = "select relname from pg_class where relkind = 'r' and reltuples < 0";
    assert_eq!(other.send(left), "relname\npg_statistic\n[SELECT 1]\n");
    let known = "select count(*) from pg_stats where tablename = 'pg_proc' and attname = 'proname'";
    assert_eq!(other.send(known), "count\n1\n[SELECT 1]\n");
}

/// Three nodes that look after a cluster do the work of one, whatever each of them has.
#[test]
fn the_nodes_share_the_work_of_the_databases() {
    let mut c = Client::new();
    let work = |c: &Client, node: Option<u32>| {
        let mut session = || Ok(c.core.session(c.cluster.clone(), Mute::new()).0);
        let is_mine = |database: Oid| node.is_none_or(|n| database.0 % 3 == n);
        let (errors, _) = background::analyze(&mut session, &is_mine).expect("the databases");
        assert_eq!(errors, []);
        c.cluster.reads().len()
    };
    c.cluster.reads();
    let whole = work(&c, None);
    let shared: usize = (0..3).map(|node| work(&c, Some(node))).sum();
    // Each one reads which databases there are.
    assert!(shared <= whole + 6, "{shared} reads, and one node alone {whole}");
    c.send("create table much (a int)");
    c.send("insert into much select generate_series(1, 100)");
    let rows = "select reltuples from pg_class where relname = 'much'";
    let (mine, others) = (c.session.database.0 % 3, "reltuples\n-1\n[SELECT 1]\n");
    for node in (0..3).filter(|node| *node != mine) {
        work(&c, Some(node));
    }
    assert_eq!(c.send(rows), others);
    work(&c, Some(mine));
    assert_eq!(c.send(rows), "reltuples\n100\n[SELECT 1]\n");
}

#[test]
fn the_whole_database_is_analyzed() {
    let mut c = Client::new();
    assert_eq!(c.send("analyze"), "[ANALYZE]\n");
    let asked = "select count(*) > 100 as many from pg_statistic";
    assert_eq!(c.send(asked), "many\nt\n[SELECT 1]\n");
}

/// What the reference answers to a query of a sequence, whose numbers are not the rows of a table.
#[test]
fn a_sequence_is_read_as_a_table_of_one_row() {
    let mut c = Client::new();
    let row = |values: &str| format!("last_value|log_cnt|is_called\n{values}\n[SELECT 1]\n");
    let cases = [
        ("create sequence q", "[CREATE SEQUENCE]\n".to_owned()),
        ("select * from q", row("1|0|f")),
        ("select nextval('q')", "nextval\n1\n[SELECT 1]\n".to_owned()),
        ("select * from q", row("1|32|t")),
        ("select xmin, ctid from q", "xmin|ctid\n2|(0,1)\n[SELECT 1]\n".to_owned()),
        ("select count(*) from q where last_value > 5", "count\n0\n[SELECT 1]\n".to_owned()),
        (
            "select q.is_called, n from q, generate_series(1, 2) n",
            "is_called|n\nt|1\nt|2\n[SELECT 2]\n".to_owned(),
        ),
        ("select is_called from q where ctid = '(0,1)'", "is_called\nt\n[SELECT 1]\n".to_owned()),
        ("alter sequence q restart 40", "[ALTER SEQUENCE]\n".to_owned()),
        ("select * from q", row("40|0|f")),
        ("select setval('q', 50)", "setval\n50\n[SELECT 1]\n".to_owned()),
        ("select * from q", row("50|0|t")),
        ("begin", "[BEGIN]\n".to_owned()),
        ("declare w scroll cursor for select last_value from q", "[DECLARE CURSOR]\n".to_owned()),
        ("fetch 2 from w", "last_value\n50\n[FETCH 1]\n".to_owned()),
        ("fetch backward 1 from w", "last_value\n50\n[FETCH 1]\n".to_owned()),
        ("fetch backward 1 from w", "last_value\n[FETCH 0]\n".to_owned()),
        ("fetch 1 from w", "last_value\n50\n[FETCH 1]\n".to_owned()),
        ("commit", "[COMMIT]\n".to_owned()),
    ];
    for (text, expected) in cases {
        assert_eq!(c.send(text), expected, "{text}");
    }
}

#[test]
fn what_cannot_be_explained_says_why() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| assert_eq!(c.send(text), answer, "{text}");
    check("prepare p(int) as select $1 + 1", "[PREPARE]\n");
    check(
        "explain (costs off) execute p",
        "ERROR: wrong number of parameters for prepared statement \"p\" (Expected 1 parameters but got 0.)\n",
    );
    check("explain (costs off) execute q(1)", "ERROR: prepared statement \"q\" does not exist\n");
    check("explain (analize) select 1", "ERROR: unrecognized EXPLAIN option \"analize\"\n");
}

#[test]
fn the_temporary_tables_go_with_the_session() {
    let mut c = Client::new();
    let left = "select count(*) from pg_class where relname in ('one', 'two')";
    let schemas = "select count(*) from pg_namespace where nspname ~ '^pg_(toast_)?temp_'";
    c.send("create temp table one (a text primary key); create temp table two (b int)");
    assert_eq!(c.send(left), "count\n2\n[SELECT 1]\n");
    assert_eq!(c.send("discard temp"), "[DISCARD TEMP]\n");
    assert_eq!(c.send(left), "count\n0\n[SELECT 1]\n");
    // The schema stays for the next ones.
    assert_eq!(c.send(schemas), "count\n2\n[SELECT 1]\n");
    c.send("create temp table one (a text)");
    dispatch::end(&mut c.session).expect("the end");
    assert_eq!(c.send(left), "count\n0\n[SELECT 1]\n");
    assert_eq!(c.send(schemas), "count\n0\n[SELECT 1]\n");
}

#[test]
fn what_the_catalogs_keep_is_written_again() {
    let mut c = Client::new();
    let mut check = |text: &str, answer: &str| assert_eq!(c.send(text), answer, "{text}");
    check("create table t (id int primary key, v text)", "[CREATE TABLE]\n");
    check("create view big as select id from t where id > 1", "[CREATE VIEW]\n");
    check(
        "select pg_get_viewdef('big'::regclass)",
        "pg_get_viewdef\n SELECT id\n   FROM t\n  WHERE (id > 1);\n[SELECT 1]\n",
    );
    // The condition of the part that goes says which rows are still referred to.
    check("create table p (a int primary key) partition by list (a)", "[CREATE TABLE]\n");
    check("create table p1 partition of p for values in (1)", "[CREATE TABLE]\n");
    check("create table r (a int references p)", "[CREATE TABLE]\n");
    check("insert into p values (1); insert into r values (1)", "[INSERT 0 1]\n[INSERT 0 1]\n");
    check(
        "alter table p detach partition p1",
        "ERROR: removing partition \"p1\" violates foreign key constraint \"r_a_fkey_1\" (Key (a)=(1) is still referenced from table \"r\".)\n",
    );
}

/// As a wrapper does with the transaction of another server, which can be the same database: it commits it before its own.
#[test]
fn a_change_of_the_schema_waits_for_what_another_session_commits_before_it() {
    let mut a = Client::new();
    a.send("create table here (a int)");
    a.send("create table there (a int)");
    let mut b = a.another();
    a.send("begin");
    a.send("truncate here");
    assert_eq!(b.send("begin; truncate there"), "[BEGIN]\n[TRUNCATE TABLE]\n");
    let hook = move |s: &mut Session, _: bool| {
        let ends = move |_: &mut Session, _: bool| {
            assert_eq!(b.send("commit"), "[COMMIT]\n");
            Ok(())
        };
        s.txn().at_end(s, Box::new(ends));
        Ok(())
    };
    a.session.txn().at_end(&mut a.session, Box::new(hook));
    assert_eq!(a.send("commit"), "[COMMIT]\n");
}

/// A long statement keeps the version it began at, and the node gives back the newer one when nobody uses it. A plan of the
/// older one is not good again.
#[test]
fn a_statement_does_not_go_back_to_the_version_of_a_longer_one() {
    let mut long = Client::new();
    long.send("create table t (a int)");
    let (mut writer, mut reader) = (long.another(), long.another());
    reader.send("prepare p as select * from t");
    assert_eq!(reader.send("execute p"), "a\n[SELECT 0]\n");
    let core = long.core.clone();
    let mut node = core.session(long.cluster.clone(), Mute::new()).0;
    let database = long.session.database;
    let seen = Rc::new(RefCell::new(Vec::new()));
    let reads = seen.clone();
    let meanwhile = move || {
        let next = core.leases().host.committed(&mut node, database).expect("the version") + 1;
        core.leases().told(&mut node, &Ask::Changing(database, next)).expect("the leases");
        assert_eq!(writer.send("alter table t add b int"), "[ALTER TABLE]\n");
        reads.borrow_mut().push(writer.send("select * from t"));
        core.leases().renew(&mut node).expect("the leases");
        reads.borrow_mut().push(reader.send("execute p"));
    };
    long.port.coming.borrow_mut().push_back((0, Coming::Run(Box::new(meanwhile))));
    long.send("select pg_sleep(1) from pg_class where relname = 't'");
    let seen = seen.borrow();
    assert_eq!(seen[0], "a|b\n[SELECT 0]\n");
    assert!(seen[1].contains("cached plan must not change result type"), "{}", seen[1]);
}

#[test]
fn what_a_function_of_an_index_sets_goes_with_the_command() {
    let mut c = Client::new();
    for text in [
        "create schema s",
        "create function public.setter() returns bool volatile language sql as 'set search_path = s; select true'",
        "create function s.const() returns bool immutable language sql as 'select public.setter()'",
        "create function s.same(text, bool) returns text immutable language sql as 'select $1'",
        "create table s.x (y text)",
        "insert into s.x values ('a')",
        "create index i on s.x ((s.same(y, s.const())))",
        "reindex table s.x",
        "analyze s.x",
    ] {
        assert!(!c.send(text).contains("ERROR"), "{text}");
        assert_eq!(
            c.send("show search_path"),
            "search_path\n\"$user\", public\n[SHOW]\n",
            "{text}"
        );
    }
}

/// Nobody has the table when the function gets to it: the lock is there at once, and what it reads is what the lock keeps.
#[test]
fn a_table_that_changed_before_its_lock_is_read_as_it_is_now() {
    let mut long = Client::new();
    for text in [
        "create table t (a int)",
        "insert into t values (1)",
        "create function late() returns text language plpgsql as \
         $$ declare r text; begin perform pg_sleep(1); execute 'select t::text from t' into r; return r; end $$",
        "select * from t",
    ] {
        assert!(!long.send(text).contains("ERROR"), "{text}");
    }
    let mut writer = long.another();
    let change = move || {
        assert_eq!(writer.send("alter table t add b int default 2"), "[ALTER TABLE]\n");
    };
    long.port.coming.borrow_mut().push_back((0, Coming::Run(Box::new(change))));
    assert_eq!(long.send("select late()"), "late\n(1,2)\n[SELECT 1]\n");
}

#[test]
fn an_error_ends_the_session_when_it_asked_for_it() {
    let mut c = Client::new();
    let sent = c.send("select 1/0");
    assert!(sent.ends_with("ERROR: division by zero\n"), "{sent}");
    assert_eq!(c.send("set exit_on_error = on"), "[SET]\n");
    let sent = c.last("select 1/0");
    assert!(sent.ends_with("FATAL: division by zero\n"), "{sent}");
}

#[test]
fn an_empty_statement_is_described_in_a_block_that_failed() {
    let mut c = Client::new();
    c.send("begin");
    assert!(c.send("bogus").contains("ERROR"));
    for (tag, body) in [(b'P', &b"\0;\0\0\0"[..]), (b'D', b"S\0"), (b'S', b"")] {
        assert_eq!(c.message(tag, body), "", "{}", char::from(tag));
    }
    // Several drivers end it with a prepared statement.
    let steps = [(b'P', &b"\0rollback\0\0\0"[..]), (b'B', &[0; 8]), (b'E', &[0; 5]), (b'S', b"")];
    let answer: String = steps.map(|(tag, body)| c.message(tag, body)).concat();
    assert_eq!(answer, "[ROLLBACK]\n");
    assert_eq!(c.send("select 1 n"), "n\n1\n[SELECT 1]\n");
}

#[test]
fn a_block_does_not_catch_the_error_that_ends_the_session() {
    let caught =
        "do $$ begin perform 1/0; exception when others then raise notice 'caught'; end $$";
    let mut c = Client::new();
    let sent = c.send(caught);
    assert!(sent.contains("NOTICE: caught\n") && sent.ends_with("[DO]\n"), "{sent}");
    assert_eq!(c.send("set exit_on_error = on"), "[SET]\n");
    let sent = c.last(caught);
    assert!(sent.contains("FATAL: division by zero\n") && !sent.contains("caught"), "{sent}");
}

#[test]
fn the_system_user_does_not_change_with_the_role() {
    let mut c = Client::new();
    let ask = "select system_user, pg_typeof(system_user)";
    assert_eq!(c.send(ask), "system_user|pg_typeof\nnull|text\n[SELECT 1]\n");
    c.session.slot::<SystemUser>().0 = Some("scram-sha-256:ana".to_owned());
    c.send("create role bo; set session authorization bo");
    assert_eq!(c.send(ask), "system_user|pg_typeof\nscram-sha-256:ana|text\n[SELECT 1]\n");
}

/// The names of the temporary schemas there are.
const TEMPORARY: &str =
    "select nspname from pg_namespace where nspname like 'pg\\_%temp\\_%' order by 1";

#[test]
fn a_temporary_schema_has_the_number_of_its_session() {
    let mut c = Client::new();
    let n = c.backend();
    // One that broke with the same number left its table.
    let mut before = c.another();
    before.send("set allow_system_table_mods = on; create schema s; create table s.old (a int)");
    let renamed = before.send(&format!("alter schema s rename to pg_temp_{n}"));
    assert_eq!(renamed, "[ALTER SCHEMA]\n");
    c.send("create temp table t (a int)");
    let own = "select (current_schemas(true))[1] = 'pg_temp_' || pg_backend_pid() as own";
    assert_eq!(c.send(own), "own\nt\n[SELECT 1]\n");
    assert_eq!(c.send(TEMPORARY), format!("nspname\npg_temp_{n}\npg_toast_temp_{n}\n[SELECT 2]\n"));
    let tables = "select relname from pg_class where relname in ('old', 't')";
    assert_eq!(c.send(tables), "relname\nt\n[SELECT 1]\n");
}

#[test]
fn the_temporary_schemas_of_a_session_that_broke_go() {
    let mut c = Client::new();
    c.send("create temp table t (a int)");
    let mut broken = c.elsewhere();
    broken.send("create temp table u (a int)");
    let (n, other) = (c.backend(), broken.backend());
    let all = format!(
        "nspname\npg_temp_{n}\npg_temp_{other}\npg_toast_temp_{n}\npg_toast_temp_{other}\n[SELECT 4]\n"
    );
    assert_eq!(c.send(TEMPORARY), all);
    let clean = |c: &Client| {
        let mut session = || Ok(c.core.session(c.cluster.clone(), Mute::new()).0);
        let (errors, _) = background::analyze(&mut session, &|_| true).expect("the databases");
        assert_eq!(errors, []);
    };
    clean(&c);
    assert_eq!(c.send(TEMPORARY), all, "both are there");
    c.nodes.0[1].borrow_mut().leave(other);
    clean(&c);
    assert_eq!(c.send(TEMPORARY), format!("nspname\npg_temp_{n}\npg_toast_temp_{n}\n[SELECT 2]\n"));
    assert_eq!(c.send("select a from t"), "a\n[SELECT 0]\n");
}

/// The number of a node goes round in that of its sessions, so two of them can have the same one. Each has its schema.
#[test]
fn sessions_of_two_nodes_never_share_a_temporary_schema() {
    let mut c = Client::new();
    let mut far = c.elsewhere();
    assert_ne!(c.backend(), far.backend());
    *c.nodes.0[1].borrow_mut() = Sessions::new(1 << 10, 0);
    let mut twin = c.elsewhere();
    assert_eq!(c.backend(), twin.backend());
    // Both make theirs at once: neither waits for the transaction of the other, nor fails.
    for (client, value) in [(&mut c, 1), (&mut twin, 2)] {
        assert_eq!(client.send("set lock_timeout = '1s'; begin"), "[SET]\n[BEGIN]\n");
        let made = client.send(&format!("create temp table t as select {value} as a"));
        assert_eq!(made, "[SELECT 1]\n");
    }
    for (client, value) in [(&mut c, 1), (&mut twin, 2)] {
        let undone = client.send("select a from t; rollback");
        assert_eq!(undone, format!("a\n{value}\n[SELECT 1]\n[ROLLBACK]\n"));
    }
    for (client, value) in [(&mut c, 1), (&mut twin, 2), (&mut far, 3)] {
        let made = client.send(&format!("create temp table t as select {value} as a"));
        assert_eq!(made, "[SELECT 1]\n");
    }
    for (client, value) in [(&mut c, 1), (&mut twin, 2), (&mut far, 3)] {
        assert_eq!(client.send("select a from t"), format!("a\n{value}\n[SELECT 1]\n"));
    }
    assert!(c.send(TEMPORARY).ends_with("[SELECT 6]\n"));
}

/// The nodes, of which the second has a session that comes after someone asks for all of them.
struct Late(Nodes);

impl Peers for Late {
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>> {
        let mut answers = self.0.ask(ask)?;
        if matches!(ask, Ask::Activity(None)) {
            answers.truncate(1);
        }
        Ok(answers)
    }
    fn tell(&self, ask: &Ask) {
        self.0.tell(ask);
    }
    fn changes(&self, database: Oid) -> Notices {
        self.0.changes(database)
    }
    fn notified(&self, database: Oid) -> u64 {
        self.0.notified(database)
    }
    fn hear(&self, database: Oid, backend: i32, from: Option<u64>) {
        self.0.hear(database, backend, from);
    }
    fn note(&self, backend: i32, change: &mut dyn FnMut(&mut Activity)) {
        self.0.note(backend, change);
    }
    fn round(&self) -> u64 {
        self.0.round()
    }
}

/// The nodes as a session sees them whose client goes away while it waits for one that does not answer.
struct Deserted(Nodes);

impl Peers for Deserted {
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>> {
        match ask {
            Ask::Changing(..) => Err(SqlError::new(states::QUERY_CANCELED, "nobody waits")),
            ask => self.0.ask(ask),
        }
    }
    fn tell(&self, ask: &Ask) {
        self.0.tell(ask);
    }
    fn changes(&self, database: Oid) -> Notices {
        self.0.changes(database)
    }
    fn notified(&self, database: Oid) -> u64 {
        self.0.notified(database)
    }
    fn hear(&self, database: Oid, backend: i32, from: Option<u64>) {
        self.0.hear(database, backend, from);
    }
    fn note(&self, backend: i32, change: &mut dyn FnMut(&mut Activity)) {
        self.0.note(backend, change);
    }
    fn round(&self) -> u64 {
        self.0.round()
    }
}

#[test]
fn a_statement_that_tells_the_nodes_of_a_change_of_the_schema_can_stop() {
    let mut c = Client::new();
    node::attach(&mut c.session, Rc::new(Deserted(c.nodes.clone())));
    assert_eq!(c.send("create table untold (a int)"), "ERROR: nobody waits\n");
}

#[test]
fn the_temporary_schema_of_a_session_that_has_just_come_stays() {
    let mut c = Client::new();
    let mut late = c.elsewhere();
    late.send("create temp table t (a int)");
    let number = late.backend();
    let mut session = || {
        let mut s = c.core.session(c.cluster.clone(), Mute::new()).0;
        node::attach(&mut s, Rc::new(Late(c.nodes.clone())));
        Ok(s)
    };
    let (errors, _) = background::analyze(&mut session, &|_| true).expect("the databases");
    let said: Vec<_> = errors.into_iter().map(|e| e.message).collect();
    assert_eq!(said, [format!("the temporary schema of session {number} is in use again")]);
    let both = format!("nspname\npg_temp_{number}\npg_toast_temp_{number}\n[SELECT 2]\n");
    assert_eq!(c.send(TEMPORARY), both);
    assert_eq!(late.send("select a from t"), "a\n[SELECT 0]\n");
}
