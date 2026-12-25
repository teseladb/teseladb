//! The functions that ask about their arguments, against what the reference answers.

use teseladb_names::rel::{PRODUCT, VERSION};
use teseladb_rel_core::ids::{pg_class, pg_rewrite, pg_type};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnState, FnTable, Oid, Row, Session, SqlError, SqlResult, record,
    states,
};
use teseladb_rel_nodes::{CmdType, Node, Query, RangeTblEntry, TargetEntry, Var, to_text};
use teseladb_rel_testkit::Kit;
use teseladb_rel_types::vector;

/// The functions of the catalogs that these call, with the answers that a test needs.
fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    table.add(&[
        ("text_regclass", |s, c| {
            let name = c.arg_str(0)?;
            let filter = [(pg_class::RELNAME, name.into())];
            let found = s.catalog().scan(s, pg_class::RELATION_RELATION_ID, &filter)?;
            let found = found.first().map(|r| r.oid(pg_class::OID)).transpose()?;
            let missing = || {
                let message = format!("relation \"{name}\" does not exist");
                SqlError::new(states::UNDEFINED_TABLE, message)
            };
            found.map(|oid| Some(oid.into())).ok_or_else(missing)
        }),
        ("has_table_privilege_id", |s, _| Ok(Some((s.user == Oid(10)).into()))),
        ("regcollationout", |_, c| Ok(Some(format!("\"{}\"", c.arg_oid(0)?).into()))),
    ]);
    Kit::with_table(table)
}

/// Calls a function by its source with arguments of these types.
fn call(
    s: &mut Session,
    source: &str,
    args: &[(Oid, Option<Datum>)],
    variadic: bool,
    collation: Oid,
) -> SqlResult<Option<Datum>> {
    let filter = [(teseladb_rel_core::ids::pg_proc::PROSRC, source.into())];
    let table = teseladb_rel_core::ids::pg_proc::PROCEDURE_RELATION_ID;
    let row = s.catalog().scan(s, table, &filter)?[0].clone();
    let mut info = (*s.function(row.oid(teseladb_rel_core::ids::pg_proc::OID)?)?).clone();
    info.arg_types = args.iter().map(|a| a.0).collect();
    info.variadic = variadic;
    let args: Vec<Option<Datum>> = args.iter().map(|a| a.1.clone()).collect();
    s.invoke(&mut FnCall { args: &args, collation, info: &info, state: &mut FnState::default() })
}

fn told(result: SqlResult<Option<Datum>>) -> String {
    let error = result.unwrap_err();
    let detail = error.fields.detail.map_or(String::new(), |d| format!(" | {d}"));
    format!("{} {}{detail}", error.code.as_str(), error.message)
}

const INT4: Oid = pg_type::INT4OID;
const NONE: Oid = Oid::INVALID;

#[test]
fn nulls_are_counted_among_the_arguments_or_in_an_array() {
    let mut kit = kit();
    let s = &mut kit.session;
    let one = (INT4, Some(1.into()));
    let null = (INT4, None);
    let args = [one.clone(), null.clone(), one.clone()];
    assert_eq!(call(s, "pg_num_nulls", &args, false, NONE).unwrap(), Some(1.into()));
    assert_eq!(call(s, "pg_num_nonnulls", &args, false, NONE).unwrap(), Some(2.into()));
    let array = vector::nullable(INT4, vec![Some(1.into()), None, Some(2.into())]).unwrap();
    let array = [(pg_type::INT4ARRAYOID, Some(array))];
    assert_eq!(call(s, "pg_num_nulls", &array, true, NONE).unwrap(), Some(1.into()));
    assert_eq!(call(s, "pg_num_nonnulls", &array, true, NONE).unwrap(), Some(2.into()));
    assert_eq!(call(s, "pg_num_nonnulls", &array, false, NONE).unwrap(), Some(1.into()));
    let nothing = [(pg_type::INT4ARRAYOID, None)];
    assert_eq!(call(s, "pg_num_nulls", &nothing, true, NONE).unwrap(), None);
    assert_eq!(
        told(call(s, "pg_error_on_null", &[null], false, NONE)),
        "22004 null value not allowed"
    );
    assert_eq!(call(s, "pg_error_on_null", &[one], false, NONE).unwrap(), Some(1.into()));
}

#[test]
fn an_argument_says_its_type_and_its_collation() {
    let mut kit = kit();
    let s = &mut kit.session;
    let text = [(pg_type::TEXTOID, Some("a".into()))];
    let number = [(INT4, Some(1.into()))];
    assert_eq!(call(s, "pg_typeof", &number, false, NONE).unwrap(), Some(INT4.into()));
    let named = call(s, "pg_collation_for", &text, false, Oid(950)).unwrap();
    assert_eq!(named, Some("\"950\"".into()));
    assert_eq!(call(s, "pg_collation_for", &text, false, NONE).unwrap(), None);
    let unknown = [(pg_type::UNKNOWNOID, Some("a".into()))];
    assert_eq!(call(s, "pg_collation_for", &unknown, false, NONE).unwrap(), None);
    let error = told(call(s, "pg_collation_for", &number, false, NONE));
    assert!(error.starts_with("42804 collations are not supported by type int"), "{error}");
}

#[test]
fn the_version_starts_as_the_clients_look_for_it() {
    let mut kit = kit();
    let version = call(&mut kit.session, "pgsql_version", &[], false, NONE).unwrap().unwrap();
    let version = version.as_str().unwrap();
    assert!(version.starts_with(&format!("{PRODUCT} {VERSION} on ")), "{version}");
    assert!(version.ends_with("-bit"), "{version}");
}

#[test]
fn the_words_of_the_grammar_are_those_of_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    let columns = [
        ("word", pg_type::TEXTOID),
        ("catcode", pg_type::CHAROID),
        ("barelabel", pg_type::BOOLOID),
        ("catdesc", pg_type::TEXTOID),
        ("baredesc", pg_type::TEXTOID),
    ];
    let columns = columns.map(|(n, t)| teseladb_rel_core::Attribute::new(n, t, -1, NONE));
    let desc = record::bless(s, &teseladb_rel_core::TupleDesc::new(columns.to_vec()));
    let info = s.function(teseladb_rel_core::functions::F_PG_GET_KEYWORDS).unwrap();
    let mut state = FnState::default();
    state.set.desc = Some(desc);
    let mut lines = Vec::new();
    loop {
        let call = &mut FnCall { args: &[], collation: NONE, info: &info, state: &mut state };
        let row = s.invoke(call).unwrap();
        if state.set.done {
            break;
        }
        let Row(row) = record::deform(s, &row.unwrap()).unwrap().1;
        let cells = row.into_iter().map(|cell| match cell.unwrap() {
            Datum::Char(c) => char::from(c).to_string(),
            Datum::Bool(b) => if b { "t" } else { "f" }.to_owned(),
            text => text.as_str().unwrap().to_owned(),
        });
        lines.push(cells.collect::<Vec<_>>().join(" "));
    }
    let all = Some(Datum::text(lines.join(",")));
    let sum = s.call(teseladb_rel_core::functions::F_MD5_TEXT, NONE, &[all]).unwrap().unwrap();
    assert_eq!((lines.len(), sum.as_str().unwrap()), (499, "4327b512faefcb998e04a689ce772c33"));
}

/// Gives a relation another kind.
fn change_kind(s: &mut Session, oid: Oid, kind: u8) {
    let row = s.need(CacheId::Reloid, &[oid.into()]).unwrap();
    let row = row.with(pg_class::RELKIND, Some(Datum::Char(kind)));
    s.catalog().update(s, pg_class::RELATION_RELATION_ID, row).unwrap();
}

/// A view with a column and the rule that shows a column of a table in it.
fn view(kit: &mut Kit, name: &str, column: (&str, Oid), table: Oid, shown: i16) -> Oid {
    let view = kit.table(name, &[column], &[]);
    let s = &mut kit.session;
    change_kind(s, view, pg_class::RELKIND_VIEW);
    let expr = Var { varno: 1, varattno: shown, vartype: column.1, ..Var::default() };
    let entry = TargetEntry { expr: Some(expr.into()), resno: 1, ..TargetEntry::default() };
    let query = Query {
        command_type: CmdType::CmdSelect,
        rtable: vec![RangeTblEntry { relid: table, ..RangeTblEntry::default() }.into()],
        target_list: vec![entry.into()],
        ..Query::default()
    };
    let action = to_text(&vec![Node::from(query)]);
    let rule = Row(vec![
        Some(Oid(90_000 + view.0).into()),
        Some("_RETURN".into()),
        Some(view.into()),
        Some(Datum::Char(b'1')),
        Some(Datum::Char(b'O')),
        Some(true.into()),
        Some("<>".into()),
        Some(action.into()),
    ]);
    s.catalog().insert(s, pg_rewrite::REWRITE_RELATION_ID, rule).unwrap();
    view
}

#[test]
fn a_place_is_looked_for_in_a_table_or_in_that_of_a_view() {
    let mut kit = kit();
    let column = [("a", INT4)];
    let table = kit.table("w29", &column, &[]);
    kit.index(table, "i29", &[1], false);
    let parts = kit.table("p29", &column, &[]);
    change_kind(&mut kit.session, parts, pg_class::RELKIND_PARTITIONED_TABLE);
    let composite = kit.table("c29", &column, &[]);
    change_kind(&mut kit.session, composite, pg_class::RELKIND_COMPOSITE_TYPE);
    let tid = pg_type::TIDOID;
    view(&mut kit, "v29", ("ctid", tid), table, -1);
    view(&mut kit, "u29", ("a", INT4), table, 1);
    view(&mut kit, "x29", ("ctid", tid), table, 1);
    view(&mut kit, "y29", ("ctid", INT4), table, 1);
    let s = &mut kit.session;
    let place = Datum::bytes([0, 0, 0, 0, 1, 0]);
    let latest = |s: &mut Session, name: &str| {
        let args = [(pg_type::TEXTOID, Some(name.into())), (tid, Some(place.clone()))];
        call(s, "currtid_byrelname", &args, false, NONE)
    };
    // Without rows it has no places.
    for name in ["w29", "v29"] {
        let error = "22023 tid (0, 1) is not valid for relation \"w29\"";
        assert_eq!(told(latest(s, name)), error);
    }
    let rel = s.relation(table).unwrap();
    s.store().insert(s, &rel, &Row(vec![Some(1.into())]), None).unwrap();
    assert_eq!(latest(s, "w29").unwrap(), Some(place.clone()));
    assert_eq!(latest(s, "v29").unwrap(), Some(place.clone()));
    for (name, error) in [
        ("u29", "0A000 currtid cannot handle views with no CTID"),
        ("x29", "XX000 currtid cannot handle this view"),
        ("y29", "0A000 ctid isn't of type TID"),
        (
            "i29",
            "42809 cannot open relation \"i29\" | This operation is not supported for indexes.",
        ),
        (
            "c29",
            "42809 cannot open relation \"c29\" | This operation is not supported for composite types.",
        ),
        ("p29", "0A000 cannot look at latest visible tid for relation \"public.p29\""),
        ("no29", "42P01 relation \"no29\" does not exist"),
    ] {
        assert_eq!(told(latest(s, name)), error);
    }
    s.user = Oid(11);
    assert_eq!(told(latest(s, "w29")), "42501 permission denied for table w29");
    assert_eq!(told(latest(s, "v29")), "42501 permission denied for view v29");
}
