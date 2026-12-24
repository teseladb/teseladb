//! What the network adds to a plan (034 FR-005): the trips to the ranges of a table and the pages that come from another node. The
//! same statement has the same plan in every node (FR-011), so none of it depends on which one plans: what counts is how many
//! nodes lead the ranges of its tables, and a page comes from another of them as often as not being in this one by chance.

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use teseladb_rel_core::ids::{pg_class, pg_inherits};
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::{Flow, Node, Query, RTEKind, Visit, Visitor};

use super::is_on;
use crate::info::path::{IndexClause, PathKind};
use crate::info::{PathId, Planner, State};

/// The bytes the option of the network counts.
const PAGE: f64 = 8192.0;

/// How many rows of the outer side of a join look for their pairs in one trip.
pub const LOOKUP_ROWS: i32 = 1024;

/// What a trip to a range and a page cost, already with how often they are of another node. Nothing with one node.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Network {
    trip: f64,
    page: f64,
    /// How many nodes lead the ranges.
    nodes: f64,
}

impl Network {
    /// Whether some rows come from other nodes.
    pub fn is_there(self) -> bool {
        self.trip > 0.0 || self.page > 0.0
    }

    /// How many nodes have some of the rows.
    pub fn nodes(self) -> f64 {
        self.nodes
    }

    /// Going to a range.
    pub fn trip(self) -> f64 {
        self.trip
    }

    /// Bringing some pages.
    pub fn pages(self, pages: f64) -> f64 {
        self.page * pages
    }

    /// Bringing some rows of a width.
    pub fn rows(self, rows: f64, width: i32) -> f64 {
        self.page * rows * f64::from(width) / PAGE
    }
}

/// The tables of a statement, with those of its subqueries.
#[derive(Default)]
struct Tables(BTreeSet<Oid>);

impl Visitor for Tables {
    fn node(&mut self, node: &Node) -> Flow {
        if let Node::RangeTblEntry(rte) = node
            && rte.rtekind == RTEKind::RteRelation
        {
            self.0.insert(rte.relid);
        }
        node.visit_children(self)
    }

    fn enter_query(&mut self, _: &Query) -> ControlFlow<(), bool> {
        ControlFlow::Continue(true)
    }
}

/// The tables that inherit from another one, its partitions among them.
fn children(s: &mut Session, parent: Oid) -> SqlResult<Vec<Oid>> {
    let key = [(pg_inherits::INHPARENT, Datum::from(parent))];
    let rows = s.catalog().scan(s, pg_inherits::INHERITS_RELATION_ID, &key)?;
    rows.iter().map(|row| row.oid(pg_inherits::INHRELID)).collect()
}

/// The network for a statement.
pub fn of_statement(s: &mut Session, query: &Query) -> SqlResult<Network> {
    if !is_on(s) {
        return Ok(Network::default());
    }
    let mut tables = Tables::default();
    let _ = query.visit(&mut tables);
    let mut left: Vec<Oid> = tables.0.iter().copied().collect();
    let mut nodes = BTreeSet::new();
    while let Some(table) = left.pop() {
        let rel = s.relation(table)?;
        if rel.row.bool(pg_class::RELHASSUBCLASS)? {
            let more = children(s, table)?;
            left.extend(more.into_iter().filter(|child| tables.0.insert(*child)));
        }
        if matches!(rel.kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW) {
            nodes.extend(s.store().placement(s, &rel)?.leaders);
        }
    }
    let nodes = nodes.len().max(1) as f64;
    let others = 1.0 - 1.0 / nodes;
    Ok(Network {
        trip: s.guc.real("tesela.range_lookup_cost", 25.0) * others,
        page: s.guc.real("tesela.network_cost", 1.0) * others,
        nodes,
    })
}

/// Whether the inner side of a nested loop is found by its whole key, which can be asked for many rows at once.
pub fn is_lookup(st: &State, inner: PathId) -> bool {
    if !st.glob.network.is_there() {
        return false;
    }
    let inner = &st[inner];
    let PathKind::Index(scan) = &inner.kind else { return false };
    let columns: BTreeSet<_> = scan.clauses.iter().map(|clause| clause.indexcol).collect();
    let alike = |clause: &IndexClause| {
        let family = &scan.index.opfamily[clause.indexcol];
        !clause.lossy && clause.indexquals.iter().all(|r| st[*r].mergeopfamilies.contains(family))
    };
    scan.index.primary
        && !scan.only
        && !inner.parallel_aware
        && inner.is_parameterized()
        && columns.len() == scan.index.nkeycolumns
        && scan.clauses.len() == columns.len()
        && scan.clauses.iter().all(alike)
}

/// What a nested loop saves when its trips are for many rows.
pub fn saved(p: &Planner<'_>, (outer, inner): (PathId, PathId)) -> f64 {
    if !is_lookup(p.st, inner) {
        return 0.0;
    }
    let rows = p.st[outer].rows.max(1.0);
    (rows - (rows / f64::from(LOOKUP_ROWS)).ceil()) * p.st.glob.network.trip()
}
