use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_testkit::Kit;

use crate::links::{DatabaseUse, Links};
use crate::testing::{kit, script};

fn used_by(users: fn(&mut Session, Oid) -> SqlResult<DatabaseUse>) -> Kit {
    let mut kit = kit();
    crate::role::tests::settings(&mut kit.session);
    let links = kit.session.slot::<Links>();
    links.database_use = users;
    links.stop_session = |_, _| Ok(());
    links.copy_database = |_, _, _| Ok(());
    links.forget_database = |_, _| Ok(());
    kit
}

fn alone() -> Kit {
    used_by(|_, _| Ok(DatabaseUse::default()))
}

#[test]
fn the_commands_of_the_databases_say_what_the_reference_says() {
    script::check_outside(&mut alone(), include_str!("../testing/data/database.out"));
}

#[test]
fn a_database_in_use_is_not_copied_dropped_nor_renamed() {
    let one =
        |_: &mut _, _| Ok(DatabaseUse { sessions: vec![(7, Oid(10))], ..DatabaseUse::default() });
    let expected = "\
> create database lane030_x;
ERROR:  source database \"template1\" is being accessed by other users
DETAIL:  There is 1 other session using the database.
> alter database template1 rename to other;
ERROR:  database \"template1\" is being accessed by other users
DETAIL:  There is 1 other session using the database.
> alter database template1 is_template false;
> drop database template1;
ERROR:  database \"template1\" is being accessed by other users
DETAIL:  There is 1 other session using the database.
";
    script::check_outside(&mut used_by(one), expected);
    let more =
        |_: &mut _, _| Ok(DatabaseUse { sessions: vec![(7, Oid(10)); 2], prepared: 1, slots: 0 });
    let expected = "\
> alter database template1 is_template false;
> drop database template1;
ERROR:  database \"template1\" is being accessed by other users
DETAIL:  There are 2 other session(s) and 1 prepared transaction(s) using the database.
> drop database template1 with (force);
ERROR:  database \"template1\" is being used by prepared transactions
DETAIL:  There is 1 prepared transaction using the database.
";
    script::check_outside(&mut used_by(more), expected);
    let slots = |_: &mut _, _| Ok(DatabaseUse { slots: 2, ..DatabaseUse::default() });
    let expected = "\
> alter database template1 is_template false;
> drop database template1 with (force);
ERROR:  database \"template1\" is used by an active logical replication slot
DETAIL:  There are 2 active slots.
";
    script::check_outside(&mut used_by(slots), expected);
}

#[test]
fn nothing_of_a_database_is_made_or_dropped_in_a_block() {
    let expected = "\
> create database lane030_x;
ERROR:  CREATE DATABASE cannot run inside a transaction block
> drop database template1;
ERROR:  DROP DATABASE cannot run inside a transaction block
> create tablespace lane030_s location '/tmp/a';
ERROR:  CREATE TABLESPACE cannot run inside a transaction block
> drop tablespace pg_default;
ERROR:  DROP TABLESPACE cannot run inside a transaction block
> alter database template1 set tablespace pg_default;
ERROR:  ALTER DATABASE SET TABLESPACE cannot run inside a transaction block
";
    script::check(&mut alone(), expected);
}
