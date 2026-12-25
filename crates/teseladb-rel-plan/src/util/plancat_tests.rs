use teseladb_rel_core::ids::pg_statistic;
use teseladb_rel_core::ids::pg_type::{INT4OID, TEXTOID};
use teseladb_rel_core::{Oid, Session};
use teseladb_rel_nodes::{Node, Query, RTEKind, RTEPermissionInfo, RangeTblEntry};
use teseladb_rel_testkit::{Kit, TableLocks};

use super::relnode::build_simple_rel;
use crate::info::rel::RelOptInfo;
use crate::info::{Planner, Root, State};
use crate::plan::testing::statistics;

/// What is known of a table that is locked in a mode.
fn known(s: &mut Session, table: Oid, rellockmode: i32) -> RelOptInfo {
    let rte = RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: table,
        relkind: b'r',
        perminfoindex: 1,
        rellockmode,
        ..RangeTblEntry::default()
    };
    let info = RTEPermissionInfo { relid: table, ..RTEPermissionInfo::default() };
    let parse =
        Query { rtable: vec![rte.into()], rteperminfos: vec![info.into()], ..Query::default() };
    let mut st = State::default();
    let root = st.add_root(Root { parse, ..Root::default() });
    let rel = build_simple_rel(&mut Planner { s, st: &mut st }, root, 1, None).unwrap();
    st[rel].clone()
}

#[test]
fn the_indexes_are_locked_as_their_table() {
    const ROW_EXCLUSIVE: i32 = 3;
    let mut kit = Kit::new(&[]);
    let table = kit.table("t", &[("id", INT4OID), ("name", TEXTOID)], &["id"]);
    let by_name = kit.index(table, "t_name", &[2], false);
    let relation = kit.session.relation(table).unwrap();
    assert!(relation.indexes.len() == 2 && relation.indexes.contains(&by_name));
    let mut locks = |mode: i32| {
        kit.session.slot::<TableLocks>().held.clear();
        known(&mut kit.session, table, mode);
        kit.session.slot::<TableLocks>().held.clone()
    };
    let all: Vec<_> = relation.indexes.iter().map(|index| (*index, ROW_EXCLUSIVE)).collect();
    assert_eq!(locks(ROW_EXCLUSIVE), all);
    assert_eq!(locks(0), []);
}

#[test]
fn a_table_is_known_with_its_columns_and_its_indexes() {
    let mut kit = Kit::new(&[]);
    let table = kit.table("t", &[("id", INT4OID), ("name", TEXTOID)], &["id"]);
    let by_name = kit.index(table, "t_name", &[2], false);
    kit.rows(table, (0..200).map(|i| vec![Some(i.into()), Some("a".into())]).collect());
    let rte = RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: table,
        relkind: b'r',
        perminfoindex: 1,
        ..RangeTblEntry::default()
    };
    let info = RTEPermissionInfo { relid: table, ..RTEPermissionInfo::default() };
    let parse =
        Query { rtable: vec![rte.into()], rteperminfos: vec![info.into()], ..Query::default() };
    let mut st = State::default();
    let root = st.add_root(Root { parse, ..Root::default() });
    let p = &mut Planner { s: &mut kit.session, st: &mut st };
    let rel = build_simple_rel(p, root, 1, None).unwrap();
    assert_eq!(p.st[root].base_rel(1), Ok(rel));
    let rel = &p.st[rel];
    // 200 rows of 100 bytes are three pages, but a table never analysed is taken as one of ten.
    assert_eq!((rel.pages, rel.min_attr, rel.max_attr), (10.0, -6, 2));
    // `(8192 - 24) / (4 + 32 + 24 + 4)` rows by page.
    assert_eq!(rel.tuples, 1270.0);
    assert!(rel.notnullattnums.contains(1) && !rel.notnullattnums.contains(2));
    let of_name = &rel.indexlist[0];
    let of_key = &rel.indexlist[1];
    assert_eq!((of_name.indexoid, &of_name.indexkeys[..]), (by_name, &[2i16][..]));
    assert!(of_key.unique && of_key.am.can_order && of_key.canreturn[0]);
    // `text_ops` and `integer_ops`.
    assert_eq!((of_name.opfamily[0], of_key.opfamily[0]), (Oid(1994), Oid(1976)));
    assert_eq!((of_name.tree_height, of_name.tuples), (1, 1270.0));
    assert!(matches!(&of_name.indextlist[0], Node::TargetEntry(t) if t.resno == 1));
    assert!(build_simple_rel(p, root, 1, None).is_err());
}

#[test]
fn an_index_with_few_values_keeps_each_one_once() {
    let mut kit = Kit::new(&[("btequalimage", |_, _| Ok(Some(true.into())))]);
    let table = kit.table("t", &[("id", INT4OID), ("few", INT4OID)], &["few"]);
    kit.rows(table, (0..5000).map(|i| vec![Some(i.into()), Some((i % 10).into())]).collect());
    let pages = |s: &mut Session| {
        let rel = known(s, table, 0);
        (rel.indexlist[0].pages, rel.tuples)
    };
    let (without, rows) = pages(&mut kit.session);
    let (eq, lt) = (Oid(96), Oid(97));
    let row = statistics(table, 2, (4, 10.0), (eq, lt), None, None, 1.0);
    kit.session
        .catalog()
        .insert(&mut kit.session, pg_statistic::STATISTIC_RELATION_ID, row)
        .unwrap();
    let (with, _) = pages(&mut kit.session);
    assert_eq!(without, 2.0 + (rows * 20.0 / 7333.2).ceil());
    assert_eq!(with, 2.0 + ((10.0 * 20.0 + rows * 6.0) / 7333.2).ceil());
}
