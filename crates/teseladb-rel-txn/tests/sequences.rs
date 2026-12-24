//! The sequences of a session, with the cases of `sequence.sql` (033 FR-014).

mod cluster;

use cluster::conn::{Conn, NOBODY, call, two};
use teseladb_rel_core::functions::*;
use teseladb_rel_core::ids::{CacheId, pg_class, pg_sequence};
use teseladb_rel_core::record::{Record, layouts, row_type};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Datum, Oid, Row, SqlResult, SqlState, Txn, states};
use teseladb_rel_txn::sequence::reset;

struct Options {
    start: i64,
    increment: i64,
    min: i64,
    max: i64,
    cache: i64,
    cycle: bool,
}

const PLAIN: Options =
    Options { start: 1, increment: 1, min: 1, max: i64::MAX, cache: 1, cycle: false };

/// Makes a sequence in the catalogs of a session.
fn sequence(c: &mut Conn, name: &str, o: &Options) -> Oid {
    let oid = c.kit.table(name, &[], &[]);
    let s = c.s();
    let class = s.lookup(CacheId::Reloid, &[oid.into()]).unwrap().unwrap();
    let mut row = Row::clone(&class);
    row.0[pg_class::RELKIND as usize - 1] = Some(Datum::Char(pg_class::RELKIND_SEQUENCE));
    let catalog = s.catalog();
    catalog.update(s, pg_class::RELATION_RELATION_ID, row).unwrap();
    let row = [
        oid.into(),
        Oid(20).into(),
        o.start.into(),
        o.increment.into(),
        o.max.into(),
        o.min.into(),
        o.cache.into(),
        o.cycle.into(),
    ];
    let row = Row(row.into_iter().map(Some).collect());
    catalog.insert(s, pg_sequence::SEQUENCE_RELATION_ID, row).unwrap();
    oid
}

fn next(c: &mut Conn, sequence: Oid) -> Result<i64, (SqlState, String)> {
    answer(call(c, F_NEXTVAL, &[sequence.into()]))
}

fn answer(a: SqlResult<Option<Datum>>) -> Result<i64, (SqlState, String)> {
    a.map(|d| d.unwrap().as_i64().unwrap()).map_err(|e| (e.code, e.message))
}

fn set(c: &mut Conn, sequence: Oid, value: i64, called: bool) -> Result<i64, (SqlState, String)> {
    let args = [sequence.into(), value.into(), called.into()];
    answer(call(c, F_SETVAL_REGCLASS_INT8_BOOL, &args))
}

fn last(c: &mut Conn, sequence: Oid) -> (i64, i64, bool) {
    let txns = c.txns.clone();
    let (value, called) = txns.sequence_last(c.s(), sequence).unwrap();
    (value, txns.sequence_log_count(c.s(), sequence).unwrap(), called)
}

fn refused<T>(code: SqlState, message: &str) -> Result<T, (SqlState, String)> {
    Err((code, message.to_string()))
}

#[test]
fn the_numbers_go_on_whatever_becomes_of_the_transactions() {
    let (mut one, _, _) = two();
    let seq = sequence(&mut one, "foo_seq", &PLAIN);
    one.begin(Isolation::ReadCommitted);
    assert_eq!(last(&mut one, seq), (1, 0, false));
    let not_yet = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    let current = answer(call(&mut one, F_CURRVAL, &[seq.into()]));
    let message = "currval of sequence \"foo_seq\" is not yet defined in this session";
    assert_eq!(current, refused(not_yet, message));
    let lastval = |c: &mut Conn| answer(call(c, F_LASTVAL, &[]));
    let undefined = refused(not_yet, "lastval is not yet defined in this session");
    assert_eq!(lastval(&mut one), undefined);
    one.rollback();
    one.begin(Isolation::ReadCommitted);
    assert_eq!((next(&mut one, seq), next(&mut one, seq)), (Ok(1), Ok(2)));
    assert_eq!(last(&mut one, seq), (2, 31, true));
    one.rollback();
    one.begin(Isolation::ReadCommitted);
    assert_eq!(next(&mut one, seq), Ok(3));
    assert_eq!((set(&mut one, seq, 5, true), lastval(&mut one)), (Ok(5), Ok(5)));
    // As it was, though the next number is another.
    assert_eq!((set(&mut one, seq, 9, false), lastval(&mut one)), (Ok(9), Ok(5)));
    assert_eq!(last(&mut one, seq), (9, 0, false));
    assert_eq!((next(&mut one, seq), lastval(&mut one)), (Ok(9), Ok(9)));
    reset(one.s());
    assert_eq!(lastval(&mut one), undefined);
    one.commit().unwrap();
}

#[test]
fn each_session_has_the_numbers_it_keeps_for_itself() {
    let (mut one, mut two, _) = two();
    let cached = Options { cache: 10, ..PLAIN };
    let seq = sequence(&mut one, "seq", &cached);
    assert_eq!(sequence(&mut two, "seq", &cached), seq);
    one.begin(Isolation::ReadCommitted);
    two.begin(Isolation::ReadCommitted);
    assert_eq!((next(&mut one, seq), next(&mut two, seq)), (Ok(1), Ok(11)));
    assert_eq!((next(&mut one, seq), next(&mut two, seq)), (Ok(2), Ok(12)));
    // What it kept is lost when it sets it.
    assert_eq!((set(&mut one, seq, 50, true), next(&mut one, seq)), (Ok(50), Ok(51)));
    assert_eq!(next(&mut two, seq), Ok(13));
}

/// `sequence.sql`: `sequence_test2` begins again and the others end.
#[test]
fn a_sequence_ends_or_begins_again() {
    let (mut one, _, _) = two();
    let around = Options { start: 32, increment: 4, min: 5, max: 36, cache: 1, cycle: true };
    let seq = sequence(&mut one, "sequence_test2", &around);
    one.begin(Isolation::ReadCommitted);
    let given: Vec<i64> = (0..4).map(|_| next(&mut one, seq).unwrap()).collect();
    assert_eq!(given, [32, 36, 5, 9]);
    let up = Options { max: 2, ..PLAIN };
    let up = sequence(&mut one, "up", &up);
    let down = Options { start: -1, increment: -1, min: -2, max: -1, ..PLAIN };
    let down = sequence(&mut one, "down", &down);
    let limit = states::SEQUENCE_GENERATOR_LIMIT_EXCEEDED;
    assert_eq!((next(&mut one, up), next(&mut one, up)), (Ok(1), Ok(2)));
    let message = "nextval: reached maximum value of sequence \"up\" (2)";
    assert_eq!(next(&mut one, up), refused(limit, message));
    assert_eq!((next(&mut one, down), next(&mut one, down)), (Ok(-1), Ok(-2)));
    let message = "nextval: reached minimum value of sequence \"down\" (-2)";
    assert_eq!(next(&mut one, down), refused(limit, message));
    let message = "setval: value -100 is out of bounds for sequence \"up\" (1..2)";
    let out = states::NUMERIC_VALUE_OUT_OF_RANGE;
    assert_eq!(set(&mut one, up, -100, true), refused(out, message));
}

#[test]
fn who_may_not_use_it_and_who_only_reads_are_told() {
    let (mut one, _, _) = two();
    let seq = sequence(&mut one, "sequence_test2", &PLAIN);
    let table = one.kit.table("t", &[], &[]);
    let txns = one.txns.clone();
    txns.begin(one.s(), Isolation::ReadCommitted, true, false).unwrap();
    let only_reads = states::READ_ONLY_SQL_TRANSACTION;
    let message = "cannot execute nextval() in a read-only transaction";
    assert_eq!(next(&mut one, seq), refused(only_reads, message));
    let message = "cannot execute setval() in a read-only transaction";
    assert_eq!(set(&mut one, seq, 1, true), refused(only_reads, message));
    let message = "\"t\" is not a sequence";
    assert_eq!(next(&mut one, table), refused(states::WRONG_OBJECT_TYPE, message));
    one.s().user = NOBODY;
    let message = "permission denied for sequence sequence_test2";
    assert_eq!(next(&mut one, seq), refused(states::INSUFFICIENT_PRIVILEGE, message));
    let nothing = call(&mut one, F_PG_SEQUENCE_LAST_VALUE, &[seq.into()]).unwrap();
    assert_eq!(nothing, None);
}

#[test]
fn a_sequence_tells_its_options_and_where_it_is() {
    let (mut one, _, _) = two();
    let seq = sequence(&mut one, "seq", &Options { increment: 4, ..PLAIN });
    let table = one.kit.table("t", &[], &[]);
    one.begin(Isolation::ReadCommitted);
    let row = |c: &mut Conn, function, of: Oid| {
        let value = call(c, function, &[of.into()]).unwrap().unwrap();
        let (_, type_oid, type_mod) = Record::header(&value).unwrap();
        let desc = row_type(c.s(), type_oid, type_mod).unwrap();
        let layouts = layouts(c.s(), &desc).unwrap();
        Record::from_datum(&value, &layouts).unwrap().row.0
    };
    let options = row(&mut one, F_PG_SEQUENCE_PARAMETERS, seq);
    let numbers: Vec<i64> =
        options[..4].iter().map(|n| n.as_ref().unwrap().as_i64().unwrap()).collect();
    assert_eq!(numbers, [1, 1, i64::MAX, 4]);
    assert_eq!(options[4..], [Some(false.into()), Some(1i64.into()), Some(Oid(20).into())]);
    assert_eq!(call(&mut one, F_PG_SEQUENCE_LAST_VALUE, &[seq.into()]).unwrap(), None);
    assert_eq!((next(&mut one, seq), next(&mut one, seq)), (Ok(1), Ok(5)));
    let place = row(&mut one, F_PG_GET_SEQUENCE_DATA, seq);
    assert_eq!(place, [Some(5i64.into()), Some(true.into()), Some(0i64.into())]);
    assert_eq!(row(&mut one, F_PG_GET_SEQUENCE_DATA, table), [None, None, None]);
}
