//! What a table or an index that is gone leaves in the ranges is freed once nobody reads from before it went (FR-012 of 035).

use std::cell::Cell;
use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_range::host::RangeError;
use teseladb_range::push::TxnView;
use teseladb_rel_catalog::lease::Notices;
use teseladb_rel_core::{Oid, Severity, SqlError, SqlResult};
use teseladb_rel_session::background;
use teseladb_rel_session::node::freeing::free;
use teseladb_rel_session::node::{Activity, Answer, Ask, Peers, attach};
use teseladb_rel_store::maintenance;
use teseladb_rel_store::online::alone;
use teseladb_rel_txn::port::{Cluster, Read};

use crate::core::Mute;
use crate::statements::Client;

/// The notes of a table: its own and that of the big values of its text.
const TABLE: usize = 2;
/// How many rows the table begins with, more than a page of what is removed at a time.
const ROWS: u64 = 1_200;

/// An hour in milliseconds.
const HOUR_MS: u64 = 3_600_000;

fn done(c: &mut Client, texts: &[&str]) {
    for text in texts {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
}

/// A table with an index of its key and another one, and its rows.
fn filled() -> Client {
    let mut c = Client::new();
    done(
        &mut c,
        &[
            "create table t (id int primary key, name text)",
            "create index t_name on t (name)",
            &format!("insert into t select i, 'n' || i from generate_series(1, {ROWS}) i"),
        ],
    );
    c
}

/// Where the rows of the table are.
fn storage(c: &mut Client) -> u32 {
    let said = c.send("select relfilenode from pg_class where relname = 't'");
    said.lines().nth(1).expect("a table").parse().expect("a number")
}

/// How many keys there are where a table is or was.
fn keys(c: &Client, table: u32) -> u64 {
    let space = TableSpace { database: c.session.database.0, table };
    let (start, end) = space.span();
    c.cluster.held((&start, &end), &TxnView::default()).expect("the keys").keys
}

/// How many notes it frees, none of which fails.
fn freed(c: &mut Client) -> usize {
    let (count, errors) = free(&mut c.session).expect("the notes");
    assert_eq!(errors, []);
    count
}

#[test]
fn a_dropped_table_leaves_no_keys() {
    let mut c = filled();
    let at = storage(&mut c);
    let whole = keys(&c, at);
    assert!(whole >= 2 * ROWS, "{whole}");
    assert_eq!(freed(&mut c), 0, "nothing is gone");
    done(&mut c, &["begin", "drop table t"]);
    let mut other = c.another();
    assert_eq!(freed(&mut other), 0, "it may be undone");
    done(&mut c, &["rollback", "drop table t"]);
    assert!(keys(&c, at) >= whole);
    assert_eq!((freed(&mut c), keys(&c, at)), (TABLE, 0));
    assert_eq!(freed(&mut c), 0);
}

#[test]
fn a_table_emptied_and_filled_again_keeps_its_new_rows() {
    let mut c = filled();
    let before = storage(&mut c);
    done(&mut c, &["truncate t", "insert into t values (7, 'seven'), (8, 'eight')"]);
    let now = storage(&mut c);
    assert_ne!(before, now);
    let there = keys(&c, now);
    assert!(freed(&mut c) > 0);
    assert_eq!((keys(&c, before), keys(&c, now)), (0, there));
    assert_eq!(c.send("select id from t order by id"), "id\n7\n8\n[SELECT 2]\n");
    assert_eq!(c.send("select id from t where name = 'eight'"), "id\n8\n[SELECT 1]\n");
}

#[test]
fn a_dropped_index_takes_its_entries_and_no_row() {
    let mut c = filled();
    let at = storage(&mut c);
    let before = keys(&c, at);
    done(&mut c, &["drop index t_name"]);
    assert_eq!(freed(&mut c), 1);
    assert!(keys(&c, at) <= before - ROWS, "{before}");
    let rows = format!("count\n{ROWS}\n[SELECT 1]\n");
    assert_eq!(c.send("select count(*) from t where id > 0"), rows);
    assert_eq!(c.send("select name from t where id = 9"), "name\nn9\n[SELECT 1]\n");
}

#[test]
fn what_a_transaction_of_another_node_may_read_stays() {
    for gone in ["truncate t", "drop table t", "drop index t_name"] {
        let mut c = filled();
        let at = storage(&mut c);
        let before = keys(&c, at);
        let mut old = c.elsewhere();
        done(&mut old, &["begin isolation level repeatable read", "select 1"]);
        done(&mut c, &[gone]);
        let left = keys(&c, at);
        assert!(left >= before - 3, "{gone}: {left} of {before}");
        assert_eq!((freed(&mut c), keys(&c, at)), (0, left), "{gone}");
        done(&mut old, &["commit"]);
        assert!(freed(&mut c) > 0, "{gone}");
        assert!(keys(&c, at) <= before - ROWS, "{gone}");
    }
}

#[test]
fn who_took_the_snapshot_of_another_reads_from_as_far_back() {
    let mut c = filled();
    let at = storage(&mut c);
    let (mut first, mut second) = (c.elsewhere(), c.elsewhere());
    done(&mut first, &["begin isolation level repeatable read"]);
    let said = first.send("select pg_export_snapshot()");
    let name = said.lines().nth(1).expect("a snapshot").to_owned();
    done(&mut c, &["truncate t"]);
    done(
        &mut second,
        &["begin isolation level repeatable read", &format!("set transaction snapshot '{name}'")],
    );
    // Also before its first statement.
    done(&mut first, &["commit"]);
    assert_eq!(freed(&mut c), 0);
    done(&mut second, &["select 1"]);
    assert_eq!(freed(&mut c), 0);
    assert!(keys(&c, at) > ROWS);
    done(&mut second, &["commit"]);
    assert!(freed(&mut c) > 0);
    assert_eq!(keys(&c, at), 0);
}

#[test]
fn a_prepared_transaction_of_the_database_holds_it_back() {
    let mut c = filled();
    c.session.guc.set("max_prepared_transactions", "10");
    done(&mut c, &["create table u (a int)", "begin", "insert into u values (1)"]);
    done(&mut c, &["prepare transaction 'x'", "drop table t"]);
    assert_eq!(freed(&mut c), 0);
    // The log hears of one that nobody ends.
    c.cluster.leap(HOUR_MS);
    let (count, told) = free(&mut c.session).expect("the notes");
    let told: Vec<_> = told.iter().map(|e| (e.severity, &*e.message)).collect();
    let wanted = "prepared transaction \"x\" keeps what was dropped from being freed";
    assert_eq!((count, told), (0, vec![(Severity::Warning, wanted)]));
    done(&mut c, &["commit prepared 'x'"]);
    assert_eq!(freed(&mut c), TABLE);
}

/// The nodes, one of which does not say what its sessions do.
struct Silent;

impl Peers for Silent {
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>> {
        match ask {
            Ask::Activity(_) => Err(SqlError::internal("a node did not answer")),
            _ => Ok(Vec::new()),
        }
    }
    fn tell(&self, _: &Ask) {}
    fn changes(&self, _: Oid) -> Notices {
        Notices::default()
    }
    fn notified(&self, _: Oid) -> u64 {
        0
    }
    fn hear(&self, _: Oid, _: i32, _: Option<u64>) {}
    fn note(&self, _: i32, _: &mut dyn FnMut(&mut Activity)) {}
    fn round(&self) -> u64 {
        1
    }
}

#[test]
fn nothing_goes_while_a_node_does_not_answer() {
    let mut c = filled();
    let at = storage(&mut c);
    done(&mut c, &["drop table t"]);
    let mut other = c.another();
    attach(&mut other.session, Rc::new(Silent));
    let failed = free(&mut other.session).expect_err("a node is silent");
    assert_eq!(&*failed.message, "a node did not answer");
    assert!(keys(&c, at) > ROWS);
    assert_eq!((freed(&mut c), keys(&c, at)), (TABLE, 0));
}

#[test]
fn two_nodes_at_once_free_it_once() {
    let (busy, met) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(0)));
    // The second one comes at some of the first moments of the work of the first.
    for wait in (0..40).step_by(5) {
        let mut c = filled();
        let at = storage(&mut c);
        done(&mut c, &["drop table t"]);
        let mut other = c.elsewhere();
        let count = Rc::new(Cell::new(0));
        let (told, during, times) = (count.clone(), busy.clone(), met.clone());
        c.cluster.later(wait, move || {
            times.set(times.get() + usize::from(during.get()));
            told.set(freed(&mut other));
        });
        busy.set(true);
        let mine = freed(&mut c);
        busy.set(false);
        c.cluster.pass(wait);
        c.send("select 1");
        assert_eq!((mine + count.get(), keys(&c, at)), (TABLE, 0), "{wait}");
        assert_eq!(freed(&mut c), 0, "{wait}");
    }
    assert!(met.get() > 0, "they never met");
}

#[test]
fn one_that_stops_halfway_leaves_the_note_for_the_next() {
    let mut c = filled();
    let at = storage(&mut c);
    let database = c.session.database.0;
    done(&mut c, &["drop table t"]);
    let stopped = alone(&mut c.session, |s| {
        let source = teseladb_rel_store::RelStore::of(s)?.source();
        let (kv, at) = (source.kv(s)?, source.at(s)?);
        let notes = maintenance::notes(&kv, database, at)?;
        assert_eq!(notes.len(), TABLE);
        for note in &notes {
            assert!(maintenance::free(&kv, at, note)?);
        }
        Err::<(), _>(SqlError::internal("the node stops"))
    });
    assert!(stopped.is_err());
    // The keys are gone and the notes are not.
    assert_eq!((keys(&c, at), freed(&mut c), freed(&mut c)), (0, TABLE, 0));
}

/// A backup reads the ranges at the mark it began at, with no session that says so.
#[test]
fn who_reads_the_ranges_at_a_mark_of_before_finds_it_all_or_is_refused() {
    let mut c = filled();
    let at = storage(&mut c);
    let (start, end) = TableSpace { database: c.session.database.0, table: at }.span();
    let mark = c.cluster.now();
    let copied = |c: &Client| {
        let read = Read { ts: mark, uncertain_to: None, view: TxnView::default() };
        let (mut count, mut from) = (0, start.clone());
        loop {
            let (rows, next) = c.cluster.scan((&from, &end), &read, 500, false).expect("a page")?;
            count += rows.len();
            match next {
                Some(next) => from = next,
                None => return Ok(count),
            }
        }
    };
    let whole = copied(&c);
    assert!(whole.as_ref().is_ok_and(|n| *n as u64 >= 2 * ROWS), "{whole:?}");
    done(&mut c, &["drop table t"]);
    assert_eq!((freed(&mut c), keys(&c, at)), (TABLE, 0));
    assert_eq!(copied(&c), whole);
    c.cluster.keep_history(1_000);
    c.cluster.pass(3_000);
    assert!(matches!(copied(&c), Err(RangeError::SnapshotTooOld)), "{:?}", copied(&c));
}

#[test]
fn a_node_frees_what_every_database_left() {
    let mut c = filled();
    let at = storage(&mut c);
    done(&mut c, &["drop table t"]);
    let mut session = || Ok(c.core.session(c.cluster.clone(), Mute::new()).0);
    let (errors, _) = background::analyze(&mut session, &|_| true).expect("the databases");
    assert_eq!((errors, keys(&c, at)), (Vec::new(), 0));
}
