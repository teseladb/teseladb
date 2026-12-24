//! A table read where its rows are (034 FR-006): the ranges send only those that meet some conditions, or the groups of the first
//! of two phases. When the store does not do it, the rows are read and looked at here.

use std::rc::Rc;

use teseladb_rel_core::pushed::GroupScan;
use teseladb_rel_core::services::{Direction, RowScan, ScanSpec};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{Agg, Bitmapset, Node, OUTER_VAR, Plan, RemoteScan, Scan, Var};

use super::scan::{Rows, ScanNode, place_of, wanted_columns};
use super::{ExecNode, Place, PlanNode, build};
use crate::exchange::Share;
use crate::expr::{Context, Env, Program, passes};
use crate::remote::{Adds, Condition, Output, adds, conditions, state_value};
use crate::state::{EState, Slot};
use crate::typing::{need, target};

/// The value of an expression that is the same for all the rows.
fn give(es: &Rc<EState>) -> impl FnMut(&mut Session, &Node) -> SqlResult<Option<Datum>> + '_ {
    |s, node| Program::new(s, &Env::new(es), node)?.eval(s, &Context::new(es))
}

/// The rows that meet the conditions.
struct Taken {
    rel: Rc<Relation>,
    columns: Option<Vec<i16>>,
    condition: Option<Condition>,
    /// The same, for the rows the ranges did not look at.
    here: Option<Program>,
    scan: Option<Box<dyn RowScan>>,
    /// Whether the ranges look at them.
    is_sent: bool,
    limit: u64,
    left_out: u64,
    share: Share,
}

impl Taken {
    fn open(&mut self, s: &mut Session, es: &Rc<EState>, direction: Direction) -> SqlResult<()> {
        let spec = ScanSpec {
            direction,
            columns: self.columns.clone(),
            limit: self.limit,
            ..ScanSpec::default()
        };
        let filter = match &self.condition {
            Some(condition) => condition.filter(s, &mut give(es), true)?,
            None => None,
        };
        if let Some(filter) = filter
            && let Some(scan) = self.share.open_filtered(s, &self.rel, &spec, &filter)?
        {
            (self.scan, self.is_sent) = (Some(scan), true);
            return Ok(());
        }
        self.scan = Some(self.share.open(s, &self.rel, ScanSpec { limit: 0, ..spec })?);
        self.is_sent = false;
        Ok(())
    }
}

impl Rows for Taken {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        if self.scan.is_none() {
            self.open(s, es, direction)?;
        }
        let missing = || SqlError::internal("a scan that was not opened");
        while let Some(row) = self.scan.as_mut().ok_or_else(missing)?.next(s, direction)? {
            s.check()?;
            if !self.share.takes() {
                continue;
            }
            let row = Slot::stored(row, self.rel.oid);
            if self.is_sent || passes(&mut self.here, s, &Context::new(es).scan(&row))? {
                return Ok(Some(row));
            }
            self.left_out += 1;
        }
        Ok(None)
    }

    fn recheck(&mut self, s: &mut Session, es: &Rc<EState>, row: &Slot) -> SqlResult<bool> {
        passes(&mut self.here, s, &Context::new(es).scan(row))
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        // The values of the conditions can be others.
        self.scan = None;
        self.share.again();
        Ok(())
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.limit = rows.unwrap_or(0);
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        place_of(self.rel.oid, table, last)
    }

    fn facts(&self) -> Facts {
        Facts { filtered: [0, self.left_out], ..Facts::default() }
    }
}

/// The scan below the first phase of some groups: the conditions of its rows, and the column of the table each of its columns is.
fn below(agg: &Agg) -> SqlResult<(&Scan, Vec<Node>)> {
    match need(agg.plan.lefttree.as_ref())? {
        Node::SeqScan(n) => Ok((&n.scan, n.scan.plan.qual.clone())),
        Node::RemoteScan(n) if n.scan.plan.lefttree.is_none() => {
            Ok((&n.scan, n.remotequal.iter().chain(&n.scan.plan.qual).cloned().collect()))
        }
        _ => Err(SqlError::internal("the groups of a remote scan are not over a scan")),
    }
}

/// What the first phase asks of the ranges, with the conditions of its rows.
fn asked(s: &mut Session, agg: &Agg) -> SqlResult<Option<(Adds, Option<Condition>)>> {
    let (scan, quals) = below(agg)?;
    let list = &scan.plan.targetlist;
    let find = |node: &Node| -> Option<Var> {
        let Node::Var(var) = node else { return None };
        if var.varno != OUTER_VAR {
            return None;
        }
        let entry = list.get(usize::try_from(var.varattno).ok()?.checked_sub(1)?)?;
        match target(entry).ok()?.expr.as_ref()? {
            Node::Var(var) if var.varno == scan.scanrelid as i32 => Some((**var).clone()),
            _ => None,
        }
    };
    let mut groups = Vec::with_capacity(agg.grp_col_idx.len());
    for (i, column) in agg.grp_col_idx.iter().enumerate() {
        let entry = list.get(usize::try_from(*column).unwrap_or(0).wrapping_sub(1));
        let entry = entry.ok_or_else(|| SqlError::internal("a group by no column"))?;
        let Some(Node::Var(var)) = &target(entry)?.expr else { return Ok(None) };
        let var = Var { varno: OUTER_VAR, varattno: *column, ..(**var).clone() };
        groups.push((var.into(), agg.grp_operators[i], agg.grp_collations[i]));
    }
    let mut targets = Vec::with_capacity(agg.plan.targetlist.len());
    for entry in &agg.plan.targetlist {
        targets.push(need(target(entry)?.expr.as_ref())?);
    }
    let Some(adds) = adds(s, &find, &groups, &mut targets.into_iter())? else { return Ok(None) };
    if quals.is_empty() {
        return Ok(Some((adds, None)));
    }
    let condition = conditions(s, scan.scanrelid, &quals)?;
    Ok(condition.map(|condition| (adds, Some(condition))))
}

/// Where the groups come from.
enum Source {
    Ready,
    Ranges(Box<dyn GroupScan>),
    /// The plan that adds them up here.
    Here,
}

/// The groups of the rows of the table.
struct Groups {
    rel: Rc<Relation>,
    asked: Option<(Adds, Option<Condition>)>,
    share: Share,
    source: Source,
    child: PlanNode,
}

impl Groups {
    fn open(&self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Source> {
        // The rows a second look reads are not in the table.
        let Some((adds, condition)) = self.asked.as_ref().filter(|_| !es.marks_rows()) else {
            return Ok(Source::Here);
        };
        let filter = match condition {
            None => None,
            Some(condition) => match condition.filter(s, &mut give(es), true)? {
                None => return Ok(Source::Here),
                some => some,
            },
        };
        let part = self.share.part();
        let part = (part.at, part.of);
        let store = self.share.store(s, &self.rel)?;
        let scan = store.scan_groups(s, &self.rel, filter.as_ref(), &adds.by, &adds.calls, part)?;
        Ok(scan.map_or(Source::Here, Source::Ranges))
    }
}

impl ExecNode for Groups {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        s.check()?;
        if matches!(self.source, Source::Ready) {
            self.source = self.open(s, es)?;
        }
        let (Source::Ranges(scan), Some((adds, _))) = (&mut self.source, &self.asked) else {
            return self.child.next(s, es, direction);
        };
        let Some((keys, states)) = scan.next(s)? else { return Ok(None) };
        let mut row = Vec::with_capacity(adds.outputs.len());
        for output in &adds.outputs {
            row.push(match *output {
                Output::Group(at) => keys[at].clone(),
                Output::State(at, reduce) => state_value(s, &states[at], reduce)?,
            });
        }
        Ok(Some(Slot::new(Row(row))))
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.source = Source::Ready;
        self.child.rescan(s, es, changed)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}

pub(super) fn remote(
    s: &mut Session,
    es: &Rc<EState>,
    n: &RemoteScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let rel = es.scanned(s, n.scan.scanrelid)?;
    let Plan { lefttree, parallel_aware, .. } = &n.scan.plan;
    let share = Share::new(es, *parallel_aware, Some(&rel));
    if let Some(node) = lefttree {
        let Node::Agg(agg) = node else {
            return Err(SqlError::internal("a remote scan over a plan that does not group"));
        };
        let asked = asked(s, agg)?;
        let child = build(s, es, node)?;
        return Ok(Box::new(Groups { rel, asked, share, source: Source::Ready, child }));
    }
    let env = Env { scan: Some(rel.desc.clone()), ..Env::new(es) };
    let taken = Taken {
        rel: rel.clone(),
        columns: wanted_columns(&n.scan, &n.remotequal),
        condition: conditions(s, n.scan.scanrelid, &n.remotequal)?,
        here: Program::qual(s, &env, &n.remotequal)?,
        scan: None,
        is_sent: false,
        limit: 0,
        left_out: 0,
        share,
    };
    Ok(Box::new(ScanNode::new(s, es, &n.scan, rel.desc.clone(), taken)?))
}
