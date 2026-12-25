use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::{INT4OID, OIDOID, TEXTOID};
use teseladb_rel_core::ids::{pg_am, pg_class, pg_opclass};
use teseladb_rel_core::index_method::{
    ExtensionMethod, Match, MethodAnswer, SearchColumn, SearchIndex, SearchMethod, SearchRows,
    Searches,
};
use teseladb_rel_core::index_support::{PLACEHOLDER, context};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::{Direction, ScanKey, ScanSpec};
use teseladb_rel_core::{
    Datum, FnTable, Oid, Row, Session, SqlError, SqlResult, functions as f, states,
};

use crate::kv::Kv;
use crate::kv::memory::MemoryKv;
use crate::testing::{Db, by, condition};

use super::FIRST;

const METHOD: Oid = Oid(50_001);
const CLASS: Oid = Oid(50_003);

/// The strategy of a word, and that of the equality of a column, which the method leaves whole to the store.
const WORD: u16 = 1;
const SAME: u16 = 2;

/// What the entry of a row has besides its texts.
const TOLD: &[u8] = b" #";

thread_local! {
    /// How many rows were put in the rows in memory since this was looked at.
    static PUT: Cell<usize> = const { Cell::new(0) };
    /// How many entries were made with what only another one knows.
    static ASKED: Cell<usize> = const { Cell::new(0) };
}

/// A search of the tests: a row meets a word when some column has it, and has the score of how many times it does.
#[derive(Debug)]
struct Words {
    columns: Vec<SearchColumn>,
}

impl SearchIndex for Words {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn entry(&self, s: &mut Session, values: &[Option<Datum>]) -> SqlResult<Option<Vec<u8>>> {
        ASKED.set(ASKED.get() + 1);
        Ok(self.name_of(s, values)?.map(|name| [name.as_slice(), TOLD].concat()))
    }

    fn name_in(&self, entry: &[u8]) -> SqlResult<Vec<u8>> {
        Ok(entry.strip_suffix(TOLD).unwrap().to_vec())
    }

    fn asks(&self) -> bool {
        true
    }

    fn name_of(&self, _: &mut Session, values: &[Option<Datum>]) -> SqlResult<Option<Vec<u8>>> {
        assert_eq!(values.len(), self.columns.len());
        let texts = values.iter().flatten().map(Datum::as_str).collect::<SqlResult<Vec<_>>>()?;
        Ok((!texts.is_empty()).then(|| texts.join(" ").into_bytes()))
    }

    fn prepare(&self, _: &mut Session, keys: &[ScanKey]) -> SqlResult<Vec<ScanKey>> {
        Ok(keys.iter().filter(|k| k.strategy == WORD).cloned().collect())
    }

    fn rows(&self) -> Box<dyn SearchRows> {
        Box::new(Texts::default())
    }
}

/// The texts of the rows.
#[derive(Debug, Default)]
struct Texts(BTreeMap<Vec<u8>, Vec<u8>>);

impl SearchRows for Texts {
    fn put(&mut self, key: &[u8], entry: Option<&[u8]>) -> SqlResult<()> {
        PUT.set(PUT.get() + 1);
        match entry {
            Some(entry) => self.0.insert(key.to_vec(), entry.to_vec()),
            None => self.0.remove(key),
        };
        Ok(())
    }

    fn entry(&self, key: &[u8]) -> SqlResult<Option<Vec<u8>>> {
        Ok(self.0.get(key).cloned())
    }

    fn find(&self, keys: &[ScanKey], most: Option<usize>) -> SqlResult<Vec<Match>> {
        let mut found = Vec::new();
        for (key, entry) in &self.0 {
            let text = String::from_utf8_lossy(entry);
            let count = |k: &ScanKey| {
                let word = k.argument.as_ref().and_then(|a| a.as_str().ok()).unwrap_or_default();
                text.split(' ').filter(|w| *w == word).count()
            };
            let counts: Vec<usize> = keys.iter().map(count).collect();
            if counts.iter().all(|c| *c > 0) {
                let score = counts.iter().sum::<usize>() as f32;
                found.push(Match { key: key.clone(), entry: entry.as_slice().into(), score });
            }
        }
        found.sort_by(|a, b| b.score.total_cmp(&a.score));
        found.truncate(most.unwrap_or(usize::MAX));
        Ok(found)
    }

    fn bytes(&self) -> u64 {
        self.0.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum()
    }
}

fn open(
    _: &mut Session,
    columns: &[SearchColumn],
    options: &[(String, String)],
) -> SqlResult<Rc<dyn SearchIndex>> {
    if let Some((_, language)) = options.iter().find(|(name, _)| name == "language") {
        let text = format!("no language {language}");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    Ok(Rc::new(Words { columns: columns.to_vec() }))
}

/// The handler takes the place of a function of the catalogs that these tests do not use.
fn functions() -> FnTable {
    let mut table = FnTable::default();
    crate::register(&mut table);
    teseladb_rel_types::register(&mut table);
    table.add(&[("point_above", |_, c| {
        let method = SearchMethod {
            name: "words",
            options: &["language"],
            searches: &[WORD],
            score: "word_score",
            open,
        };
        context::<MethodAnswer>(c)?.set().0 = Some(ExtensionMethod::Search(method));
        Ok(Some(PLACEHOLDER))
    })]);
    table
}

fn made(texts: &[(Option<&str>, Option<&str>)]) -> (Db, Oid) {
    made_in(&MemoryKv::default(), texts)
}

fn made_in(kv: &MemoryKv, texts: &[(Option<&str>, Option<&str>)]) -> (Db, Oid) {
    let mut db = Db::with(kv, functions());
    let table = db.table(&[("id", INT4OID), ("title", TEXTOID), ("body", TEXTOID)], &["id"]);
    let s = &mut db.kit.session;
    let mut add = |catalog, columns: i32, values: &[(i16, Datum)]| {
        let row = Row(vec![None; columns as usize]);
        let row = values.iter().fold(row, |row, (at, v)| row.with(*at, Some(v.clone())));
        s.catalog().insert(s, catalog, row).unwrap();
    };
    add(
        pg_am::ACCESS_METHOD_RELATION_ID,
        pg_am::NATTS_PG_AM,
        &[
            (pg_am::OID, METHOD.into()),
            (pg_am::AMNAME, "words".into()),
            (pg_am::AMHANDLER, f::F_POINT_ABOVE.into()),
            (pg_am::AMTYPE, pg_am::AMTYPE_INDEX.into()),
        ],
    );
    add(
        pg_opclass::OPERATOR_CLASS_RELATION_ID,
        pg_opclass::NATTS_PG_OPCLASS,
        &[
            (pg_opclass::OID, CLASS.into()),
            (pg_opclass::OPCMETHOD, METHOD.into()),
            (pg_opclass::OPCNAME, "words_ops".into()),
            (pg_opclass::OPCNAMESPACE, Oid(11).into()),
            (pg_opclass::OPCOWNER, Oid(10).into()),
            (pg_opclass::OPCFAMILY, Oid(50_002).into()),
            (pg_opclass::OPCINTYPE, TEXTOID.into()),
            (pg_opclass::OPCDEFAULT, true.into()),
            (pg_opclass::OPCKEYTYPE, Oid::INVALID.into()),
        ],
    );
    let text = |t: &Option<&str>| t.map(Datum::text);
    let row = |(i, (a, b)): (usize, &(_, _))| vec![Some((i as i32).into()), text(a), text(b)];
    db.rows(table, texts.iter().enumerate().map(row).collect());
    (db, table)
}

fn index(db: &mut Db, table: Oid) -> Oid {
    db.index_of((table, METHOD), &[2, 3], &[TEXTOID, TEXTOID]).unwrap()
}

fn words(index: Oid, words: &[Option<&str>]) -> ScanSpec {
    by(index, words.iter().map(|w| condition(1, 1, TEXTOID, w.map(Datum::text))).collect())
}

const TEXTS: [(Option<&str>, Option<&str>); 5] = [
    (Some("a cat"), Some("the cat sleeps")),
    (Some("a dog"), None),
    (None, None),
    (Some("birds"), Some("a cat and a dog")),
    (Some("cat cat"), Some("cat")),
];

#[test]
fn the_rows_that_meet_a_search_come_the_best_first_and_follow_the_writes() {
    let (mut db, table) = made(&TEXTS);
    let index = index(&mut db, table);
    db.begin();
    assert_eq!(db.firsts(table, words(index, &[Some("cat")])), [4, 0, 3]);
    assert_eq!(db.firsts(table, words(index, &[Some("cat"), Some("dog")])), [3]);
    assert!(db.firsts(table, words(index, &[None])).is_empty());
    // What the transaction itself wrote is found.
    db.insert(table, vec![Some(9.into()), Some(Datum::text("dog dog")), None]);
    db.next();
    assert_eq!(db.firsts(table, words(index, &[Some("dog")])), [9, 1, 3]);
    db.rollback();
    db.begin();
    assert_eq!(db.firsts(table, words(index, &[Some("dog")])), [1, 3]);
}

#[test]
fn the_session_remembers_the_scores_until_the_transaction_ends() {
    let (mut db, table) = made(&TEXTS);
    let index = index(&mut db, table);
    db.begin();
    for word in ["dog", "cat", "cat"] {
        db.firsts(table, words(index, &[Some(word)]));
    }
    let row = db.all(table).remove(4).row;
    let s = &mut db.kit.session;
    let searches = s.slot::<Searches>().of(table);
    // The same search twice is one, and the last one comes first.
    let words: Vec<_> = searches.iter().map(|s| s.keys[0].argument.clone()).collect();
    assert_eq!(words, [Some(Datum::text("cat")), Some(Datum::text("dog"))]);
    let entry = (searches[0].name_of)(s, &row).unwrap().unwrap();
    assert_eq!(searches[0].found.get(&entry).map(|found| found.score), Some(3.0));
    assert!(!searches[1].found.contains_key(&entry));
    assert!(s.slot::<Searches>().of(index).is_empty());
    db.commit();
    assert!(db.kit.session.slot::<Searches>().is_empty());
}

#[test]
fn the_entry_of_a_row_is_made_once_for_each_text_it_has() {
    let (mut db, table) = made(&TEXTS);
    let index = index(&mut db, table);
    db.begin();
    let ids: Vec<_> = db.all(table).into_iter().map(|row| row.id).collect();
    ASKED.set(0);
    let text = |t: &str| Some(Datum::text(t));
    // The texts of the row stay.
    db.update(table, &ids[1], vec![Some(1.into()), text("a dog"), None]);
    assert_eq!(ASKED.get(), 0);
    db.update(table, &ids[0], vec![Some(0.into()), text("a bird"), None]);
    assert_eq!(ASKED.get(), 1, "only for the new text");
    db.delete(table, &ids[3]);
    assert_eq!(ASKED.get(), 1);
    db.next();
    assert_eq!(db.firsts(table, words(index, &[Some("cat")])), [4]);
    assert_eq!(db.firsts(table, words(index, &[Some("dog")])), [1]);
    assert_eq!(db.firsts(table, words(index, &[Some("bird")])), [0]);
}

#[test]
fn an_index_is_only_read_by_its_searches() {
    let (mut db, table) = made(&TEXTS);
    let index = index(&mut db, table);
    db.begin();
    let name = db.rel(index).name.clone();
    let error = db.try_scan(table, by(index, Vec::new())).unwrap_err();
    assert_eq!(error.message, format!("index {name} is only read by its searches"));
}

#[test]
fn the_method_reads_the_options_of_the_index() {
    let (mut db, table) = made(&TEXTS);
    let index = db.kit.index(table, "w", &[2], false);
    let layout = ElementLayout::builtin(TEXTOID).unwrap();
    let options = Array::vector(TEXTOID, vec![Some(Datum::text("language=none"))]);
    let options = options.to_datum(layout).unwrap();
    let changes = [(pg_class::RELAM, METHOD.into()), (pg_class::RELOPTIONS, options)];
    db.change(pg_class::RELATION_RELATION_ID, index, &changes);
    let layout = ElementLayout::builtin(OIDOID).unwrap();
    let class = Array::vector(OIDOID, vec![Some(CLASS.into())]).to_datum(layout).unwrap();
    let info = teseladb_rel_core::ids::pg_index::INDEX_RELATION_ID;
    db.change(info, index, &[(teseladb_rel_core::ids::pg_index::INDCLASS, class)]);
    db.begin();
    assert_eq!(db.build(table, index).unwrap_err().message, "no language none");
}

/// A row of the tests with the word `body`.
fn row(id: i32, body: &str) -> Vec<Option<Datum>> {
    vec![Some(id.into()), None, Some(Datum::text(body))]
}

#[test]
fn a_scan_looks_for_more_rows_as_it_needs_them() {
    let (mut db, table) = made(&[]);
    db.rows(
        table,
        (0..400)
            .map(|i| {
                row(i, &if i % 2 == 0 { format!("cat cat n{i}") } else { format!("cat n{i} n{i}") })
            })
            .collect(),
    );
    let index = index(&mut db, table);
    db.begin();
    let found = db.firsts(table, words(index, &[Some("cat")]));
    assert_eq!(found, (0..400).step_by(2).chain((1..400).step_by(2)).collect::<Vec<_>>());
    // The scores remembered are those of the rows it got to.
    let rel = db.rel(table);
    let s = &mut db.kit.session;
    s.slot::<Searches>().clear();
    let mut scan = s.store().scan(s, &rel, words(index, &[Some("cat")])).unwrap();
    assert!(scan.next(s, Direction::Forward).unwrap().is_some());
    assert_eq!(s.slot::<Searches>().of(table)[0].found.len(), FIRST.min(400));
}

#[test]
fn the_conditions_the_index_does_not_know_are_looked_at_in_the_rows() {
    let (mut db, table) = made(&TEXTS);
    let index = index(&mut db, table);
    db.begin();
    let same = |text: &str| ScanKey {
        function: f::F_TEXTEQ,
        collation: Oid(100),
        ..condition(1, SAME, TEXTOID, Some(Datum::text(text)))
    };
    let mut spec = words(index, &[Some("cat")]);
    spec.keys.push(same("birds"));
    assert_eq!(db.firsts(table, spec.clone()), [3]);
    // The columns nobody asked for are not given, though the condition reads them.
    spec.columns = Some(vec![1, 3]);
    let row = db.scan(table, spec).remove(0).row;
    assert_eq!(row.0, [Some(3.into()), None, Some(Datum::text("a cat and a dog"))]);
    // Without a search there are no scores.
    db.kit.session.slot::<Searches>().clear();
    assert_eq!(db.firsts(table, by(index, vec![same("a dog")])), [1]);
    assert!(db.kit.session.slot::<Searches>().is_empty());
}

#[test]
fn the_rows_in_memory_only_take_what_changed() {
    let kv = MemoryKv::default();
    let (mut db, table) = made_in(&kv, &TEXTS);
    let index = index(&mut db, table);
    let cats = |db: &mut Db| {
        PUT.set(0);
        (db.firsts(table, words(index, &[Some("cat")])), PUT.get())
    };
    db.begin();
    assert_eq!(cats(&mut db), (vec![4, 0, 3], 4));
    assert_eq!(kv.clone().derived().unwrap().len(), 1);
    assert_eq!(cats(&mut db), (vec![4, 0, 3], 0));
    let before = kv.now();
    // What a transaction wrote is there only while it looks: put and taken out again.
    db.insert(table, row(9, "cat cat cat cat"));
    db.next();
    assert_eq!(cats(&mut db), (vec![9, 4, 0, 3], 2));
    db.rollback();
    db.begin();
    assert_eq!(cats(&mut db), (vec![4, 0, 3], 0));
    db.commit();
    // What others committed stays.
    db.rows(table, vec![row(8, "cat cat cat cat")]);
    db.begin();
    let first = db.all(table).remove(0).id;
    db.delete(table, &first);
    db.commit();
    db.begin();
    assert_eq!(cats(&mut db), (vec![8, 4, 3], 2));
    // A snapshot of before sees the rows as they were, and leaves them as they are.
    db.ranges.held.set(Some(before));
    assert_eq!(cats(&mut db), (vec![4, 0, 3], 4));
    db.ranges.held.set(None);
    assert_eq!(cats(&mut db), (vec![8, 4, 3], 0));
    // Without the history they are made again.
    db.commit();
    db.rows(table, vec![row(7, "dog")]);
    kv.collect(kv.now());
    db.begin();
    assert_eq!(cats(&mut db), (vec![8, 4, 3], 5));
}

#[test]
fn a_snapshot_of_before_what_is_remembered_has_its_own_rows() {
    let kv = MemoryKv::default();
    let (mut db, table) = made_in(&kv, &TEXTS);
    let index = index(&mut db, table);
    let before = kv.now();
    db.rows(table, vec![row(8, "cat cat cat cat")]);
    db.begin();
    let cats = |db: &mut Db| db.firsts(table, words(index, &[Some("cat")]));
    assert_eq!(cats(&mut db), [8, 4, 0, 3]);
    db.ranges.held.set(Some(before));
    PUT.set(0);
    assert_eq!(cats(&mut db), [4, 0, 3]);
    assert_eq!(PUT.get(), 4);
    db.ranges.held.set(None);
    PUT.set(0);
    assert_eq!(cats(&mut db), [8, 4, 0, 3]);
    assert_eq!(PUT.get(), 0);
}
