use crate::links::{DatabaseUse, Links};
use crate::testing::{fails, kit, rows, script, told_all};

#[test]
fn the_commands_of_the_tablespaces_say_what_the_reference_says() {
    let mut kit = kit();
    let links = kit.session.slot::<Links>();
    links.database_use = |_, _| Ok(DatabaseUse::default());
    links.copy_database = |_, _, _| Ok(());
    links.forget_database = |_, _| Ok(());
    script::check_outside(&mut kit, include_str!("../testing/data/tablespace.out"));
}

#[test]
fn a_tablespace_says_where_it_is_and_whose_it_is() {
    let mut kit = kit();
    let s = &mut kit.session;
    let places = "select pg_tablespace_location(1663) = '', pg_tablespace_location(1664) = '', \
                  pg_tablespace_location(0) = ''";
    assert_eq!(rows(s, places).unwrap(), "t|t|t\n");
    let missing = fails(s, "select pg_tablespace_location(12345)");
    assert_eq!(missing, "could not stat file \"pg_tblspc/12345\": No such file or directory");
    let all = "select count(*) from pg_tablespace_databases(1663)";
    let there = rows(s, "select count(*) from pg_database where dattablespace = 1663").unwrap();
    assert_eq!(rows(s, all).unwrap(), there);
    for (space, said) in [
        (1664, "WARNING:  global tablespace never has databases\n"),
        (12345, "WARNING:  12345 is not a tablespace OID\n"),
    ] {
        let none = format!("select * from pg_tablespace_databases({space})");
        assert_eq!(rows(&mut kit.session, &none).unwrap(), "");
        assert_eq!(told_all(&kit).concat(), said);
    }
}
