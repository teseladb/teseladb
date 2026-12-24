//! The columns of the system of the records. What is expected is what the reference gave.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::sites::{ResultSites, RowSite, Site, TriggerSites};
use teseladb_rel_core::trigger::{TriggerOp, TriggerWhen};
use teseladb_rel_core::{Oid, SqlResult};

use super::tests::{fire_at, one};
use crate::double::spi::rows;
use crate::double::{running, table_with_type};
use crate::language::Language;
use crate::plpgsql::handler::Plpgsql;

fn at(place: u16) -> RowSite {
    RowSite::Stored(Site { ctid: (0, place), xmin: 7, table: Oid(900) })
}

/// Runs a block that says where its records are. `select * from sy` gives two rows of a table.
fn block(body: &str) -> (SqlResult<()>, Vec<String>) {
    let (mut kit, spi) = running();
    let columns = [("f1", pg_type::INT4OID), ("f2", pg_type::INT4OID)];
    table_with_type(&mut kit, "sy", &columns);
    let found = move |n: i32| {
        rows(&columns, (0..n).map(|i| vec![Some(i.into()), Some(2.into())]).collect())
    };
    spi.answer("select * from sy", move |s, _| {
        s.slot::<ResultSites>().0 = vec![at(1), at(2)];
        Ok(found(2))
    });
    spi.answer("select * from sy where false", move |_, _| Ok(found(0)));
    spi.answer("select * from quiet", move |s, _| {
        s.slot::<ResultSites>().0 = vec![RowSite::Unknown];
        Ok(rows(&columns, vec![vec![None, None]]))
    });
    let result = Plpgsql.inline(&mut kit.session, body);
    let notices = kit.notices.borrow().iter().map(|n| n.message.clone()).collect();
    (result, notices)
}

#[test]
fn a_record_says_where_its_row_is() {
    let cases = [
        ("s sy", "execute 'select * from sy' into s;", "(0,1) 900 7 0 0 0"),
        ("s record", "execute 'select * from sy' into s;", "(0,1) 900 7 0 0 0"),
        ("s record", "execute 'select 1 as a' into s;", "(4294967295,0) 0 0 0 0 0"),
        ("s record", "execute 'select * from sy where false' into s;", NULLS),
        ("s sy", "", NULLS),
        ("s sy", "s.f1 := 1;", NULLS),
        ("s sy", "s := row(1, 2);", "(4294967295,0) 0 0 0 0 0"),
        ("s sy", "execute 'select * from sy' into s; s.f1 := 5;", "(0,1) 900 7 0 0 0"),
        ("s sy; r sy", "execute 'select * from sy' into r; s := (r);", "(0,1) 900 7 0 0 0"),
        ("s record; r sy", "execute 'select * from sy' into r; s := r;", "(0,1) 900 7 0 0 0"),
        ("s sy; r record", "execute 'select * from sy' into r; s := r;", NULLS),
        ("s sy; r sy", "s := row(1, 2); s := r;", NULLS),
        (
            "s record; c refcursor",
            "open c for execute 'select * from sy'; fetch last from c into s;",
            "(0,2) 900 7 0 0 0",
        ),
    ];
    const NULLS: &str = "<NULL> <NULL> <NULL> <NULL> <NULL> <NULL>";
    for (declared, body, expected) in cases {
        let show =
            "raise notice '% % % % % %', s.ctid, s.tableoid, s.xmin, s.cmin, s.cmax, s.xmax;";
        let (result, notices) = block(&format!("declare {declared}; begin {body} {show} end"));
        assert_eq!((result, &notices[..]), (Ok(()), &[expected.to_owned()][..]), "{body}");
    }
    let each = "declare s sy; begin
        for s in execute 'select * from sy' loop raise notice '%', s.ctid; end loop; end";
    assert_eq!(block(each).1, ["(0,1)", "(0,2)"]);
}

#[test]
fn a_place_that_nobody_said_is_an_error() {
    let body =
        "declare s sy; begin execute 'select * from quiet' into s; raise notice '%', s.ctid; end";
    let e = block(body).0.unwrap_err();
    assert_eq!(e.message, "cannot retrieve a system column in this context");
    let e = block("declare s sy; begin s.tableoid := s.tableoid; end").0.unwrap_err();
    assert_eq!(e.message, "cannot assign to system column \"tableoid\"");
}

#[test]
fn the_rows_of_a_trigger_say_where_they_are() {
    let body = "begin raise notice '% %', new.ctid, old.ctid; return null; end";
    let (first, second) = (Some(one(1, "a")), Some(one(1, "b")));
    let sites = TriggerSites { row: at(1), new_row: at(2) };
    let told = |op, when, rows| fire_at(body, (op, when), rows, sites).notices;
    let (before, after) = (TriggerWhen::Before, TriggerWhen::After);
    let none = "(4294967295,0)";
    let insert = |when| told(TriggerOp::Insert, when, (None, first.clone()));
    assert_eq!(insert(before), [format!("{none} <NULL>")]);
    assert_eq!(insert(after), ["(0,1) <NULL>"]);
    let update = |when| told(TriggerOp::Update, when, (first.clone(), second.clone()));
    assert_eq!(update(before), [format!("{none} (0,1)")]);
    assert_eq!(update(after), ["(0,2) (0,1)"]);
    // Who fires a trigger after the change does not look for the place of the new row.
    let sites = TriggerSites { row: at(1), new_row: RowSite::Unknown };
    let rows = (first.clone(), second.clone());
    let late = |body| fire_at(body, (TriggerOp::Update, after), rows.clone(), sites);
    let fired = late(body);
    assert_eq!(fired.notices, [format!("{} (0,1)", fired.ctid)]);
    let copied = "declare r record; begin r := new; new.v := 'c';
        raise notice '% % %', r.ctid, new.ctid, r.xmin; return null; end";
    let fired = late(copied);
    assert_eq!(
        (fired.result.clone(), &fired.notices),
        (Ok(None), &vec![format!("{0} {0} 2", fired.ctid)])
    );
    // Another row of the table is not the new one.
    let other = "declare r record; begin r := new; execute 'select * from quiet' into r; raise notice '%', r.ctid; return null; end";
    let fired = late(other);
    assert_eq!(
        fired.result.unwrap_err().message,
        "cannot retrieve a system column in this context"
    );
    let delete = |when| told(TriggerOp::Delete, when, (first.clone(), None));
    assert_eq!(delete(before), ["<NULL> (0,1)"]);
    assert_eq!(delete(after), ["<NULL> (0,1)"]);
}
