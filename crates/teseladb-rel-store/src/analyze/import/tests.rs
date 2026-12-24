use std::fmt::Write;

use teseladb_rel_core::fmgr::FnState;
use teseladb_rel_core::foreign_sample::{KeptColumn, KeptStatistics};
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_attribute as a;
use teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::{
    self as t, BOOLOID, CHAROID, FLOAT4ARRAYOID, FLOAT4OID, FLOAT8ARRAYOID, INT2OID, INT4OID,
    JSONBOID, TEXTARRAYOID, TEXTOID,
};
use teseladb_rel_core::ids::{pg_index, pg_statistic_ext as ext, pg_statistic_ext_data as made};
use teseladb_rel_core::record::{Record, layouts};
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_nodes::{Const, Node, to_text};

use super::*;
use crate::analyze::tests::{db, set_column, value};
use crate::testing::Db;

/// A constant with the type of an expression: these functions ask nothing else of it.
fn stand_in(type_oid: Oid, collation: Oid) -> Node {
    Node::Const(Box::new(Const {
        consttype: type_oid,
        consttypmod: -1,
        constcollid: collation,
        constlen: -1,
        location: -1,
        ..Const::default()
    }))
}

fn declare(db: &mut Db, table: Oid, name: &str, (keys, kinds): (&[i16], &[u8]), of: Vec<Node>) {
    let s = &mut db.kit.session;
    let catalog = s.catalog();
    let oid = catalog.new_oid(s, ext::STATISTIC_EXT_RELATION_ID).unwrap();
    let kinds: Vec<Datum> = kinds.iter().map(|kind| Datum::Char(*kind)).collect();
    let kinds =
        teseladb_rel_core::array::Array::vector(CHAROID, kinds.into_iter().map(Some).collect());
    let row = Row(vec![
        Some(oid.into()),
        Some(table.into()),
        Some(name.into()),
        Some(Oid(2200).into()),
        Some(Oid(10).into()),
        Some(teseladb_rel_testkit::vector(INT2OID, keys)),
        None,
        Some(kinds.to_datum(ElementLayout::builtin(CHAROID).unwrap()).unwrap()),
        (!of.is_empty()).then(|| Datum::text(to_text(&Node::List(of)))),
    ]);
    catalog.insert(s, ext::STATISTIC_EXT_RELATION_ID, row).unwrap();
}

/// The table, the index and the statistics `cases.txt` was made with.
fn made_with() -> (Db, [Oid; 2]) {
    let mut db = db();
    let columns = [
        ("id", INT4OID),
        ("tags", TEXTARRAYOID),
        ("r", t::INT4RANGEOID),
        ("m", t::INT4MULTIRANGEOID),
        ("p", t::POINTOID),
        ("name", TEXTOID),
    ];
    let table = db.table(&columns, &["id"]);
    let default = DEFAULT_COLLATION_OID;
    for (column, collation) in [(2, default), (6, C_COLLATION_OID)] {
        set_column(&mut db, table, column, &[(a::ATTCOLLATION, collation.into())]);
    }
    // The catalogs of these tests have no system columns.
    let s = &mut db.kit.session;
    let catalog = s.catalog();
    let key = [(a::ATTRELID, table.into()), (a::ATTNUM, 1i16.into())];
    let first = catalog.scan(s, a::ATTRIBUTE_RELATION_ID, &key).unwrap().remove(0);
    let system = first.with(a::ATTNAME, Some("ctid".into())).with(a::ATTNUM, Some((-1i16).into()));
    catalog.insert(s, a::ATTRIBUTE_RELATION_ID, system).unwrap();
    let index = db.kit.index(table, "t_i", &[1, 6, 2], false);
    let expressions = vec![stand_in(INT4OID, Oid::INVALID), stand_in(TEXTOID, C_COLLATION_OID)];
    let changes = [
        (pg_index::INDKEY, teseladb_rel_testkit::vector(INT2OID, &[0i16, 6, 0])),
        (pg_index::INDEXPRS, Datum::text(to_text(&Node::List(expressions)))),
    ];
    db.change(pg_index::INDEX_RELATION_ID, index, &changes);
    let own = [("expr", Oid::INVALID), ("name", C_COLLATION_OID), ("expr1", C_COLLATION_OID)];
    for (number, (name, collation)) in (1..).zip(own) {
        let s = &mut db.kit.session;
        let catalog = s.catalog();
        let key = [(a::ATTRELID, index.into()), (a::ATTNUM, Datum::Int2(number))];
        let old = catalog.scan(s, a::ATTRIBUTE_RELATION_ID, &key).unwrap().remove(0);
        let new = old.with(a::ATTNAME, Some(name.into()));
        catalog.delete(s, a::ATTRIBUTE_RELATION_ID, &old).unwrap();
        catalog
            .insert(s, a::ATTRIBUTE_RELATION_ID, new.with(a::ATTCOLLATION, Some(collation.into())))
            .unwrap();
    }
    let (n, d, m, e) = (
        ext::STATS_EXT_NDISTINCT,
        ext::STATS_EXT_DEPENDENCIES,
        ext::STATS_EXT_MCV,
        ext::STATS_EXT_EXPRESSIONS,
    );
    let two = vec![stand_in(INT4OID, Oid::INVALID), stand_in(TEXTARRAYOID, default)];
    declare(&mut db, table, "s1", (&[1, 6], &[n, d, m, e]), two);
    declare(&mut db, table, "s2", (&[1, 6], &[n]), Vec::new());
    declare(&mut db, table, "s3", (&[1, 6], &[m]), Vec::new());
    db.kit.table("other", &[("a", INT4OID)], &[]);
    db.kit.table("w", &[("x", INT4OID)], &[]);
    // The catalogs of these tests have no types of their rows.
    let row_type = [(pg_class::RELTYPE, Oid(10029).into())];
    db.change(pg_class::RELATION_RELATION_ID, st::STATISTIC_RELATION_ID, &row_type);
    for relation in [table, index] {
        let none = [
            (pg_class::RELPAGES, 0.into()),
            (pg_class::RELTUPLES, (if relation == table { -1.0f32 } else { 0.0 }).into()),
        ];
        db.change(pg_class::RELATION_RELATION_ID, relation, &none);
    }
    let w = db.kit.session.lookup(CacheId::Relnamensp, &["w".into(), Oid(2200).into()]).unwrap();
    let view = [(pg_class::RELKIND, Datum::Char(pg_class::RELKIND_VIEW))];
    db.change(pg_class::RELATION_RELATION_ID, w.unwrap().oid(1).unwrap(), &view);
    (db, [table, index])
}

fn type_of(name: &str) -> Oid {
    match name {
        "text" => TEXTOID,
        "integer" => INT4OID,
        "smallint" => INT2OID,
        "boolean" => BOOLOID,
        "real" => FLOAT4OID,
        "double precision" => t::FLOAT8OID,
        "real[]" => FLOAT4ARRAYOID,
        "double precision[]" => FLOAT8ARRAYOID,
        "text[]" => TEXTARRAYOID,
        "jsonb" => JSONBOID,
        "pg_ndistinct" => t::PG_NDISTINCTOID,
        "pg_dependencies" => t::PG_DEPENDENCIESOID,
        _ => panic!("{name}"),
    }
}

/// A column as the reference writes it.
fn cell(s: &mut Session, type_oid: Oid, value: Option<&Datum>) -> String {
    let Some(value) = value else { return "-".into() };
    let output =
        if type_oid.is_valid() { s.type_info(type_oid).unwrap().io[1] } else { f::F_ARRAY_OUT };
    let text = s.call(output, Oid::INVALID, &[Some(value.clone())]).unwrap().unwrap();
    text.as_str().unwrap().to_owned()
}

fn row_text(s: &mut Session, row: &Row) -> String {
    let cells = (st::STAATTNUM..=st::STAVALUES5).map(|column| match row.get(column) {
        Some(Datum::Bool(b)) => u8::from(*b).to_string(),
        Some(Datum::Bytes(_)) => cell(s, Oid::INVALID, row.get(column)),
        Some(Datum::Float4(_)) => cell(s, FLOAT4OID, row.get(column)),
        Some(Datum::Int2(n)) => n.to_string(),
        Some(Datum::Int4(n)) => n.to_string(),
        Some(Datum::Oid(n)) => n.to_string(),
        _ => "-".into(),
    });
    cells.collect::<Vec<_>>().join("|")
}

/// What the catalogs say of all the statistics.
fn show(db: &mut Db, relations: [Oid; 2], out: &mut String) {
    let names = ["t", "t_i"];
    for (oid, name) in relations.iter().zip(names) {
        let row = db.rel(*oid).row.clone();
        let number = |column| row.need(column).unwrap().as_i32().unwrap();
        let (pages, visible) = (number(pg_class::RELPAGES), number(pg_class::RELALLVISIBLE));
        let frozen = number(pg_class::RELALLFROZEN);
        let tuples = row.need(pg_class::RELTUPLES).unwrap().as_f32().unwrap();
        writeln!(out, "rel|{name}|{pages}|{tuples}|{visible}|{frozen}").unwrap();
    }
    let s = &mut db.kit.session;
    let catalog = s.catalog();
    for (oid, name) in relations.iter().zip(names) {
        let key = [(st::STARELID, (*oid).into())];
        let mut rows = catalog.scan(s, st::STATISTIC_RELATION_ID, &key).unwrap();
        rows.sort_by_key(|row| {
            let number = row.need(st::STAATTNUM).unwrap().as_i16().unwrap();
            (number, row.need(st::STAINHERIT).unwrap().as_bool().unwrap())
        });
        for row in rows {
            writeln!(out, "{name}|{}", row_text(s, &row)).unwrap();
        }
    }
    let mut expressions = String::new();
    let mut statistics = catalog.scan(s, ext::STATISTIC_EXT_RELATION_ID, &[]).unwrap();
    statistics.sort_by_key(|row| row.need(ext::STXNAME).unwrap().as_str().unwrap().to_owned());
    for of in statistics {
        let name = of.need(ext::STXNAME).unwrap().as_str().unwrap();
        let key = [of.oid(ext::OID).unwrap().into(), false.into()];
        let Some(row) = s.lookup(CacheId::Statextdatastxoid, &key).unwrap() else { continue };
        let cells = [
            (made::STXDNDISTINCT, t::PG_NDISTINCTOID),
            (made::STXDDEPENDENCIES, t::PG_DEPENDENCIESOID),
            (made::STXDMCV, t::PG_MCV_LISTOID),
        ]
        .map(|(column, of)| cell(s, of, row.get(column)));
        writeln!(out, "ext|{name}|{}", cells.join("|")).unwrap();
        let Some(array) = row.get(made::STXDEXPR) else { continue };
        let layout = ElementLayout { length: -1, align: 8, storage: Storage::Bytes };
        let desc = s.relation(st::STATISTIC_RELATION_ID).unwrap().desc.clone();
        let layouts = layouts(s, &desc).unwrap();
        for one in teseladb_rel_core::array::Array::from_datum(array, layout).unwrap().values {
            let text = match one {
                Some(one) => row_text(s, &Record::from_datum(&one, &layouts).unwrap().row),
                None => ["-"; 30].join("|"),
            };
            writeln!(expressions, "expr|{name}|{text}").unwrap();
        }
    }
    out.push_str(&expressions);
}

fn tell(out: &mut String, kind: &str, e: &SqlError) {
    writeln!(out, "{kind} {}: {}", e.code.as_str(), e.message).unwrap();
    for (name, text) in [("DETAIL", &e.fields.detail), ("HINT", &e.fields.hint)] {
        if let Some(text) = text {
            writeln!(out, "{name} {text}").unwrap();
        }
    }
}

/// `cases.txt` has calls with what the reference answers, and what its catalogs say after some of them.
#[test]
fn statistics_are_put_back_as_in_the_reference() {
    let (mut db, relations) = made_with();
    db.begin();
    let cases = include_str!("cases.txt").trim_end_matches('\n').strip_prefix("> ").unwrap();
    let mut calls = 0;
    for case in cases.split("\n> ") {
        let case = format!("{case}\n");
        let (call, _) = case.split_once('\n').unwrap();
        let mut found = format!("{call}\n");
        if call == "show" {
            show(&mut db, relations, &mut found);
            assert_eq!(found, case);
            continue;
        }
        let mut parts = call.split('\t');
        let function = parts.next().unwrap();
        let pairs = function.starts_with("pg_restore");
        let (mut args, mut types) = (Vec::new(), Vec::new());
        for part in parts {
            let (name, rest) = part.split_once(':').unwrap();
            let (of, text) = rest.split_once(':').unwrap();
            if pairs {
                args.push(Some(name.into()));
                types.push(TEXTOID);
            }
            types.push(type_of(of));
            args.push((text != "(null)").then(|| match of {
                "text" => text.into(),
                _ => value(&mut db, type_of(of), text),
            }));
        }
        let s = &mut db.kit.session;
        let function = match function {
            "pg_restore_relation_stats" => f::F_PG_RESTORE_RELATION_STATS,
            "pg_restore_attribute_stats" => f::F_PG_RESTORE_ATTRIBUTE_STATS,
            "pg_restore_extended_stats" => f::F_PG_RESTORE_EXTENDED_STATS,
            "pg_clear_relation_stats" => f::F_PG_CLEAR_RELATION_STATS,
            "pg_clear_attribute_stats" => f::F_PG_CLEAR_ATTRIBUTE_STATS,
            _ => f::F_PG_CLEAR_EXTENDED_STATS,
        };
        let mut info = (*s.function(function).unwrap()).clone();
        info.arg_types = types;
        let (info, state) = (&info, &mut FnState::default());
        let answer = s.invoke(&mut FnCall { args: &args, collation: Oid::INVALID, info, state });
        for notice in db.kit.notices.take() {
            tell(&mut found, "WARNING", &notice);
        }
        match answer {
            Ok(Some(Datum::Bool(b))) => writeln!(found, "= {b}").unwrap(),
            Ok(_) => writeln!(found, "= ").unwrap(),
            Err(e) => tell(&mut found, "ERROR", &e),
        }
        assert_eq!(found, case);
        calls += 1;
    }
    assert!(calls > 100);
}

#[test]
fn only_who_maintains_a_table_changes_its_statistics() {
    let (mut db, [table, _]) = made_with();
    db.begin();
    db.name_database();
    let s = &mut db.kit.session;
    s.user = Oid(16_999);
    let e = may_change(s, table).unwrap_err();
    assert_eq!(
        (e.code, &*e.message),
        (states::INSUFFICIENT_PRIVILEGE, "permission denied for table t")
    );
}

#[test]
fn the_names_and_values_come_in_pairs() {
    let mut db = db();
    let s = &mut db.kit.session;
    let mut ask = |types: Vec<Oid>, args: &[Option<Datum>], variadic: bool| {
        let mut info = (*s.function(f::F_PG_RESTORE_RELATION_STATS).unwrap()).clone();
        info.arg_types = types;
        info.variadic = variadic;
        let (info, state) = (&info, &mut FnState::default());
        let e = s.invoke(&mut FnCall { args, collation: Oid::INVALID, info, state }).unwrap_err();
        (e.code, e.message)
    };
    let invalid = states::INVALID_PARAMETER_VALUE;
    let odd = (invalid, "variadic arguments must be name/value pairs".to_owned());
    assert_eq!(ask(vec![TEXTOID], &[Some("relname".into())], false), odd);
    assert_eq!(ask(vec![TEXTARRAYOID], &[None], true), odd);
    let null = (states::NULL_VALUE_NOT_ALLOWED, "name at variadic position 1 is null".to_owned());
    assert_eq!(ask(vec![TEXTOID; 2], &[None, Some("t".into())], false), null);
    let text = "name at variadic position 1 has type integer, expected type text".to_owned();
    let args = [Some(1.into()), Some("t".into())];
    assert_eq!(ask(vec![INT4OID, TEXTOID], &args, false), (states::DATATYPE_MISMATCH, text));
    // An array of all of them, and literals without a type.
    let missing = (invalid, "argument \"relname\" must not be null".to_owned());
    let array = teseladb_rel_testkit::vector(TEXTOID, &["schemaname", "public"]);
    assert_eq!(ask(vec![TEXTARRAYOID], &[Some(array)], true), missing);
    let args = [Some("schemaname".into()), Some("public".into())];
    assert_eq!(ask(vec![UNKNOWNOID; 2], &args, false), missing);
}

#[test]
fn what_another_place_keeps_of_a_table_takes_the_place_of_what_there_was() {
    let (mut db, [table, index]) = made_with();
    db.begin();
    let values = |list: [(usize, &str); 7]| {
        let mut values: [Option<String>; 13] = Default::default();
        list.into_iter().for_each(|(n, text)| values[n] = Some(text.to_owned()));
        values
    };
    let mut kept = KeptStatistics {
        version: 190_000,
        pages: 7,
        rows: 40.0,
        columns: vec![KeptColumn {
            number: 1,
            name: "id".into(),
            values: values([
                (0, "0.25"),
                (1, "4"),
                (2, "-1"),
                (3, "{1,2}"),
                (4, "{0.5,0.25}"),
                (5, "{3,4,5}"),
                (6, "0.5"),
            ]),
        }],
    };
    let rel = db.rel(table);
    assert!(import_fetched(&mut db.kit.session, &rel, &kept, true).unwrap());
    let told = db.kit.notices.take();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].severity, Severity::Info);
    assert_eq!(told[0].message, "finished importing statistics for foreign table \"public.t\"");
    let shown = |db: &mut Db| {
        let mut out = String::new();
        show(db, [table, index], &mut out);
        out
    };
    let after = shown(&mut db);
    let lines: Vec<&str> = after.lines().collect();
    assert_eq!(lines[0], "rel|t|7|40|0|0");
    let (common, bounds) = ("{0.5,0.25}", "{3,4,5}");
    assert!(lines[2].starts_with("t|1|0|0.25|4|-1|1|2|3|0|0|96|97|97|0|0|"), "{}", lines[2]);
    assert!(lines[2].contains(common) && lines[2].contains(bounds), "{}", lines[2]);

    // Nothing is left of what it had when there is less now, and the size stays when a column is wrong.
    kept.pages = 9;
    kept.columns[0].values = values([
        (0, "0"),
        (1, "4"),
        (2, "3"),
        (3, "{1,2}"),
        (4, "{0.5}"),
        (5, "{3,4,5}"),
        (6, "0.5"),
    ]);
    assert!(!import_fetched(&mut db.kit.session, &rel, &kept, true).unwrap());
    let told: Vec<String> = db.kit.notices.take().into_iter().map(|n| n.message).collect();
    let failed = "could not import statistics for foreign table \"public.t\" --- attribute \
                  statistics import failed for column \"id\" of this foreign table";
    assert_eq!(told.last().map(String::as_str), Some(failed));
    let after = shown(&mut db);
    assert!(after.starts_with("rel|t|7|40|0|0\n") && !after.contains(common), "{after}");

    kept.columns.clear();
    kept.rows = f64::NAN;
    assert!(!import_fetched(&mut db.kit.session, &rel, &kept, true).unwrap());
    let last = db.kit.notices.take().pop().unwrap();
    assert!(last.message.ends_with("relation statistics import failed for this foreign table"));
    let text = Some("nothing".to_owned());
    kept.columns = vec![KeptColumn { number: 1, name: "id".into(), ..KeptColumn::default() }];
    kept.columns[0].values[0] = text;
    let e = import_fetched(&mut db.kit.session, &rel, &kept, true).unwrap_err();
    assert_eq!(e.message, "invalid input syntax for type real: \"nothing\"");
}
