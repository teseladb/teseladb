//! The join by hash. Translated from executor/nodeHashjoin.c and executor/nodeHash.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts, HashReport};
use teseladb_rel_nodes::{Bitmapset, Hash, HashJoin, JoinType, Node};

use super::join::{Pairs, env, right};
use super::{ExecNode, PlanNode, build, unrecognized};
use crate::expr::{Context, Env, Program, passes};
use crate::hash::{END, JoinTable};
use crate::lookup::{Site, hash_functions, is_strict};
use crate::rows::RowStore;
use crate::state::{EState, Slot, SlotData};
use crate::typing::need;

/// The side of a join that goes to the table: its rows pass as they are.
pub(super) struct HashNode(PlanNode);

impl HashNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Hash) -> SqlResult<HashNode> {
        let child = need(n.plan.lefttree.as_ref())?;
        if n.plan.parallel_aware {
            // The reference fills one table for all the sessions. Here each one has its own, with all the rows.
            return es.within(None, || build(s, es, child)).map(HashNode);
        }
        build(s, es, child).map(HashNode)
    }
}

impl ExecNode for HashNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        s.check()?;
        self.0.next(s, es, Direction::Forward)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.0.rescan(s, es, changed)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.0, Detail::None);
    }
}

/// The hash of some expressions of a row.
pub(super) struct HashKeys(Vec<HashKey>);

struct HashKey {
    value: Program,
    function: Site,
    strict: bool,
}

impl HashKeys {
    pub fn new(
        s: &mut Session,
        env: &Env<'_>,
        keys: &[Node],
        functions: &[(Oid, bool)],
        collations: &[Node],
    ) -> SqlResult<HashKeys> {
        let mut all = Vec::with_capacity(keys.len());
        for (i, (key, (function, strict))) in keys.iter().zip(functions).enumerate() {
            let collation = collations.get(i).map_or(Oid::INVALID, oid);
            let value = Program::new(s, env, key)?;
            all.push(HashKey {
                value,
                function: Site::new(s, *function, collation)?,
                strict: *strict,
            });
        }
        Ok(HashKeys(all))
    }

    /// The hash; `None` when a null makes it impossible for the row to have a match.
    pub fn hash(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Option<u32>> {
        let mut hash = 0u32;
        for key in &mut self.0 {
            hash = hash.rotate_left(1);
            match key.value.eval(s, cx)? {
                Some(value) => {
                    let one = key.function.call(s, &[Some(value)])?;
                    hash ^= one.map_or(Ok(0), |h| h.as_i32())? as u32;
                }
                None if key.strict => return Ok(None),
                None => {}
            }
        }
        Ok(Some(hash))
    }
}

fn oid(node: &Node) -> Oid {
    match node {
        Node::OidItem(oid) => *oid,
        _ => Oid::INVALID,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Build,
    NeedOuter,
    Bucket,
    FillOuter,
    FillInner,
    FillInnerNulls,
    NextBatch,
}

pub(super) struct HashJoinNode {
    outer: PlanNode,
    inner: PlanNode,
    pairs: Pairs,
    clauses: Option<Program>,
    outer_keys: HashKeys,
    inner_keys: HashKeys,
    table: Option<JoinTable>,
    /// The greatest numbers of the tables before this one.
    most: HashReport,
    /// How many rows and how wide the planner thinks the inner side is, and whether it knows its most common values.
    estimate: (f64, i32, bool),
    /// Whether the outer side starts for less than the inner side costs.
    outer_first: bool,
    /// Whether other workers wait for the rows this one reads: it reads both sides whole and in the same order as they do.
    feeds: bool,
    phase: Phase,
    /// The rows of the inner side that can have no match and have to be given.
    inner_nulls: RowStore,
    nulls_at: usize,
    /// A row of the outer side read to know whether there is any.
    first_outer: Option<Slot>,
    outer_not_empty: bool,
    current: Slot,
    /// The row of the bucket to go on from.
    at: u32,
    matched: bool,
    unmatched_from: (usize, u32),
}

impl HashJoinNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &HashJoin) -> SqlResult<HashJoinNode> {
        let Node::Hash(hash) = right(&n.join.plan)? else {
            return Err(unrecognized(right(&n.join.plan)?.tag()));
        };
        let left = need(n.join.plan.lefttree.as_ref())?;
        let outer = build(s, es, left)?;
        let inner = build(s, es, right(&n.join.plan)?)?;
        let pairs = Pairs::new(s, es, &n.join, &outer, &inner)?;
        if n.join.plan.parallel_aware
            && (pairs.fills_inner() || pairs.kind == JoinType::JoinRightSemi)
            && let Some(flow) = &*es.flow.borrow()
        {
            // Which rows of the table had a match is only known by all the sessions together.
            flow.alone.set(true);
        }
        let (mut of_outer, mut of_inner) = (Vec::new(), Vec::new());
        for operator in n.hashoperators.iter().map(oid) {
            let (left, right) = hash_functions(s, operator)?;
            let strict = is_strict(s, operator)?;
            of_outer.push((left, strict));
            of_inner.push((right, strict));
        }
        let env = env(es, &outer, &inner);
        // The keys of the inner side read the child of its node as an outer one.
        let inner_env = Env::joined(es, inner.desc.clone(), None);
        let rows = need(hash.plan.lefttree.as_ref())?.plan();
        let startup = left.plan().map_or(0.0, |p| p.startup_cost);
        Ok(HashJoinNode {
            clauses: Program::qual(s, &env, &n.hashclauses)?,
            outer_keys: HashKeys::new(s, &env, &n.hashkeys, &of_outer, &n.hashcollations)?,
            inner_keys: HashKeys::new(s, &inner_env, &hash.hashkeys, &of_inner, &n.hashcollations)?,
            pairs,
            outer,
            inner,
            table: None,
            most: HashReport::default(),
            estimate: rows.map_or((0.0, 0, false), |p| {
                (p.plan_rows, p.plan_width, hash.skew_table.is_valid())
            }),
            feeds: es.exchanges.get(),
            outer_first: startup < hash.plan.total_cost,
            phase: Phase::Build,
            inner_nulls: RowStore::default(),
            nulls_at: 0,
            first_outer: None,
            outer_not_empty: false,
            current: Slot::new(teseladb_rel_core::Row::default()),
            at: END,
            matched: false,
            unmatched_from: (0, END),
        })
    }

    /// Fills the table; `false` when the join gives no rows.
    fn build_table(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<bool> {
        self.first_outer = None;
        // An empty outer side makes the table useless.
        if !self.feeds
            && !self.pairs.fills_inner()
            && (self.pairs.fills_outer() || self.outer_first && !self.outer_not_empty)
        {
            self.first_outer = self.outer.next(s, es, Direction::Forward)?;
            self.outer_not_empty = self.first_outer.is_some();
            if !self.outer_not_empty {
                return Ok(false);
            }
        }
        let (rows, width, common) = self.estimate;
        let mut table = JoinTable::new(s, rows, width, common);
        self.inner.start_all(s);
        while let Some(row) = self.inner.next(s, es, Direction::Forward)? {
            let cx = Context::new(es).joined(Some(&row), None);
            match self.inner_keys.hash(s, &cx)? {
                Some(hash) => table.insert(s, hash, row)?,
                None if self.pairs.fills_inner() => self.inner_nulls.push(s, row)?,
                None => {}
            }
        }
        table.finish();
        self.inner.stop_all(s, table.total() + self.inner_nulls.len() as u64);
        let empty = table.total() == 0 && self.inner_nulls.len() == 0;
        self.table = Some(table);
        self.outer_not_empty = false;
        self.phase = Phase::NeedOuter;
        Ok(!empty || self.pairs.fills_outer() || self.feeds)
    }

    /// The next row of the outer side and its hash.
    fn next_outer(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        table: &mut JoinTable,
    ) -> SqlResult<Option<(Slot, Option<u32>)>> {
        if table.is_later_batch() {
            return Ok(table.outer_row(s)?.map(|(hash, row)| (row, Some(hash))));
        }
        loop {
            let row = match self.first_outer.take() {
                Some(row) => row,
                None => match self.outer.next(s, es, Direction::Forward)? {
                    Some(row) => row,
                    None => return Ok(None),
                },
            };
            let cx = Context::new(es).joined(Some(&row), None);
            let hash = self.outer_keys.hash(s, &cx)?;
            if hash.is_some() {
                self.outer_not_empty = true;
            } else if !self.pairs.fills_outer() {
                continue;
            }
            return Ok(Some((row, hash)));
        }
    }

    /// The next row of the bucket with the same hash that meets the conditions on it.
    fn next_in_bucket(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        table: &JoinTable,
    ) -> SqlResult<Option<Slot>> {
        while let Some(row) = table.row(self.at) {
            let outer: &SlotData = &self.current;
            let cx = Context::new(es).joined(Some(outer), Some(row));
            if passes(&mut self.clauses, s, &cx)? {
                return Ok(Some(row.clone()));
            }
            self.at = table.after(self.at);
        }
        Ok(None)
    }

    /// Goes on in the bucket of the row in course. A pair that joins and has to be given is given.
    fn bucket(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        table: &mut JoinTable,
    ) -> SqlResult<Option<Slot>> {
        let Some(inner) = self.next_in_bucket(s, es, table)? else {
            self.phase = Phase::FillOuter;
            return Ok(None);
        };
        let at = self.at;
        self.at = table.after(at);
        if self.pairs.kind == JoinType::JoinRightSemi && table.is_matched(at)
            || !self.pairs.joins(s, es, &self.current, &inner)?
        {
            return Ok(None);
        }
        self.matched = true;
        table.set_matched(at);
        if self.pairs.kind == JoinType::JoinAnti || self.pairs.single {
            self.phase = Phase::NeedOuter;
        }
        if matches!(self.pairs.kind, JoinType::JoinAnti | JoinType::JoinRightAnti) {
            return Ok(None);
        }
        self.pairs.row(s, es, &self.current, &inner)
    }

    fn step(&mut self, s: &mut Session, es: &Rc<EState>, table: &mut JoinTable) -> SqlResult<Step> {
        let row = match self.phase {
            Phase::Build => None,
            Phase::NeedOuter => {
                self.need_outer(s, es, table)?;
                None
            }
            Phase::Bucket => self.bucket(s, es, table)?,
            Phase::FillOuter => {
                self.phase = Phase::NeedOuter;
                if self.matched || !self.pairs.fills_outer() {
                    None
                } else {
                    self.pairs.outer_alone(s, es, &self.current)?
                }
            }
            Phase::FillInner => match table.unmatched(&mut self.unmatched_from) {
                Some(inner) => self.pairs.inner_alone(s, es, inner)?,
                None if self.inner_nulls.len() > 0 => {
                    self.phase = Phase::FillInnerNulls;
                    None
                }
                None => {
                    self.phase = Phase::NextBatch;
                    None
                }
            },
            Phase::FillInnerNulls => match self.inner_nulls.get(s, self.nulls_at)? {
                Some(inner) => {
                    self.nulls_at += 1;
                    self.pairs.inner_alone(s, es, &inner)?
                }
                None => {
                    self.phase = Phase::NextBatch;
                    None
                }
            },
            Phase::NextBatch => {
                let (outer, inner) = (self.pairs.fills_outer(), self.pairs.fills_inner());
                if !table.next_batch(s, outer, inner)? {
                    return Ok(Step::End);
                }
                self.phase = Phase::NeedOuter;
                None
            }
        };
        Ok(row.map_or(Step::Again, Step::Row))
    }

    fn need_outer(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        table: &mut JoinTable,
    ) -> SqlResult<()> {
        let Some((row, hash)) = self.next_outer(s, es, table)? else {
            self.unmatched_from = (0, END);
            self.phase = if self.pairs.fills_inner() { Phase::FillInner } else { Phase::NextBatch };
            return Ok(());
        };
        self.current = row;
        self.matched = false;
        let Some(hash) = hash else {
            self.phase = Phase::FillOuter;
            return Ok(());
        };
        if !table.defer(s, hash, &self.current)? {
            self.at = table.first(hash);
            self.phase = Phase::Bucket;
        }
        Ok(())
    }
}

enum Step {
    Row(Slot),
    Again,
    End,
}

impl ExecNode for HashJoinNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        if self.phase == Phase::Build && !self.build_table(s, es)? {
            return Ok(None);
        }
        let Some(mut table) = self.table.take() else { return Ok(None) };
        let result = loop {
            if let Err(e) = s.check() {
                break Err(e);
            }
            match self.step(s, es, &mut table) {
                Ok(Step::Row(row)) => break Ok(Some(row)),
                Ok(Step::Again) => {}
                Ok(Step::End) => break Ok(None),
                Err(e) => break Err(e),
            }
        };
        self.table = Some(table);
        result
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        let kept = self.table.as_mut().filter(|t| t.batches() == 1);
        match kept {
            Some(table) if !self.inner.reads(changed) => {
                table.reset_matches();
                self.outer_not_empty = false;
                self.phase = Phase::NeedOuter;
            }
            _ => {
                if let Some(table) = self.table.take() {
                    self.most = table.report().most(self.most);
                }
                self.inner_nulls.clear();
                self.phase = Phase::Build;
                self.inner.rescan(s, es, changed)?;
            }
        }
        self.nulls_at = 0;
        (self.at, self.matched, self.first_outer) = (END, false, None);
        self.outer.rescan(s, es, changed)
    }

    fn facts(&self) -> Facts {
        self.pairs.facts()
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.outer, Detail::None);
        let table = self.table.as_ref().map_or(self.most, |t| t.report().most(self.most));
        // The numbers of the table are those of the node that fills it.
        see(&self.inner, if table.batches == 0 { Detail::None } else { Detail::Hash(table) });
    }
}
