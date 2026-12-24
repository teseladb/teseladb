//! Tests of the columns of joins and groups changed for what they stand for.

use super::*;
use crate::util::make::constant;
use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_nodes::{
    Alias, CoalesceExpr, FromExpr, JoinExpr, JoinType, OpExpr, RangeTblRef, TargetEntry,
};
use teseladb_rel_testkit::Kit;

/// The number of the join in the queries of these tests, and that of the groups.
const JOIN: i32 = 3;
const GROUP: i32 = 4;

#[derive(Default)]
struct Root {
    made: u32,
    placeholders: Vec<PlaceHolderVar>,
}

impl Placeholders for Root {
    fn placed(&self, _: u32) -> Option<(&Bitmapset, &Bitmapset)> {
        None
    }
}

impl FlattenRoot for Root {
    fn make_placeholder(&mut self, expr: Node, rels: Bitmapset) -> PlaceHolderVar {
        self.made += 1;
        PlaceHolderVar {
            phexpr: Some(expr),
            phrels: rels,
            phid: self.made,
            ..PlaceHolderVar::default()
        }
    }
    fn join_alias_placeholders(&mut self) -> &mut Vec<PlaceHolderVar> {
        &mut self.placeholders
    }
}

fn var(varno: i32, varattno: i16) -> Var {
    Var { varno, varattno, vartype: INT4OID, vartypmod: -1, ..Var::default() }
}

fn made_null(v: Var, joins: &[usize]) -> Node {
    Var { varnullingrels: joins.iter().copied().collect(), ..v }.into()
}

fn number(s: &mut Session, n: i32) -> Node {
    constant(s, INT4OID, -1, Oid::INVALID, Some(n.into())).unwrap().into()
}

fn less(a: Node, b: Node) -> Node {
    OpExpr { opno: Oid(97), args: vec![a, b], ..OpExpr::default() }.into()
}

/// `SELECT … FROM t t1 <join> t t2`, where the join has the columns `columns`.
fn query(relid: Oid, jointype: JoinType, columns: Vec<Node>, groups: Vec<Node>) -> Query {
    let relation = || RangeTblEntry { relid, relkind: b'r', ..RangeTblEntry::default() };
    let names = (0..columns.len()).map(|n| Node::String(format!("c{n}"))).collect();
    let join = RangeTblEntry {
        rtekind: RTEKind::RteJoin,
        jointype,
        joinaliasvars: columns,
        eref: Some(Box::new(Alias { aliasname: None, colnames: names })),
        ..RangeTblEntry::default()
    };
    let has_group_rte = !groups.is_empty();
    let group = RangeTblEntry {
        rtekind: RTEKind::RteGroup,
        groupexprs: groups,
        ..RangeTblEntry::default()
    };
    let tree = JoinExpr {
        jointype,
        larg: Some(RangeTblRef { rtindex: 1 }.into()),
        rarg: Some(RangeTblRef { rtindex: 2 }.into()),
        rtindex: JOIN,
        ..JoinExpr::default()
    };
    Query {
        rtable: vec![relation().into(), relation().into(), join.into(), group.into()],
        jointree: Some(Box::new(FromExpr { fromlist: vec![tree.into()], quals: None })),
        has_group_rte,
        ..Query::default()
    }
}

fn join_vars(root: Option<&mut dyn FlattenRoot>, query: &Query, node: impl Into<Node>) -> Node {
    let mut node = node.into();
    flatten_join_alias_vars(&mut Kit::new(&[]).session, root, query, &mut node).unwrap();
    node
}

#[test]
fn a_column_of_a_join_is_that_of_its_relation() {
    let left = query(Oid(1), JoinType::JoinLeft, vec![var(1, 1).into(), var(2, 1).into()], vec![]);
    let column = |attno| join_vars(None, &left, var(JOIN, attno));
    assert_eq!((column(1), column(2)), (var(1, 1).into(), var(2, 1).into()));
    // What an outer join of the query makes null is noted in the column.
    assert_eq!(join_vars(None, &left, made_null(var(JOIN, 2), &[7])), made_null(var(2, 1), &[7]));
    let own = Node::from(var(1, 2));
    assert_eq!(join_vars(None, &left, own.clone()), own);
    let Node::RowExpr(row) = join_vars(None, &left, var(JOIN, 0)) else { panic!("not a row") };
    assert_eq!(row.args, [var(1, 1).into(), var(2, 1).into()]);
}

#[test]
fn a_merged_column_is_noted_in_each_side() {
    let merged = |joins: &[usize]| {
        let args = vec![made_null(var(1, 1), joins), made_null(var(2, 1), joins)];
        Node::from(CoalesceExpr { args, ..CoalesceExpr::default() })
    };
    let full = query(Oid(1), JoinType::JoinFull, vec![merged(&[])], vec![]);
    assert_eq!(join_vars(None, &full, made_null(var(JOIN, 1), &[7])), merged(&[7]));
}

#[test]
fn an_expression_that_is_made_null_goes_in_one_placeholder() {
    let expr = less(var(2, 1).into(), var(2, 2).into());
    let left = query(Oid(1), JoinType::JoinLeft, vec![expr.clone()], vec![]);
    let mut kit = Kit::new(&[]);
    let mut node = made_null(var(JOIN, 1), &[7]);
    let error = flatten_join_alias_vars(&mut kit.session, None, &left, &mut node).unwrap_err();
    assert_eq!(error.message, "unsupported join alias expression");

    let mut root = Root::default();
    let first = join_vars(Some(&mut root), &left, made_null(var(JOIN, 1), &[7]));
    let Node::PlaceHolderVar(phv) = first else { panic!("not a placeholder") };
    assert_eq!((phv.phid, phv.phexpr.as_ref()), (1, Some(&expr)));
    assert_eq!((phv.phrels.single(), phv.phnullingrels.single()), (Some(2), Some(7)));
    let second = join_vars(Some(&mut root), &left, made_null(var(JOIN, 1), &[8]));
    assert!(matches!(second, Node::PlaceHolderVar(phv) if phv.phid == 1));
}

#[test]
fn a_column_of_a_group_is_its_expression() {
    let s = &mut Kit::new(&[]).session;
    let sum = less(var(1, 1).into(), var(1, 2).into());
    let one = number(s, 1);
    let grouped = query(Oid(1), JoinType::JoinInner, vec![], vec![sum.clone(), one.clone()]);
    let mut node = var(GROUP, 1).into();
    flatten_group_exprs(s, None, &grouped, &mut node).unwrap();
    assert_eq!(node, sum);

    // With grouping sets the columns inside become null, and a constant needs a placeholder.
    let mut root = Root::default();
    let mut node = made_null(var(GROUP, 1), &[4]);
    flatten_group_exprs(s, Some(&mut root), &grouped, &mut node).unwrap();
    assert_eq!(node, less(made_null(var(1, 1), &[4]), made_null(var(1, 2), &[4])));
    let mut node = made_null(var(GROUP, 2), &[4]);
    flatten_group_exprs(s, Some(&mut root), &grouped, &mut node).unwrap();
    let Node::PlaceHolderVar(phv) = node else { panic!("not a placeholder") };
    assert_eq!(phv.phexpr, Some(one));
    assert_eq!(phv.phrels.iter().collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn an_output_is_not_null_by_the_catalog_or_by_a_condition() {
    let mut kit = Kit::new(&[]);
    let table = kit.table("t", &[("a", INT4OID), ("b", INT4OID)], &["a"]);
    let s = &mut kit.session;
    let columns = || vec![var(1, 1).into(), var(1, 2).into(), var(2, 1).into()];
    let mut never_null = |jointype, column, quals: Option<Node>| {
        let mut query = query(table, jointype, columns(), vec![]);
        let expr = Some(var(JOIN, column).into());
        query.target_list = vec![TargetEntry { expr, ..TargetEntry::default() }.into()];
        if let Some(from) = &mut query.jointree {
            from.quals = quals;
        }
        query_outputs_are_not_nullable(s, &query).unwrap()
    };
    // t1.a is of the primary key and t1.b is not.
    assert!(never_null(JoinType::JoinInner, 1, None));
    assert!(!never_null(JoinType::JoinInner, 2, None));
    let condition = less(var(JOIN, 2).into(), var(JOIN, 1).into());
    assert!(never_null(JoinType::JoinInner, 2, Some(condition)));
}
