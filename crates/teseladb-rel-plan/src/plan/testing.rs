//! What the tests of the plans share: a table of 4000 rows with the statistics of the reference server, and the text of a plan.

use std::fmt::Write;

use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::ids::{pg_class, pg_statistic, pg_type as t};
use teseladb_rel_core::{Datum, Oid, PgFn, Row, SqlResult};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{
    Alias, BoolExpr, CmdType, FromExpr, Node, OpExpr, Param, ParamKind, PlannedStmt, Query,
    RTEKind, RTEPermissionInfo, RangeTblEntry, RangeTblRef, ScalarArrayOpExpr, ScanDirection,
    SortGroupClause, TargetEntry, Var,
};
use teseladb_rel_testkit::{Kit, vector};

use crate::info::target::{entry, make_entry};
use crate::selfuncs::FUNCTIONS;
use crate::util::make::constant;

pub(crate) const EQ: Oid = Oid(96);
pub(crate) const ADD: Oid = Oid(551);
pub(crate) const BIG_ADD: Oid = Oid(684);
pub(crate) const BIG_EQ: Oid = Oid(410);
pub(crate) const BIG_LT: Oid = Oid(412);
pub(crate) const BIG_GT: Oid = Oid(413);
pub(crate) const C_COLLATION: Oid = Oid(950);

pub(crate) const COLUMNS: [(&str, Oid); 4] =
    [("id", t::INT4OID), ("a", t::INT4OID), ("c", t::TEXTOID), ("n", t::INT8OID)];

pub(crate) const MATHS: &[(&str, PgFn)] = &[
    ("btequalimage", |_, _| Ok(Some(true.into()))),
    ("int4eq", |_, c| Ok(Some((c.arg_i32(0)? == c.arg_i32(1)?).into()))),
    ("int8eq", |_, c| Ok(Some((c.arg_i64(0)? == c.arg_i64(1)?).into()))),
    ("int8lt", |_, c| Ok(Some((c.arg_i64(0)? < c.arg_i64(1)?).into()))),
    ("int8gt", |_, c| Ok(Some((c.arg_i64(0)? > c.arg_i64(1)?).into()))),
    ("int4pl", |_, c| Ok(Some((c.arg_i32(0)? + c.arg_i32(1)?).into()))),
];

pub(crate) struct One {
    pub(crate) kit: Kit,
    pub(crate) table: Oid,
}

pub(crate) fn one() -> One {
    let functions: Vec<_> = MATHS.iter().chain(FUNCTIONS).copied().collect();
    let mut kit = Kit::new(&functions);
    crate::prepare(&mut kit.session);
    *kit.session.slot::<SortKeys>() = SortKeys(|_, _, _| Ok(SortKey::Bytes));
    let table = kit.table("one", &COLUMNS, &["id"]);
    let index = kit.index(table, "one_a_n", &[2, 4], false);
    kit.sized(table, 50, 4000.0);
    kit.sized(index, 18, 4000.0);
    let ids: Vec<i32> = (0..=100).map(|i| (i * 40).max(1)).collect();
    let bigs: Vec<i64> = ids.iter().map(|i| i64::from(*i) * 3).collect();
    let common: Vec<i32> = (0..100).collect();
    let int4 = |values: &[i32]| vector(t::INT4OID, values);
    let rows = [
        statistics(table, 1, (4, -1.0), (EQ, Oid(97)), None, Some(int4(&ids)), 1.0),
        statistics(table, 2, (4, 100.0), (EQ, Oid(97)), Some(int4(&common)), None, 0.033506252),
        statistics(table, 3, (55, -0.125), (Oid(98), Oid(664)), None, None, 0.12547126),
        statistics(
            table,
            4,
            (8, -1.0),
            (BIG_EQ, BIG_LT),
            None,
            Some(vector(t::INT8OID, &bigs)),
            1.0,
        ),
    ];
    let s = &mut kit.session;
    for row in rows {
        s.catalog().insert(s, pg_statistic::STATISTIC_RELATION_ID, row).unwrap();
    }
    One { kit, table }
}

pub(crate) fn statistics(
    table: Oid,
    attnum: i16,
    (width, distinct): (i32, f32),
    (eq, lt): (Oid, Oid),
    common: Option<Datum>,
    histogram: Option<Datum>,
    correlation: f32,
) -> Row {
    let mut row = Row(vec![None; pg_statistic::NATTS_PG_STATISTIC as usize]);
    let mut set = |attnum: i16, value: Datum| row.0[attnum as usize - 1] = Some(value);
    set(pg_statistic::STARELID, table.into());
    set(pg_statistic::STAATTNUM, attnum.into());
    set(pg_statistic::STAINHERIT, false.into());
    set(pg_statistic::STANULLFRAC, 0f32.into());
    set(pg_statistic::STAWIDTH, width.into());
    set(pg_statistic::STADISTINCT, distinct.into());
    for slot in 0..5 {
        set(pg_statistic::STAKIND1 + slot, 0i16.into());
        set(pg_statistic::STAOP1 + slot, Oid::INVALID.into());
        set(pg_statistic::STACOLL1 + slot, Oid::INVALID.into());
    }
    if let Some(common) = common {
        set(pg_statistic::STAKIND1, (pg_statistic::STATISTIC_KIND_MCV as i16).into());
        set(pg_statistic::STAOP1, eq.into());
        set(pg_statistic::STAVALUES1, common);
        set(pg_statistic::STANUMBERS1, vector(t::FLOAT4OID, &[0.01f32; 100]));
    }
    if let Some(histogram) = histogram {
        set(pg_statistic::STAKIND2, (pg_statistic::STATISTIC_KIND_HISTOGRAM as i16).into());
        set(pg_statistic::STAOP2, lt.into());
        set(pg_statistic::STAVALUES2, histogram);
    }
    set(pg_statistic::STAKIND3, (pg_statistic::STATISTIC_KIND_CORRELATION as i16).into());
    set(pg_statistic::STAOP3, lt.into());
    set(pg_statistic::STANUMBERS3, vector(t::FLOAT4OID, &[correlation]));
    row
}

pub(crate) fn col(attno: i16) -> Node {
    let vartype = if attno < 0 { t::TIDOID } else { COLUMNS[attno as usize - 1].1 };
    let varcollid = if vartype == t::TEXTOID { C_COLLATION } else { Oid::INVALID };
    Var {
        varno: 1,
        varattno: attno,
        vartype,
        vartypmod: -1,
        varcollid,
        varnosyn: 1,
        varattnosyn: attno,
        ..Var::default()
    }
    .into()
}

pub(crate) fn param() -> Node {
    let paramkind = ParamKind::ParamExtern;
    Param { paramkind, paramid: 1, paramtype: t::INT4OID, ..Param::default() }.into()
}

pub(crate) fn op(opno: Oid, opresulttype: Oid, left: Node, right: Node) -> Node {
    OpExpr { opno, opresulttype, args: vec![left, right], ..OpExpr::default() }.into()
}

impl One {
    pub(crate) fn value(&mut self, of: Oid, value: impl Into<Datum>) -> Node {
        constant(&mut self.kit.session, of, -1, Oid::INVALID, Some(value.into())).unwrap().into()
    }

    pub(crate) fn a_is(&mut self, n: i32) -> Node {
        let n = self.value(t::INT4OID, n);
        op(EQ, t::BOOLOID, col(2), n)
    }

    pub(crate) fn a_in(&mut self, of: &[i32]) -> Node {
        let list = self.value(t::INT4ARRAYOID, vector(t::INT4OID, of));
        let args = vec![col(2), list];
        ScalarArrayOpExpr { opno: EQ, use_or: true, args, ..ScalarArrayOpExpr::default() }.into()
    }

    /// `SELECT columns FROM one WHERE quals`.
    pub(crate) fn select(&self, columns: Vec<Node>, quals: Vec<Node>) -> Query {
        let entry = RangeTblEntry {
            rtekind: RTEKind::RteRelation,
            relid: self.table,
            relkind: pg_class::RELKIND_RELATION,
            inh: true,
            perminfoindex: 1,
            eref: Some(Box::new(Alias { aliasname: Some("one".into()), ..Alias::default() })),
            ..RangeTblEntry::default()
        };
        let info = RTEPermissionInfo { relid: self.table, ..RTEPermissionInfo::default() };
        let quals = match quals.len() {
            0 | 1 => quals.into_iter().next(),
            _ => Some(BoolExpr { args: quals, ..BoolExpr::default() }.into()),
        };
        Query {
            command_type: CmdType::CmdSelect,
            can_set_tag: true,
            rtable: vec![entry.into()],
            rteperminfos: vec![info.into()],
            jointree: Some(Box::new(FromExpr {
                fromlist: vec![RangeTblRef { rtindex: 1 }.into()],
                quals,
            })),
            target_list: numbered(columns),
            ..Query::default()
        }
    }

    pub(crate) fn plan(&mut self, query: Query, options: i32) -> SqlResult<PlannedStmt> {
        let stage = self.kit.session.slot::<Pipeline>().plan;
        stage(&mut self.kit.session, query, options, None)
    }

    pub(crate) fn explain(&mut self, query: Query) -> String {
        let plan = self.plan(query, 0).unwrap();
        let mut text = String::new();
        self.write(plan.plan_tree.as_ref().unwrap(), 0, &mut text);
        text
    }

    pub(crate) fn off(&mut self, setting: &str) {
        self.kit.session.guc.set(setting, "off");
    }

    pub(crate) fn write(&mut self, node: &Node, depth: usize, text: &mut String) {
        let plan = node.plan().unwrap();
        let columns = plan.targetlist.iter().filter_map(entry).filter_map(|e| e.expr.as_ref());
        let columns: Vec<_> = columns.map(show).collect();
        let _ = write!(
            text,
            "{}{}{} ({:.2}..{:.2} rows={} width={}) [{}]",
            "  ".repeat(depth),
            node.tag(),
            self.details(node),
            plan.startup_cost,
            plan.total_cost,
            plan.plan_rows,
            plan.plan_width,
            columns.join(", ")
        );
        if !plan.qual.is_empty() {
            let _ = write!(text, " filter {}", list(&plan.qual));
        }
        text.push('\n');
        if let Some(below) = &plan.lefttree {
            self.write(below, depth + 1, text);
        }
    }

    pub(crate) fn details(&mut self, node: &Node) -> String {
        let mut name = |oid: Oid| self.kit.session.relation(oid).unwrap().name.clone();
        let back = |d| if d == ScanDirection::BackwardScanDirection { " backward" } else { "" };
        match node {
            Node::IndexScan(n) => {
                format!("{} {} cond {}", back(n.indexorderdir), name(n.indexid), list(&n.indexqual))
            }
            Node::IndexOnlyScan(n) => {
                format!("{} {} cond {}", back(n.indexorderdir), name(n.indexid), list(&n.indexqual))
            }
            Node::ResultPlan(n) => match &n.resconstantqual {
                Some(qual) => format!(" once {}", show(qual)),
                None => String::new(),
            },
            Node::Sort(n) => format!(" by {:?} with {:?}", n.sort_col_idx, n.sort_operators),
            Node::Agg(n) if n.num_cols == 0 => format!(" {:?}", n.aggstrategy),
            Node::Agg(n) => format!(" {:?} by {:?}", n.aggstrategy, n.grp_col_idx),
            Node::Group(n) => format!(" by {:?}", n.grp_col_idx),
            Node::Unique(n) => format!(" by {:?}", n.uniq_col_idx),
            Node::ModifyTable(n) => format!(" {:?}", n.operation),
            _ => String::new(),
        }
    }
}

pub(crate) fn numbered(columns: Vec<Node>) -> Vec<Node> {
    let entries = columns.into_iter().enumerate();
    entries.map(|(i, c)| make_entry(c, i + 1, None, false).into()).collect()
}

pub(crate) fn list(nodes: &[Node]) -> String {
    nodes.iter().map(show).collect::<Vec<_>>().join(" and ")
}

pub(crate) fn show(node: &Node) -> String {
    match node {
        Node::Var(v) => format!("{}.{}", v.varno, v.varattno),
        Node::Const(c) => match &c.constvalue {
            None => "null".into(),
            Some(Datum::Int4(n)) => n.to_string(),
            Some(Datum::Int8(n)) => n.to_string(),
            Some(Datum::Bool(b)) => b.to_string(),
            Some(_) => format!("a {}", c.consttype),
        },
        Node::OpExpr(e) => {
            assert!(e.opfuncid.is_valid());
            format!("{}({})", e.opno, e.args.iter().map(show).collect::<Vec<_>>().join(", "))
        }
        Node::ScalarArrayOpExpr(e) => format!("{} any of {}", show(&e.args[0]), show(&e.args[1])),
        Node::Aggref(e) => {
            let args = e.args.iter().filter_map(entry).filter_map(|e| e.expr.as_ref());
            format!("{}({})", e.aggfnoid, args.map(show).collect::<Vec<_>>().join(", "))
        }
        Node::NullTest(e) => format!("{:?} {}", e.nulltesttype, show(e.arg.as_ref().unwrap())),
        Node::BoolExpr(e) => {
            let args: Vec<_> = e.args.iter().map(show).collect();
            format!("{:?}({})", e.boolop, args.join(", "))
        }
        Node::Param(p) => format!("${}", p.paramid),
        Node::List(nodes) => list(nodes),
        other => format!("a {}", other.tag()),
    }
}

/// Orders a query by a column of its target list, or by one it does not give.
pub(crate) fn ordered(mut query: Query, by: &[(Node, bool)]) -> Query {
    for (i, (expr, reverse)) in by.iter().enumerate() {
        let reference = i as u32 + 1;
        let is_big = matches!(expr, Node::Var(v) if v.vartype == t::INT8OID);
        let ops = if is_big { [BIG_LT, BIG_GT, BIG_EQ] } else { [Oid(97), Oid(521), EQ] };
        let place = query.target_list.len() + 1;
        let found = query.target_list.iter_mut().find_map(|node| match node {
            Node::TargetEntry(e) if e.expr.as_ref() == Some(expr) => Some(e),
            _ => None,
        });
        match found {
            Some(e) => e.ressortgroupref = reference,
            None => query.target_list.push(
                TargetEntry {
                    ressortgroupref: reference,
                    ..make_entry(expr.clone(), place, None, true)
                }
                .into(),
            ),
        }
        query.sort_clause.push(
            SortGroupClause {
                tle_sort_group_ref: reference,
                eqop: ops[2],
                sortop: ops[usize::from(*reverse)],
                reverse_sort: *reverse,
                nulls_first: *reverse,
                hashable: true,
            }
            .into(),
        );
    }
    query
}

pub(crate) fn all() -> Vec<Node> {
    (1..=4).map(col).collect()
}
