use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_am;
use teseladb_rel_core::ids::pg_type::{
    INT4ARRAYOID, INT4OID, TEXTARRAYOID, TEXTOID, TSQUERYOID, TSVECTOROID,
};
use teseladb_rel_core::index_support::{GinConsistent, GinQuery, GinValue, Ternary, context};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, FnTable, Oid, functions as f, states};

use crate::kv::memory::MemoryKv;
use crate::testing::{Db, by, condition};

const OPERATORS: [Oid; 4] =
    [f::F_ARRAYOVERLAP, f::F_ARRAYCONTAINS, f::F_ARRAYCONTAINED, f::F_ARRAY_EQ];

fn functions() -> FnTable {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    crate::register(&mut table);
    table
}

fn array<T: Clone + Into<Datum>>(element: Oid, values: &[Option<T>]) -> Datum {
    let values = values.iter().map(|v| v.clone().map(Into::into)).collect();
    Array::vector(element, values).to_datum(ElementLayout::builtin(element).unwrap()).unwrap()
}

fn ints(values: &[Option<i32>]) -> Datum {
    array(INT4OID, values)
}

fn key(column: i16, strategy: u16, value: Datum) -> ScanKey {
    let function = OPERATORS[usize::from(strategy) - 1];
    ScanKey {
        function,
        collation: Oid(100),
        ..condition(column, strategy, INT4ARRAYOID, Some(value))
    }
}

/// The rows an operator takes, one by one.
fn one_by_one(db: &mut Db, t: Oid, column: i16, key: &ScanKey) -> Vec<i32> {
    let mut out = Vec::new();
    for row in db.all(t) {
        let Some(value) = row.row.get(column) else { continue };
        let args = [Some(value.clone()), key.argument.clone()];
        let met = db.kit.session.call(key.function, key.collation, &args).unwrap();
        if met == Some(true.into()) {
            out.push(row.row.need(1).unwrap().as_i32().unwrap());
        }
    }
    out
}

/// Arrays of up to four numbers below seven, some of them null, and some rows without one.
fn table() -> (Db, Oid, Oid) {
    let mut db = Db::with(&MemoryKv::new(), functions());
    teseladb_rel_types::prepare(&mut db.kit.session);
    let t = db.table(&[("id", INT4OID), ("a", INT4ARRAYOID), ("b", TEXTARRAYOID)], &["id"]);
    let row = |i: i32| {
        let numbers: Vec<Option<i32>> =
            (0..i % 5).map(|n| Some((i * 5 + n * n * 3) % 7).filter(|v| *v != 6)).collect();
        let words: Vec<Option<String>> =
            (0..i % 3).map(|n| Some(format!("w{}", i % 4 + n))).collect();
        vec![Some(i.into()), (i % 11 != 0).then(|| ints(&numbers)), Some(array(TEXTOID, &words))]
    };
    // Half before the index and half after.
    db.rows(t, (1..=60).map(row).collect());
    let index = db.index_of((t, pg_am::GIN_AM_OID), &[2, 3], &[INT4OID, TEXTOID]).unwrap();
    db.rows(t, (61..=120).map(row).collect());
    (db, t, index)
}

#[test]
fn every_operator_of_arrays_finds_its_rows() {
    let (mut db, t, index) = table();
    let queries: [&[Option<i32>]; 8] = [
        &[],
        &[Some(1)],
        &[Some(1), Some(4)],
        &[Some(0), Some(3), Some(5)],
        &[None],
        &[Some(2), None],
        &[Some(99)],
        &[Some(0), Some(1), Some(2), Some(3), Some(4), Some(5)],
    ];
    for strategy in 1..=4 {
        let mut some = 0;
        for query in queries {
            let key = key(1, strategy, ints(query));
            let wanted = one_by_one(&mut db, t, 2, &key);
            assert_eq!(db.firsts(t, by(index, vec![key])), wanted, "{strategy}: {query:?}");
            some += usize::from(!wanted.is_empty());
        }
        assert!(some >= 2, "{strategy}: {some}");
    }
}

#[test]
fn several_conditions_are_met_at_once() {
    let (mut db, t, index) = table();
    let words = array(TEXTOID, &[Some("w1")]);
    // The third contains everything, so it only counts for the rows without array.
    let lists = [
        vec![key(1, 1, ints(&[Some(1), Some(2)])), key(2, 2, words.clone())],
        vec![key(1, 2, ints(&[Some(3)])), key(1, 1, ints(&[Some(5)]))],
        vec![key(1, 2, ints(&[])), key(2, 2, words)],
        vec![key(1, 2, ints(&[])), key(1, 1, ints(&[Some(5)]))],
    ];
    for keys in lists {
        let mut wanted: Vec<i32> = (1..=120).collect();
        for key in &keys {
            let met = one_by_one(&mut db, t, key.column + 1, key);
            wanted.retain(|id| met.contains(id));
        }
        assert!(!wanted.is_empty());
        assert_eq!(db.firsts(t, by(index, keys)), wanted);
    }
    // Without conditions every row comes, those without a value too.
    assert_eq!(db.firsts(t, by(index, vec![])), (1..=120).collect::<Vec<_>>());
    let null = ScanKey { argument: None, ..key(1, 1, ints(&[])) };
    assert!(db.firsts(t, by(index, vec![null])).is_empty());
}

#[test]
fn a_limit_leaves_out_some_rows_of_what_many_have() {
    let mut db = Db::with(&MemoryKv::new(), functions());
    teseladb_rel_types::prepare(&mut db.kit.session);
    let t = db.table(&[("id", INT4OID), ("a", INT4ARRAYOID)], &["id"]);
    let row = |i: i32| {
        let few = (i % 100 == 0).then_some(Some(2));
        let numbers: Vec<_> = [Some(1), Some(3)].into_iter().chain(few).collect();
        vec![Some(i.into()), Some(ints(&numbers))]
    };
    db.rows(t, (1..=3000).map(row).collect());
    let index = db.index_of((t, pg_am::GIN_AM_OID), &[2], &[INT4OID]).unwrap();
    let contains = |numbers: &[Option<i32>]| vec![key(1, 2, ints(numbers))];
    let mut found = |limit: &str, numbers: &[Option<i32>]| {
        db.kit.session.guc.set("gin_fuzzy_search_limit", limit);
        db.firsts(t, by(index, contains(numbers))).len()
    };
    assert_eq!(found("0", &[Some(1)]), 3000);
    let few = found("50", &[Some(1)]);
    assert!((10..=150).contains(&few), "{few}");
    // Those of an element with a few rows are all given, also when others have many.
    assert_eq!(found("50", &[Some(2)]), 30);
    assert_eq!(found("50", &[Some(1), Some(2)]), 30);
    // With two elements each one keeps more, and a row needs both.
    let both = found("500", &[Some(1), Some(3)]);
    assert!((150..=600).contains(&both), "{both}");
    assert_eq!(found("5000", &[Some(1)]), 3000);
}

#[test]
fn a_change_moves_the_entries_of_a_row() {
    let (mut db, t, index) = table();
    let nine = || vec![key(1, 2, ints(&[Some(9)]))];
    let row = db.all(t).remove(3);
    db.begin();
    db.update(t, &row.id, vec![Some(4.into()), Some(ints(&[Some(9), Some(9), None])), None]);
    db.next();
    assert_eq!(db.firsts(t, by(index, nine())), [4]);
    db.rollback();
    assert!(db.firsts(t, by(index, nine())).is_empty());
    db.begin();
    db.update(t, &row.id, vec![Some(500.into()), Some(ints(&[Some(9)])), None]);
    db.commit();
    assert_eq!(db.firsts(t, by(index, nine())), [500]);
    let row = db.all(t).pop().unwrap();
    db.begin();
    db.delete(t, &row.id);
    db.commit();
    assert!(db.firsts(t, by(index, nine())).is_empty());
}

#[test]
fn an_element_too_long_is_refused() {
    let (mut db, t, _) = table();
    // Letters that do not compress. The sizes and the message are those of the reference.
    let mixed = |n: usize| -> String {
        let mut seed = 7_u32;
        let mut letter = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            char::from(b'!' + (seed >> 16) as u8 % 90)
        };
        (0..n).map(|_| letter()).collect()
    };
    let rel = db.rel(t);
    db.begin();
    let mut id = 900;
    let mut insert = |word: String| {
        id += 1;
        let row = vec![Some(id.into()), None, Some(array(TEXTOID, &[Some(word)]))];
        let s = &mut db.kit.session;
        s.store().insert(s, &rel, &teseladb_rel_core::Row(row), None)
    };
    insert(mixed(2696)).unwrap();
    insert("x".repeat(2712)).unwrap();
    for (length, size) in [(2697, 2720), (2712, 2728)] {
        let error = insert(mixed(length)).unwrap_err();
        assert_eq!(error.code, states::PROGRAM_LIMIT_EXCEEDED);
        let message = format!("index row size {size} exceeds maximum 2712 for index \"t_1\"");
        assert_eq!(error.message, message);
    }
}

/// Documents that are words with spaces between them, and queries of the prefixes that all of them need.
fn documents() -> FnTable {
    let mut table = functions();
    table.add(&[
        ("gin_extract_tsvector", |_, c| {
            let text = c.arg(0)?.as_str()?;
            let keys = text.split_whitespace().map(|w| Some(w.into())).collect();
            context::<GinValue>(c)?.set().keys = keys;
            Ok(None)
        }),
        ("gin_extract_tsquery", |_, c| {
            let text = c.arg(0)?.as_str()?;
            let keys: Vec<_> = text.split_whitespace().map(|w| Some(w.into())).collect();
            let call = context::<GinQuery>(c)?;
            let mut call = call.set();
            call.partial = vec![true; keys.len()];
            call.keys = keys;
            Ok(None)
        }),
        ("gin_cmp_prefix", |_, c| {
            let (prefix, word) = (c.arg_bytes(0)?, c.arg_bytes(1)?);
            Ok(Some(i32::from(!word.starts_with(prefix)).into()))
        }),
        ("gin_tsquery_consistent", |_, c| {
            let call = context::<GinConsistent>(c)?;
            call.set().recheck = false;
            let all = call.get().check.iter().all(|c| *c == Ternary::True);
            Ok(Some(all.into()))
        }),
        ("gin_tsquery_triconsistent", |_, c| {
            let call = context::<GinConsistent>(c)?;
            let least = call.get().check.iter().copied().min_by_key(|c| match c {
                Ternary::False => 0,
                Ternary::Maybe => 1,
                Ternary::True => 2,
            });
            call.set().answer = least.unwrap_or_default();
            Ok(None)
        }),
    ]);
    table
}

#[test]
fn a_range_of_elements_is_one_element_of_a_query() {
    let mut db = Db::with(&MemoryKv::new(), documents());
    let t = db.table(&[("id", INT4OID), ("d", TSVECTOROID)], &["id"]);
    let index = db.index_of((t, pg_am::GIN_AM_OID), &[2], &[TEXTOID]).unwrap();
    let texts = ["star stone", "sta", "stone sty", "tar", "stark stars", ""];
    let row = |(i, text): (usize, &&str)| vec![Some((i as i32 + 1).into()), Some((*text).into())];
    db.rows(t, texts.iter().enumerate().map(row).collect());
    let mut find = |query: &str| {
        let key = condition(1, 1, TSQUERYOID, Some(query.into()));
        db.firsts(t, by(index, vec![key]))
    };
    assert_eq!(find("star"), [1, 5]);
    assert_eq!(find("sta"), [1, 2, 5]);
    assert_eq!(find("sto st"), [1, 3]);
    assert_eq!(find("t"), [4]);
    assert!(find("u").is_empty());
}
