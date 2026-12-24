use teseladb_rel_core::extended_stats::McvList;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_collation::C_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::{INT2OID, INT4OID, NUMERICOID, TEXTOID};
use teseladb_rel_core::record;
use teseladb_rel_nodes::{Const, to_text};

use super::*;
use crate::analyze::relation;
use crate::analyze::tests::{db, row_text, set_column, value};
use crate::testing::Db;

/// A constant that stands for an expression, as these tests evaluate it.
fn stand_in(type_oid: Oid, collation: Oid) -> Node {
    Node::Const(Box::new(Const {
        consttype: type_oid,
        consttypmod: -1,
        constcollid: collation,
        constlen: 4,
        constbyval: true,
        constvalue: None,
        location: -1,
    }))
}

/// Declares some statistics.
fn declare(
    db: &mut Db,
    (table, name): (Oid, &str),
    columns: &[i16],
    kinds: &[u8],
    (expressions, target): (Vec<Node>, Option<i16>),
) -> Oid {
    let s = &mut db.kit.session;
    let catalog = s.catalog();
    let oid = catalog.new_oid(s, ext::STATISTIC_EXT_RELATION_ID).unwrap();
    let list = |of: Oid, values: Vec<Datum>| {
        let array = Array::vector(of, values.into_iter().map(Some).collect());
        array.to_datum(ElementLayout::builtin(of).unwrap()).unwrap()
    };
    let expressions = (!expressions.is_empty()).then(|| to_text(&Node::List(expressions)));
    let row = Row(vec![
        Some(oid.into()),
        Some(table.into()),
        Some(name.into()),
        Some(Oid(2200).into()),
        Some(Oid(10).into()),
        Some(list(INT2OID, columns.iter().map(|c| (*c).into()).collect())),
        target.map(Datum::from),
        Some(list(CHAROID, kinds.iter().map(|k| Datum::Char(*k)).collect())),
        expressions.map(Datum::text),
    ]);
    catalog.insert(s, ext::STATISTIC_EXT_RELATION_ID, row).unwrap();
    oid
}

fn text(s: &mut Session, function: Oid, value: Option<Datum>) -> String {
    let Some(value) = value else { return "-".into() };
    s.call(function, Oid::INVALID, &[Some(value)]).unwrap().unwrap().as_str().unwrap().to_owned()
}

/// `reference.txt` has what the reference works out for these same rows and statistics.
#[test]
fn the_statistics_of_several_columns_are_those_of_the_reference() {
    let mut db = db();
    let columns =
        [("a", INT4OID), ("b", INT4OID), ("c", TEXTOID), ("d", NUMERICOID), ("e", INT4OID)];
    let t = db.table(&columns, &["e"]);
    set_column(&mut db, t, 3, &[(pg_attribute::ATTCOLLATION, C_COLLATION_OID.into())]);
    db.kit.session.slot::<Pipeline>().evaluate = |_, node, row| {
        if matches!(node, Node::Const(c) if c.consttype == TEXTOID) {
            let with = |c: &Datum| Ok(format!("{}z", c.as_str()?).into());
            return row.get(3).map(with).transpose();
        }
        Ok(Some((row.need(1)?.as_i32()? + 1).into()))
    };
    let rows = (0..1000)
        .map(|i| {
            let c = match i {
                _ if i % 50 == 0 => Some("x".repeat(2000)),
                _ if i % 14 < 3 => None,
                _ => Some(format!("v{}", i % 14)),
            };
            let d = value(&mut db, NUMERICOID, &format!("{}.5", i % 3));
            let (a, b) = (i % 7, i % 7 / 2);
            vec![Some(a.into()), Some(b.into()), c.map(Datum::from), Some(d), Some(i.into())]
        })
        .collect();
    db.rows(t, rows);
    let all = [ext::STATS_EXT_NDISTINCT, ext::STATS_EXT_DEPENDENCIES, ext::STATS_EXT_MCV];
    let one = ext::STATS_EXT_EXPRESSIONS;
    let sum = || stand_in(INT4OID, Oid::INVALID);
    db.begin();
    let s1 = declare(&mut db, (t, "s1"), &[1, 2, 3, 4], &all, (vec![], None));
    let two = (vec![sum(), stand_in(TEXTOID, C_COLLATION_OID)], Some(5));
    let s2 = declare(&mut db, (t, "s2"), &[2], &[all[0], all[2], one], two);
    // The catalogs of these tests have no types of their rows.
    let row_type = [(pg_class::RELTYPE, Oid(10029).into())];
    db.change(pg_class::RELATION_RELATION_ID, pg_statistic::STATISTIC_RELATION_ID, &row_type);
    let s3 = declare(&mut db, (t, "s3"), &[], &[one], (vec![sum()], None));
    db.commit();
    // Twice: the second time over the ones there are.
    for _ in 0..2 {
        db.begin();
        relation(&mut db.kit.session, t, &Options::default()).unwrap();
        db.commit();
    }
    let s = &mut db.kit.session;
    let mut rows = Vec::new();
    for oid in [s1, s2, s3] {
        rows.push(s.need(CacheId::Statextdatastxoid, &[oid.into(), false.into()]).unwrap());
    }
    let mut found = Vec::new();
    for (column, function) in [
        (made::STXDNDISTINCT, f::F_PG_NDISTINCT_OUT),
        (made::STXDDEPENDENCIES, f::F_PG_DEPENDENCIES_OUT),
        (made::STXDMCV, f::F_PG_MCV_LIST_OUT),
    ] {
        for row in &rows {
            found.push(text(s, function, row.get(column).cloned()));
        }
    }
    let list = McvList::from_datum(s, rows[1].need(made::STXDMCV).unwrap()).unwrap();
    for (i, item) in list.items.iter().enumerate() {
        let values: Vec<_> = item
            .values
            .iter()
            .map(|v| match v {
                None => "NULL".into(),
                Some(Datum::Int4(n)) => n.to_string(),
                Some(text) => text.as_str().unwrap().to_owned(),
            })
            .collect();
        let nulls: Vec<_> =
            item.values.iter().map(|v| if v.is_none() { "t" } else { "f" }).collect();
        found.push(format!(
            "{i}|{{{}}}|{{{}}}|{}|{}",
            values.join(","),
            nulls.join(","),
            item.frequency,
            item.base_frequency
        ));
    }
    for row in &rows {
        let Some(array) = row.get(made::STXDEXPR) else { continue };
        for one in Array::from_datum(array, ROW).unwrap().values {
            let desc = s.relation(pg_statistic::STATISTIC_RELATION_ID).unwrap().desc.clone();
            let layouts = record::layouts(s, &desc).unwrap();
            let one = record::Record::from_datum(&one.unwrap(), &layouts).unwrap();
            found.push(row_text(s, &one.row));
        }
    }
    let expected: Vec<_> = include_str!("reference.txt").lines().collect();
    assert_eq!(found.len(), expected.len());
    for (found, expected) in found.iter().zip(expected) {
        assert_eq!(found, expected);
    }
}

#[test]
fn statistics_of_a_column_that_is_not_looked_at_are_not_made() {
    let mut db = db();
    let t = db.table(&[("a", INT4OID), ("b", INT4OID)], &["a"]);
    db.rows(t, vec![vec![Some(1.into()), Some(2.into())]]);
    db.begin();
    let kinds = [ext::STATS_EXT_NDISTINCT];
    let oid = declare(&mut db, (t, "s1"), &[1, 2], &kinds, (vec![], None));
    let columns = Some(vec!["a".to_owned()]);
    let options = Options { columns, ..Options::default() };
    relation(&mut db.kit.session, t, &options).unwrap();
    let auto = Options { auto: true, ..options };
    relation(&mut db.kit.session, t, &auto).unwrap();
    db.commit();
    let notices = db.kit.notices.take();
    let told: Vec<_> = notices.iter().map(|n| &*n.message).collect();
    let text = "statistics object \"public.s1\" could not be computed for relation \"public.t\"";
    assert_eq!(told, [text]);
    let key = [oid.into(), false.into()];
    assert!(db.kit.session.lookup(CacheId::Statextdatastxoid, &key).unwrap().is_none());
}

/// `texts.txt` has some texts of both types with the details of their errors, or how they are written after `=`.
#[test]
fn the_texts_are_read_as_in_the_reference() {
    let mut db = db();
    let s = &mut db.kit.session;
    for line in include_str!("texts.txt").lines() {
        let parts: Vec<_> = line.split('\t').collect();
        let [name, text, expected] = parts[..] else { panic!("{line}") };
        let (read, write) = if name == "pg_ndistinct" {
            (f::F_PG_NDISTINCT_IN, f::F_PG_NDISTINCT_OUT)
        } else {
            (f::F_PG_DEPENDENCIES_IN, f::F_PG_DEPENDENCIES_OUT)
        };
        match s.call(read, Oid::INVALID, &[Some(text.into())]) {
            Ok(value) => {
                let written = s.call(write, Oid::INVALID, &[value]).unwrap().unwrap();
                assert_eq!(format!("= {}", written.as_str().unwrap()), expected, "{text}");
            }
            Err(e) => {
                assert_eq!(e.code, states::INVALID_TEXT_REPRESENTATION);
                assert_eq!(e.message, format!("malformed {name}: \"{text}\""));
                assert_eq!(e.fields.detail.as_deref(), Some(expected), "{text}");
            }
        }
    }
    let refused = s.call(f::F_PG_MCV_LIST_IN, Oid::INVALID, &[Some("x".into())]);
    assert_eq!(refused.unwrap_err().message, "cannot accept a value of type pg_mcv_list");
}
