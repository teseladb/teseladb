//! The operators of a section and the session that drives them: it gives them the rows they read and does their work on disk.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_rel_core::columns::BATCH_ROWS;
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::services::TempFile;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::JoinType;
use teseladb_rel_nodes::instrument::{Detail, SortMethod, SortReport, Space};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Advance, Node as Tree, PlanStats, Stepper, Stepping};
use teseladb_sqlexec::filter::Filter;
use teseladb_sqlexec::join::{BuildSide, HashJoin, JoinType as Kind};
use teseladb_sqlexec::operator::{Inputs, IoRequest, IoResult, Operator, StatementEnv, Step, Took};
use teseladb_sqlexec::physical_expr::{PhysicalExpr, PhysicalSortExpr};
use teseladb_sqlexec::project::Projection;
use teseladb_sqlexec::sort::ExternalSort;
use teseladb_sqlexec::topk::TopK;
use teseladb_sqlexec::union::Union;
use teseladb_sqlplan::common::SqlError as BatchError;

use super::expr::{Expr, bind, bind_order};
use super::leaf::{Leaf, Origin, Table, schema_of};
use super::plan::{Joined, OrderedBy, Part, Section, Shape, Side, Top};
use crate::exchange::Share;
use crate::node::{PlanNode, build};
use crate::rows::{hash_mem, work_mem};
use crate::state::EState;

/// The work of one step: some batches of rows of a few columns. The session is asked between two whether it was cancelled.
const STEP_UNITS: u64 = 1 << 20;
/// The most rows of a sort with a limit that are kept in a heap.
const HEAP_ROWS: u64 = 1 << 16;

/// Why a section stops.
#[derive(Debug)]
pub(super) enum Failure {
    /// The operators cannot go on: the nodes by rows know what to do.
    Columns(BatchError),
    /// The session failed or was cancelled.
    Session(SqlError),
}

impl From<SqlError> for Failure {
    fn from(error: SqlError) -> Failure {
        Failure::Session(error)
    }
}

impl From<BatchError> for Failure {
    fn from(error: BatchError) -> Failure {
        Failure::Columns(error)
    }
}

type Result<T> = std::result::Result<T, Failure>;

/// What a source and the session share.
#[derive(Debug, Default)]
pub(super) struct Feed {
    batch: Option<RecordBatch>,
    wanted: bool,
    done: bool,
}

/// An operator that gives the batches the session leaves for it.
#[derive(Debug)]
struct Source {
    feed: Rc<RefCell<Feed>>,
    schema: SchemaRef,
}

impl Operator for Source {
    fn step(&mut self, budget: &mut Budget, _: &mut Inputs, _: &StatementEnv) -> Step {
        let mut feed = self.feed.borrow_mut();
        if let Some(batch) = feed.batch.take() {
            budget.charge(batch.num_rows(), 0);
            return Step::Output(batch);
        }
        if feed.done {
            return Step::Done;
        }
        feed.wanted = true;
        Step::Yield
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "Source"
    }
}

/// A file of what does not fit in memory, with where each piece starts and how long it is.
struct Spilled {
    file: Box<dyn TempFile>,
    pieces: Vec<(u64, usize)>,
}

/// The number of a counted operator of a node: what it gives, and what reaches its conditions.
fn number(id: i32, before: bool) -> usize {
    usize::try_from(id).unwrap_or(0) * 2 + usize::from(before)
}

/// The operators of a section in execution.
pub(super) struct Machine {
    root: Tree,
    stepper: Stepper,
    env: StatementEnv,
    leaves: Vec<Leaf>,
    files: BTreeMap<u64, Spilled>,
    stats: Rc<PlanStats>,
    /// What the operators that keep rows took, by their node, and the memory each one may take.
    took: BTreeMap<i32, Rc<Took>>,
    memory: usize,
    time: bool,
}

/// What builds the operators.
struct Grower<'a> {
    s: &'a mut Session,
    es: &'a Rc<EState>,
    views: bool,
    leaves: &'a mut std::vec::IntoIter<Origin>,
    ready: Vec<Leaf>,
    stats: Rc<PlanStats>,
    took: BTreeMap<i32, Rc<Took>>,
}

/// The sources of a section, in the order its operators take them. They are made before the plan runs, as all its nodes.
#[derive(Default)]
pub(super) struct Sources(Vec<Origin>);

impl Sources {
    pub fn new(s: &mut Session, es: &Rc<EState>, section: &Section) -> SqlResult<Sources> {
        let mut all = Vec::new();
        Sources::add(s, es, &section.part, &mut all)?;
        Ok(Sources(all))
    }

    fn add(s: &mut Session, es: &Rc<EState>, part: &Part, all: &mut Vec<Origin>) -> SqlResult<()> {
        match part {
            Part::Table { table, aware, columns, .. } => {
                let rel = es.scanned(s, *table)?;
                let share = Share::new(es, *aware, Some(&rel));
                all.push(Origin::Table(Table::new(rel, columns.clone(), share)));
            }
            Part::Rows(node, _) => all.push(Origin::Node(build(s, es, node)?)),
            Part::Append { parts, .. } => {
                for part in parts {
                    Sources::add(s, es, part, all)?;
                }
            }
            Part::Join(join) => {
                Sources::add(s, es, &join.left.part, all)?;
                Sources::add(s, es, &join.right.part, all)?;
            }
        }
        Ok(())
    }

    /// The same to run again: the tables go on with what they had, whose rows no parameter changes.
    pub fn again(self, s: &mut Session, es: &Rc<EState>, section: &Section) -> SqlResult<Sources> {
        let mut all = Sources::new(s, es, section)?;
        for (new, old) in all.0.iter_mut().zip(self.0) {
            if let (Origin::Table(new), Origin::Table(old)) = (new, old) {
                *new = old.again(s);
            }
        }
        Ok(all)
    }

    /// Shows the nodes that work by rows.
    pub fn below(&self, see: &mut dyn FnMut(&PlanNode)) {
        self.0.iter().for_each(|from| show(from, see));
    }
}

fn show(from: &Origin, see: &mut dyn FnMut(&PlanNode)) {
    if let Origin::Node(node) = from {
        see(node);
    }
}

fn schema(tree: &Tree) -> SchemaRef {
    tree.op().schema()
}

fn over(op: impl Operator + 'static, child: Tree) -> Tree {
    Tree::new(Box::new(op), vec![child])
}

type Exprs = Vec<(Rc<dyn PhysicalExpr>, String)>;

impl Grower<'_> {
    fn bind(&mut self, expr: &Expr) -> SqlResult<Rc<dyn PhysicalExpr>> {
        bind(self.s, self.es, expr, self.views)
    }

    fn source(&mut self, storages: &[Storage]) -> Result<Tree> {
        let missing = || SqlError::internal("a section has no source for a part");
        let from = self.leaves.next().ok_or_else(missing)?;
        let schema = schema_of(storages, self.views);
        let feed = Rc::new(RefCell::new(Feed::default()));
        let source = Source { feed: feed.clone(), schema: schema.clone() };
        self.ready.push(Leaf { from, storages: storages.to_vec(), schema, feed });
        Ok(Tree::leaf(Box::new(source)))
    }

    /// The columns `list` of the rows of a tree, which is the same one when they are its own.
    fn project(&mut self, tree: Tree, list: &[Expr]) -> Result<Tree> {
        let from = schema(&tree);
        let same = list.len() == from.fields().len()
            && list.iter().enumerate().all(|(i, e)| matches!(e, Expr::Column(at, _) if *at == i));
        if same {
            return Ok(tree);
        }
        let mut exprs: Exprs = Vec::with_capacity(list.len());
        for (i, expr) in list.iter().enumerate() {
            exprs.push((self.bind(expr)?, i.to_string()));
        }
        Ok(over(Projection::try_new(exprs, &from)?, tree))
    }

    fn shaped(&mut self, tree: Tree, shape: &Shape) -> Result<Tree> {
        let mut tree = tree.counted(&self.stats, number(shape.id, true));
        for qual in &shape.qual {
            let filter = Filter::new(self.bind(qual)?, schema(&tree));
            tree = over(filter, tree);
        }
        let tree = self.project(tree, &shape.list)?;
        Ok(wrapped(tree).counted(&self.stats, number(shape.id, false)))
    }

    fn side(&mut self, side: &Side) -> Result<Tree> {
        let tree = self.part(&side.part)?;
        if side.more.is_empty() {
            return Ok(tree);
        }
        let mut list: Vec<Expr> = side
            .part
            .storages()
            .into_iter()
            .enumerate()
            .map(|(i, storage)| Expr::Column(i, storage))
            .collect();
        list.extend(side.more.iter().cloned());
        self.project(tree, &list)
    }

    fn part(&mut self, part: &Part) -> Result<Tree> {
        match part {
            Part::Rows(_, storages) => self.source(storages),
            Part::Table { shape, storages, .. } => {
                let tree = self.source(storages)?;
                self.shaped(tree, shape)
            }
            Part::Append { shape, parts } => {
                let mut trees = Vec::with_capacity(parts.len());
                for part in parts {
                    trees.push(self.part(part)?);
                }
                let storages = parts.first().map(Part::storages).unwrap_or_default();
                let union = Union::new(schema_of(&storages, self.views), trees.len());
                self.shaped(Tree::new(Box::new(union), trees), shape)
            }
            Part::Join(join) => {
                let left = self.side(&join.left)?;
                let right = self.side(&join.right)?;
                let right = wrapped(right).counted(&self.stats, number(join.hash, false));
                let kind = match join.kind {
                    JoinType::JoinLeft => Kind::Left,
                    JoinType::JoinRight => Kind::Right,
                    JoinType::JoinFull => Kind::Full,
                    JoinType::JoinSemi => Kind::Semi,
                    JoinType::JoinAnti => Kind::Anti,
                    _ => Kind::Inner,
                };
                let filter = join.filter.as_ref().map(|f| self.bind(f)).transpose()?;
                let op = HashJoin::try_new(
                    kind,
                    schema(&left),
                    schema(&right),
                    join.left.keys.clone(),
                    join.right.keys.clone(),
                    BuildSide::Right,
                )?
                .with_filter(filter)
                .with_took(self.took.entry(join.hash).or_default().clone());
                self.shaped(Tree::new(Box::new(op), vec![left, right]), &join.shape)
            }
        }
    }

    fn sorted(
        &mut self,
        id: i32,
        tree: Tree,
        keys: &[OrderedBy],
        bound: Option<u64>,
    ) -> Result<Tree> {
        let mut by = Vec::with_capacity(keys.len());
        for key in keys {
            let options = SortOptions { descending: key.descending, nulls_first: key.nulls_first };
            by.push(PhysicalSortExpr {
                expr: bind_order(self.s, self.es, &key.expr, self.views)?,
                options,
            });
        }
        let from = schema(&tree);
        let rows = bound.and_then(|b| usize::try_from(b).ok());
        let took = self.took.entry(id).or_default().clone();
        Ok(match (rows, bound) {
            (Some(rows), Some(..=HEAP_ROWS)) => {
                over(TopK::try_new(by, from, rows)?.with_took(took), tree)
            }
            _ => over(ExternalSort::try_new(by, from)?.with_fetch(rows).with_took(took), tree),
        })
    }
}

/// A tree that is counted by itself: its root can be one that is already counted.
fn wrapped(tree: Tree) -> Tree {
    let schema = schema(&tree);
    over(teseladb_sqlexec::limit::Limit::new(schema, 0, None), tree)
}

impl Machine {
    /// The operators over these sources, with no more rows wanted than `bound`.
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        section: &Section,
        sources: Sources,
        bound: Option<u64>,
    ) -> Result<Machine> {
        let stats = Rc::new(PlanStats::default());
        let mut env =
            StatementEnv::new(s.env().now(), s.env().random(), MemoryAccount::new(usize::MAX));
        env.batch_rows = BATCH_ROWS;
        env.operator_memory_limit = match section.top {
            Top::Sorted { .. } => work_mem(s),
            _ => hash_mem(s),
        };
        // A hash of the groups is faster over bytes that are together; what gives rows takes values of any length.
        let views = !matches!(section.top, Top::Groups { .. });
        let mut leaves = sources.0.into_iter();
        let mut grower = Grower {
            s,
            es,
            views,
            leaves: &mut leaves,
            ready: Vec::new(),
            stats: stats.clone(),
            took: BTreeMap::new(),
        };
        let tree = grower.part(&section.part)?;
        let root = match &section.top {
            Top::Rows => tree,
            Top::Sorted { id, keys, list } => {
                let tree = grower.sorted(*id, tree, keys, bound)?;
                let tree = grower.project(tree, list)?;
                wrapped(tree).counted(&stats, number(*id, false))
            }
            Top::Groups { keys, states, .. } => {
                let input = schema(&tree);
                let mut by: Exprs = Vec::with_capacity(keys.len());
                for (i, key) in keys.iter().enumerate() {
                    by.push((grower.bind(key)?, i.to_string()));
                }
                let mut bind = |e: &Expr| grower.bind(e);
                over(super::groups::aggregate(by, states, &input, &mut bind)?, tree)
            }
        };
        let (leaves, took) = (grower.ready, grower.took);
        let time = es.measure.time;
        Ok(Machine {
            root,
            stepper: Stepper::new(),
            env,
            leaves,
            files: BTreeMap::new(),
            stats,
            took,
            memory: hash_mem(s),
            time,
        })
    }

    /// The next batch with rows.
    pub fn next(&mut self, s: &mut Session, es: &Rc<EState>) -> Result<Option<RecordBatch>> {
        loop {
            s.check()?;
            for leaf in &mut self.leaves {
                if !std::mem::take(&mut leaf.feed.borrow_mut().wanted) {
                    continue;
                }
                let batch = leaf.next(s, es)?;
                let mut feed = leaf.feed.borrow_mut();
                feed.done = batch.is_none();
                feed.batch = batch;
            }
            let mut budget = Budget::new(STEP_UNITS);
            let start = if self.time { s.env().now() } else { 0 };
            let step = self.stepper.advance_to_io(&mut self.root, &self.env, &mut budget)?;
            if self.time {
                let took = u64::try_from(s.env().now() - start).unwrap_or(0);
                self.stepper.charge(&self.root, took);
            }
            match step {
                Stepping::Io(request) => {
                    let done = self.on_disk(s, request)?;
                    self.stepper.complete_io(&mut self.root, done);
                }
                Stepping::Advanced(Advance::Batch(batch)) if batch.num_rows() > 0 => {
                    return Ok(Some(batch));
                }
                Stepping::Advanced(Advance::Done) => return Ok(None),
                Stepping::Advanced(_) => {}
            }
        }
    }

    fn on_disk(&mut self, s: &mut Session, request: IoRequest) -> SqlResult<IoResult> {
        let missing = || SqlError::internal("a file of an operator is not there");
        Ok(match request {
            IoRequest::SpillWrite { file, chunk } => {
                let spilled = match self.files.entry(file.0) {
                    std::collections::btree_map::Entry::Occupied(at) => at.into_mut(),
                    std::collections::btree_map::Entry::Vacant(at) => {
                        at.insert(Spilled { file: s.store().temp_file(s)?, pieces: Vec::new() })
                    }
                };
                let from = spilled.file.append(s, &chunk)?;
                spilled.pieces.push((from, chunk.len()));
                IoResult::Written { file, chunk: spilled.pieces.len() as u32 - 1 }
            }
            IoRequest::SpillRead { file, chunk } => {
                let spilled = self.files.get_mut(&file.0).ok_or_else(missing)?;
                let (from, length) = *spilled.pieces.get(chunk as usize).ok_or_else(missing)?;
                let mut bytes = vec![0; length];
                spilled.file.read(s, from, &mut bytes)?;
                IoResult::Bytes(bytes)
            }
            IoRequest::SpillDelete { file } => {
                self.files.remove(&file.0);
                IoResult::Deleted
            }
            IoRequest::ArchiveRead { .. } => return Err(missing()),
        })
    }

    /// The rows a node gave, those that reached its conditions and its time.
    pub fn counted(&self, id: i32) -> (u64, u64, u64) {
        let (gave, had) = (self.stats.get(number(id, false)), self.stats.get(number(id, true)));
        (gave.rows, had.rows, gave.time_micros + had.time_micros)
    }

    /// The sources, when it is not going on.
    pub fn sources(self) -> Sources {
        Sources(self.leaves.into_iter().map(|leaf| leaf.from).collect())
    }

    /// What the table of a join says of itself, with `came` rows.
    pub fn table(&self, join: &Joined, came: u64) -> Detail {
        let took = self.took.get(&join.hash).cloned().unwrap_or_default();
        Detail::Hash(join.estimate.report(self.memory, came, &took))
    }

    /// How the node `id` sorted its rows, which would give only `bound`.
    pub fn sort(&self, id: i32, bound: Option<u64>) -> Detail {
        let Some(took) = self.took.get(&id) else { return Detail::None };
        let some = bound.is_some_and(|b| b <= HEAP_ROWS && took.rows.get() > b.saturating_mul(2));
        let method = match took.runs.get() {
            0 if some => SortMethod::TopN,
            0 => SortMethod::Quick,
            1 => SortMethod::External,
            _ => SortMethod::ExternalMerge,
        };
        let on_disk = took.runs.get() > 0;
        let bytes = if on_disk { took.written.get() } else { took.peak.get() as u64 };
        Detail::Sort(SortReport { method, space: Space { on_disk, bytes } })
    }

    /// Shows the nodes that work by rows.
    pub fn below(&self, see: &mut dyn FnMut(&PlanNode)) {
        self.leaves.iter().for_each(|leaf| show(&leaf.from, see));
    }
}
