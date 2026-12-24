//! What a client can give as statistics, damaged in every way: the texts of `pg_ndistinct` and `pg_dependencies` and their
//! bytes, and those of `pg_mcv_list`. None makes the server fail, and what is taken is written and read again as it was.

use teseladb_rel_core::extended_stats::{Dependencies, Distinct, McvItem, McvList};
use teseladb_rel_core::{Datum, FnTable, Oid, Session};
use teseladb_rel_store::analyze::extended::mcv;
use teseladb_rel_store::analyze::extended::text::{read_dependencies, read_distinct};
use teseladb_rel_testkit::{Kit, fuzz};

const TEXTS: [&str; 4] = [
    r#"[{"attributes": [2, 3, -1], "ndistinct": -7}, {"attributes": [2, -1], "ndistinct": 5}]"#,
    r#"[{"attributes": [1, 2], "dependency": -1, "degree": 0.25}]"#,
    r#"[{"degree": 1, "attributes": [1], "dependency": 2}]"#,
    "[]",
];

fn session() -> Session {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    teseladb_rel_store::register(&mut table);
    Kit::with_table(table).session
}

#[test]
fn a_damaged_text_is_an_error() {
    let mut s = session();
    fuzz::run(&TEXTS, 20_000, |input| {
        let text = String::from_utf8_lossy(input);
        if let Ok(read) = read_distinct(&mut s, &text) {
            assert_eq!(Distinct::from_datum(&read.to_datum()).unwrap(), read);
        }
        if let Ok(read) = read_dependencies(&mut s, &text) {
            let again = Dependencies::from_datum(&read.to_datum()).unwrap();
            assert_eq!(format!("{again:?}"), format!("{read:?}"));
        }
    });
}

#[test]
fn damaged_bytes_are_an_error() {
    let mut s = session();
    let int4 = teseladb_rel_core::ids::pg_type::INT4OID;
    let text = teseladb_rel_core::ids::pg_type::TEXTOID;
    let item = |n: i32, t: Option<&str>| McvItem {
        values: vec![Some(n.into()), t.map(Datum::from)],
        frequency: 0.5,
        base_frequency: 0.25,
    };
    let list = McvList {
        types: vec![int4, text],
        items: vec![item(3, Some("abc")), item(1, None), item(3, Some("b"))],
    };
    let c = teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
    let good = mcv::to_datum(&list, &mut s, &[Oid::INVALID, c]).unwrap();
    assert_eq!(McvList::from_datum(&mut s, &good).unwrap(), list);
    let bytes = good.as_bytes().unwrap().to_vec();
    fuzz::run(&[], 20_000, |input| {
        // The first two bytes say where each of the rest changes the value.
        let mut damaged = bytes.clone();
        for pair in input.chunks(2).take(4) {
            let place = usize::from(pair[0]) % damaged.len();
            damaged[place] ^= pair.last().copied().unwrap_or(1);
        }
        let damaged = Datum::from(damaged);
        // It can be any error, but it is one or a list.
        let _ = McvList::from_datum(&mut s, &damaged);
        let raw = Datum::bytes(input);
        let _ = (Distinct::from_datum(&raw), Dependencies::from_datum(&raw));
        let _ = McvList::from_datum(&mut s, &raw);
    });
}
