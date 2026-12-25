//! Databases made and dropped with what they have, over the ranges in memory (031 FR-013).

use teseladb_range::push::TxnView;
use teseladb_rel_catalog::forms::{Form, PgDatabase};
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_ddl::links::Links;
use teseladb_rel_session::node::databases::{GRACE, sweep};
use teseladb_rel_session::node::found::{measure, unmeasured};
use teseladb_rel_store::kv::Span;
use teseladb_rel_store::maintenance::database_span;
use teseladb_rel_store::online::alone;
use teseladb_rel_txn::port::Cluster;

use crate::statements::Client;

/// How many keys a database has.
fn keys(c: &Client, database: Oid) -> u64 {
    let Span { start, end } = database_span(database.0);
    c.cluster.held((&start, &end), &TxnView::default()).expect("the keys").keys
}

fn number(c: &mut Client, name: &str) -> Oid {
    let said = c.send(&format!("select oid from pg_database where datname = '{name}'"));
    Oid(said.lines().nth(1).expect(name).parse().expect("a number"))
}

#[track_caller]
fn check(c: &mut Client, cases: &[(&str, &str)]) {
    for (text, answer) in cases {
        assert_eq!(c.send(text), *answer, "{text}");
    }
}

#[test]
fn a_database_begins_with_what_its_template_has() {
    let mut c = Client::new();
    check(&mut c, &[("create database model", "[CREATE DATABASE]\n")]);
    let model = number(&mut c, "model");
    let mut m = c.inside(model);
    check(
        &mut m,
        &[
            ("create table t (id serial primary key, name text unique)", "[CREATE TABLE]\n"),
            (
                "insert into t (name) select 'n' || i from generate_series(1, 1200) i",
                "[INSERT 0 1200]\n",
            ),
            ("delete from t where id = 3", "[DELETE 1]\n"),
        ],
    );
    check(
        &mut c,
        &[(
            "create database copy template model",
            "ERROR: source database \"model\" is being accessed by other users (There is 1 other session using the database.)\n",
        )],
    );
    leave(&c, &m);
    check(&mut c, &[("create database copy template model", "[CREATE DATABASE]\n")]);
    let copy = number(&mut c, "copy");
    let mut d = c.inside(copy);
    check(
        &mut d,
        &[
            (
                "select count(*), min(id), max(id) from t",
                "count|min|max\n1199|1|1200\n[SELECT 1]\n",
            ),
            ("select id from t where name = 'n700'", "id\n700\n[SELECT 1]\n"),
            ("insert into t (name) values ('one') returning id", "id\n1201\n[INSERT 0 1]\n"),
            (
                "insert into t (name) values ('n5')",
                "ERROR: duplicate key value violates unique constraint \"t_name_key\" (Key (name)=(n5) already exists.)\n",
            ),
            ("select current_database()", "current_database\ncopy\n[SELECT 1]\n"),
        ],
    );
    // What is done in one is not seen in the other.
    let mut m = c.inside(model);
    check(&mut m, &[("select count(*) from t where name = 'one'", "count\n0\n[SELECT 1]\n")]);
}

/// The session ends.
fn leave(c: &Client, gone: &Client) {
    let backend = gone.backend();
    c.nodes.0[0].borrow_mut().leave(backend);
}

#[test]
fn a_database_that_was_not_made_leaves_no_keys() {
    let mut c = Client::new();
    let to = Oid(70_000);
    let copy = |c: &mut Client| -> SqlResult<()> {
        let copy = c.session.slot::<Links>().copy_database;
        copy(&mut c.session, Oid(1), to)
    };
    c.send("begin");
    copy(&mut c).expect("a copy");
    assert!(keys(&c, to) > 1_000);
    // The one that makes it has its note, however long it takes.
    let mut other = c.another();
    other.send(&format!("select pg_sleep({})", 2 * GRACE / 1_000_000));
    assert_eq!(sweep(&mut other.session).expect("a sweep"), 0);
    c.send("rollback");
    assert!(keys(&c, to) > 1_000);
    assert_eq!(sweep(&mut c.session).expect("a sweep"), 0, "it is too soon");
    assert_eq!(sweep(&mut other.session).expect("a sweep"), 1);
    assert_eq!(keys(&c, to), 0);
    assert_eq!(sweep(&mut other.session).expect("a sweep"), 0);

    c.send("begin");
    copy(&mut c).expect("a copy");
    c.send("commit");
    other.send(&format!("select pg_sleep({})", 2 * GRACE / 1_000_000));
    assert_eq!(sweep(&mut other.session).expect("a sweep"), 0);
    assert!(keys(&c, to) > 1_000);
}

#[test]
fn a_database_goes_with_its_keys() {
    let mut c = Client::new();
    check(&mut c, &[("create database one", "[CREATE DATABASE]\n")]);
    let one = number(&mut c, "one");
    let inside = c.inside(one);
    let busy = "ERROR: database \"one\" is being accessed by other users (There is 1 other session using the database.)\n";
    check(&mut c, &[("drop database one", busy), ("alter database one rename to two", busy)]);
    leave(&c, &inside);
    check(
        &mut c,
        &[
            ("begin", "[BEGIN]\n"),
            ("drop database one", "ERROR: DROP DATABASE cannot run inside a transaction block\n"),
            ("rollback", "[ROLLBACK]\n"),
            ("alter database one set work_mem = '1MB'", "[ALTER DATABASE]\n"),
            ("alter database one rename to two", "[ALTER DATABASE]\n"),
            ("drop database one", "ERROR: database \"one\" does not exist\n"),
            ("drop database two", "[DROP DATABASE]\n"),
            ("select count(*) from pg_db_role_setting", "count\n0\n[SELECT 1]\n"),
            ("select datname from pg_database where oid > 5", "datname\n[SELECT 0]\n"),
        ],
    );
    assert!(keys(&c, one) > 1_000);
    c.send(&format!("select pg_sleep({})", 2 * GRACE / 1_000_000));
    assert_eq!(sweep(&mut c.session).expect("a sweep"), 1);
    assert_eq!((keys(&c, one), keys(&c, Oid(5)) > 1_000), (0, true));
}

#[test]
fn a_database_goes_with_its_replication_slots() {
    let mut c = Client::new();
    check(&mut c, &[("create database one", "[CREATE DATABASE]\n")]);
    let one = number(&mut c, "one");
    let mut inside = c.inside(one);
    inside.send("select pg_create_logical_replication_slot('kept', 'pgoutput')");
    inside.send("select pg_create_logical_replication_slot('taken', 'pgoutput', true)");
    let names = "select slot_name, datname from pg_get_replication_slots() s \
                 join pg_database d on d.oid = s.datoid order by 1";
    check(
        &mut c,
        &[
            (names, "slot_name|datname\nkept|one\ntaken|one\n[SELECT 2]\n"),
            (
                "drop database one with (force)",
                "ERROR: database \"one\" is used by an active logical replication slot (There is 1 active slot.)\n",
            ),
        ],
    );
    inside.send("select pg_drop_replication_slot('taken')");
    leave(&c, &inside);
    check(
        &mut c,
        &[("drop database one", "[DROP DATABASE]\n"), (names, "slot_name|datname\n[SELECT 0]\n")],
    );
}

#[test]
fn a_tablespace_with_databases_or_their_relations_stays() {
    let mut c = Client::new();
    let conflict = "ERROR: cannot assign new default tablespace \"s\" (There is a conflict because database \"model\" already has some tables in this tablespace.)\n";
    let not_empty = "ERROR: tablespace \"s\" is not empty\n";
    check(
        &mut c,
        &[
            ("set allow_in_place_tablespaces = on", "[SET]\n"),
            ("create tablespace s location ''", "[CREATE TABLESPACE]\n"),
            ("create database one tablespace s", "[CREATE DATABASE]\n"),
            ("create database model template one tablespace pg_default", "[CREATE DATABASE]\n"),
            ("alter database model set tablespace s", "[ALTER DATABASE]\n"),
            (
                "select datname from pg_tablespace s, pg_tablespace_databases(s.oid) d, pg_database b \
                 where spcname = 's' and b.oid = d order by 1",
                "datname\nmodel\none\n[SELECT 2]\n",
            ),
            (
                "select pg_tablespace_location(oid) = 'pg_tblspc/' || oid as at from pg_tablespace where spcname = 's'",
                "at\nt\n[SELECT 1]\n",
            ),
            ("drop tablespace s", not_empty),
            ("drop database one", "[DROP DATABASE]\n"),
            ("drop tablespace s", not_empty),
            ("alter database model set tablespace pg_default", "[ALTER DATABASE]\n"),
        ],
    );
    let model = number(&mut c, "model");
    let mut m = c.inside(model);
    check(&mut m, &[("create table t (id int) tablespace s", "[CREATE TABLE]\n")]);
    leave(&c, &m);
    check(
        &mut c,
        &[
            ("drop tablespace s", not_empty),
            ("create database one template model tablespace s", conflict),
            (
                "alter database model set tablespace s",
                "ERROR: some relations of database \"model\" are already in tablespace \"s\"\n",
            ),
            ("drop database model", "[DROP DATABASE]\n"),
            ("drop tablespace s", "[DROP TABLESPACE]\n"),
        ],
    );
}

#[test]
fn the_objects_of_the_whole_cluster_are_locked_in_every_database() {
    use teseladb_rel_catalog::lock::{ACCESS_EXCLUSIVE, ROW_EXCLUSIVE};
    use teseladb_rel_catalog::object::ObjectAddress;
    use teseladb_rel_catalog::object::address::lock_object;
    let mut c = Client::new();
    let mut other = c.inside(Oid(1));
    let address = ObjectAddress::new(PgDatabase::CATALOG, Oid(1));
    c.send("begin");
    lock_object(&mut c.session, address, ACCESS_EXCLUSIVE).expect("the lock");
    other.send("set lock_timeout = 50");
    other.send("begin");
    let late = lock_object(&mut other.session, address, ROW_EXCLUSIVE).expect_err("it is taken");
    assert_eq!(late.message, "canceling statement due to lock timeout");
    other.send("rollback");
}

/// Who drops a membership of a role locks it for every database too, and lets go of what it locked.
#[test]
fn what_is_to_go_is_locked_and_released_where_it_is() {
    use teseladb_rel_catalog::dependency::{Deletion, lock_to_drop, unlock_to_drop};
    use teseladb_rel_catalog::forms::PgAuthMembers;
    use teseladb_rel_catalog::object::ObjectAddress;
    let mut c = Client::new();
    let mut other = c.inside(Oid(1));
    let address = ObjectAddress::new(PgAuthMembers::CATALOG, Oid(20000));
    c.send("begin");
    lock_to_drop(&mut c.session, address, Deletion::default()).expect("the lock");
    other.send("set lock_timeout = 50");
    other.send("begin");
    let late = lock_to_drop(&mut other.session, address, Deletion::default());
    assert_eq!(late.expect_err("it is taken").message, "canceling statement due to lock timeout");
    other.send("rollback; begin");
    unlock_to_drop(&mut c.session, address);
    lock_to_drop(&mut other.session, address, Deletion::default()).expect("nobody has it");
    other.send("rollback");
    c.send("rollback");
}

#[test]
fn the_catalogs_are_measured_one_by_one_until_none_is_left() {
    let mut c = Client::new();
    let mut other = c.another();
    let left = |c: &mut Client| alone(&mut c.session, unmeasured).expect("the catalogs");
    let all = left(&mut c).len();
    assert!(all > 60, "{all}");
    let locked = other.send("begin; lock table pg_default_acl in share update exclusive mode");
    assert_eq!(locked, "[BEGIN]\n[LOCK TABLE]\n");
    assert!(measure(&mut c.session).expect("the catalogs").is_empty());
    assert_eq!(left(&mut c), [Oid(826)], "one that is locked waits for the next call");
    other.send("rollback");
    // Any session goes on from there.
    assert!(measure(&mut other.session).expect("the catalogs").is_empty());
    assert!(left(&mut c).is_empty());
    check(
        &mut c,
        &[
            (
                "select reltuples = (select count(*) from pg_proc) as counted from pg_class where relname = 'pg_proc'",
                "counted\nt\n[SELECT 1]\n",
            ),
            (
                "select count(*) from pg_stats where tablename = 'pg_proc' and attname = 'proname'",
                "count\n1\n[SELECT 1]\n",
            ),
        ],
    );
    // The other databases have their own.
    assert_eq!(left(&mut c.inside(Oid(1))).len(), all);
}
