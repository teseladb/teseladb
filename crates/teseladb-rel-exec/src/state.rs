//! The state of a plan in execution that all its nodes share, and the rows that pass between them. Translated from
//! executor/execUtils.c and executor/execTuples.c of the reference (see NOTICE).

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_class, pg_language};
use teseladb_rel_core::services::{RowId, Snapshot, StoredRow};
use teseladb_rel_core::{
    Datum, FnInfo, HashMap, HashSet, Oid, Relation, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::instrument::Measure;
use teseladb_rel_nodes::pipeline::{Launches, Params};
use teseladb_rel_nodes::{
    Bitmapset, CmdType, Node, PlannedStmt, RTEPermissionInfo, RangeTblEntry, SubPlan,
};

use crate::exchange::{Flow, Mesh, Workers};
use crate::foreign::ScanThere;
use crate::modify::Waiting;
use crate::node::PlanNode;

/// Where a row of a table is and who wrote it.
#[derive(Clone, Debug)]
pub(crate) struct System {
    pub id: RowId,
    pub ctid: (u32, u16),
    pub xmin: u64,
    /// The transaction that took the row away, changed it or holds it, when the statement knows it; 0 without one.
    pub xmax: u64,
    pub table: Oid,
    /// It never was a row of a table as it is: only its place and its table are known.
    pub bare: bool,
}

/// What a row between two nodes holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct SlotData {
    pub row: Row,
    pub system: Option<System>,
}

/// A row between two nodes. Its copies share it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Slot(Rc<SlotData>);

impl Deref for Slot {
    type Target = SlotData;

    fn deref(&self) -> &SlotData {
        &self.0
    }
}

impl From<SlotData> for Slot {
    fn from(data: SlotData) -> Slot {
        Slot(Rc::new(data))
    }
}

impl Slot {
    pub fn new(row: Row) -> Slot {
        Slot(Rc::new(SlotData { row, system: None }))
    }

    pub fn stored(row: StoredRow, table: Oid) -> Slot {
        let system =
            System { id: row.id, ctid: row.ctid, xmin: row.xmin, xmax: 0, table, bare: false };
        Slot(Rc::new(SlotData { row: row.row, system: Some(system) }))
    }

    pub fn with_system(row: Row, system: System) -> Slot {
        Slot(Rc::new(SlotData { row, system: Some(system) }))
    }

    /// A row with every column null.
    pub fn nulls(columns: usize) -> Slot {
        Slot::new(Row(vec![None; columns]))
    }

    /// Its values, to write others over them when nobody else has the row and it is of no table.
    pub fn alone(&mut self) -> Option<&mut Vec<Option<Datum>>> {
        Rc::get_mut(&mut self.0).filter(|data| data.system.is_none()).map(|data| &mut data.row.0)
    }

    /// Another row in the same place of the table.
    pub fn moved(&self, row: Row) -> Slot {
        Slot(Rc::new(SlotData { row, system: self.0.system.clone() }))
    }

    /// About how many bytes it takes, for the limits of memory.
    pub fn size(&self) -> usize {
        let of = |v: &Option<Datum>| match v {
            Some(Datum::Bytes(b)) => b.len() + 16,
            _ => 0,
        };
        48 + self.0.row.0.iter().map(|v| size_of::<Option<Datum>>() + of(v)).sum::<usize>()
    }

    /// The column `attnum`, from 1.
    pub fn get(&self, attnum: i16) -> Option<&Datum> {
        self.0.row.get(attnum)
    }
}

/// A parameter a part of the plan gives to another.
#[derive(Clone, Debug)]
pub(crate) enum ParamExec {
    Value(Option<Datum>),
    /// The subquery that gives it has not run yet.
    Pending(Rc<SubPlan>),
}

/// The state of a plan in execution.
pub(crate) struct EState {
    pub stmt: Rc<PlannedStmt>,
    /// The parameters of the statement.
    pub params: Params,
    exec: RefCell<Vec<ParamExec>>,
    /// When each one changed last, and the count of the changes.
    changes: RefCell<Vec<u64>>,
    clock: Cell<u64>,
    /// The subplans, by their number less one.
    pub subplans: RefCell<Vec<Option<Rc<RefCell<PlanNode>>>>>,
    relations: RefCell<HashMap<u32, Rc<Relation>>>,
    /// What the nodes that read the same rows share, by the number of their parameter.
    shared: RefCell<HashMap<i32, Rc<dyn Any>>>,
    /// The tables whose rows a node above the scans finds again, to change them or to lock them. The `ctid` their scans give
    /// carries the place of the row, which only goes from a node to another.
    marked: HashSet<u32>,
    /// The rows a second look at a changed row reads instead of its tables, by the number of the table; without one for a
    /// table that gives no row.
    pub recheck: RefCell<Option<HashMap<u32, Option<Slot>>>>,
    /// The plans each pruning of the statement left when it started, and the tables they do not read.
    pub pruned: RefCell<HashMap<usize, Bitmapset>>,
    pub left_out: RefCell<Bitmapset>,
    /// What to measure of the nodes.
    pub measure: Measure,
    /// Whether the plan is made ready to run, or only to be shown.
    pub purpose: Purpose,
    /// The snapshot that has to see a row the statement changes too, for the queries of the foreign keys
    /// (`es_crosscheck_snapshot`).
    pub crosscheck: Option<Snapshot>,
    /// Whether other sessions may run a part of the plan.
    pub parallel: Cell<bool>,
    /// The workers it asked for and those it had, from its start.
    pub launches: Cell<Launches>,
    /// The part of the rows that the nodes being built give in this session, below a `Gather` or in a worker.
    pub flow: RefCell<Option<Rc<Flow>>>,
    /// The other workers of the same work, in one of them.
    pub mesh: RefCell<Option<Rc<Mesh>>>,
    /// Whether some node of the plan sends rows to them.
    pub exchanges: Cell<bool>,
    /// The workers of each `Gather`.
    pub workers: RefCell<Vec<Rc<RefCell<Workers>>>>,
    /// The rows of the last row given that were locked, by the number of their table.
    pub locked: RefCell<HashMap<u32, Option<RowId>>>,
    /// How many rows the statement changed.
    pub processed: Cell<u64>,
    /// Whether a function or a trigger of the statement can change rows by itself.
    pub calls_out: Cell<bool>,
    /// The rows the statement has written, when it matters whether it was itself who changed one: where each one is now, or
    /// none if it was taken away.
    pub written: RefCell<HashMap<(Oid, RowId), Option<RowId>>>,
    /// The row a change made whole in another place has just changed, and its `ctid` there.
    pub changed_there: RefCell<Option<(Row, (u32, u16))>>,
    /// The new rows of foreign tables that wait to go with others.
    pub waiting_there: Waiting,
    /// The scans of foreign tables that are open.
    pub open_there: RefCell<Vec<ScanThere>>,
}

impl EState {
    pub fn new(stmt: Rc<PlannedStmt>, params: Params) -> EState {
        let exec = vec![ParamExec::Value(None); stmt.param_exec_types.len()];
        let marked = marked(&stmt);
        EState {
            stmt,
            params,
            changes: RefCell::new(vec![0; exec.len()]),
            clock: Cell::new(0),
            exec: RefCell::new(exec),
            subplans: RefCell::default(),
            relations: RefCell::default(),
            shared: RefCell::default(),
            marked,
            recheck: RefCell::default(),
            pruned: RefCell::default(),
            left_out: RefCell::default(),
            measure: Measure::default(),
            purpose: Purpose::Run,
            crosscheck: None,
            parallel: Cell::new(false),
            launches: Cell::default(),
            flow: RefCell::default(),
            mesh: RefCell::default(),
            exchanges: Cell::new(false),
            workers: RefCell::default(),
            locked: RefCell::default(),
            processed: Cell::new(0),
            calls_out: Cell::new(false),
            written: RefCell::default(),
            changed_there: RefCell::default(),
            waiting_there: RefCell::default(),
            open_there: RefCell::default(),
        }
    }

    /// Builds some nodes whose rows are divided among the sessions as `flow` says, or not at all.
    pub fn within<T>(&self, flow: Option<Rc<Flow>>, build: impl FnOnce() -> T) -> T {
        let outer = self.flow.replace(flow);
        let built = build();
        self.flow.replace(outer);
        built
    }

    /// The parameter `id`; the subquery that gives it runs the first time.
    pub fn param(self: &Rc<Self>, s: &mut Session, id: i32) -> SqlResult<Option<Datum>> {
        let pending = match self.exec.borrow().get(id as usize) {
            Some(ParamExec::Value(value)) => return Ok(value.clone()),
            Some(ParamExec::Pending(plan)) => plan.clone(),
            None => return Err(no_param(id)),
        };
        crate::expr::subplan::run_init_plan(s, self, &pending)?;
        match self.exec.borrow().get(id as usize) {
            Some(ParamExec::Value(value)) => Ok(value.clone()),
            _ => Err(SqlError::internal("an initial plan did not give its parameter")),
        }
    }

    /// Gives a value to the parameter `id`.
    pub fn set_param(&self, id: i32, value: ParamExec) -> SqlResult<()> {
        let mut exec = self.exec.borrow_mut();
        let slot = exec.get_mut(id as usize).ok_or_else(|| no_param(id))?;
        // The value a subquery that waited gives is no change: marking it was.
        if !matches!((&*slot, &value), (ParamExec::Pending(_), ParamExec::Value(_))) {
            self.clock.set(self.clock.get() + 1);
            self.changes.borrow_mut()[id as usize] = self.clock.get();
        }
        *slot = value;
        Ok(())
    }

    /// Says that what the parameter `id` stands for changed, for one that holds no value of its own.
    pub fn touch(&self, id: i32) -> SqlResult<()> {
        self.set_param(id, ParamExec::Value(None))
    }

    /// How many times a parameter has changed.
    pub fn clock(&self) -> u64 {
        self.clock.get()
    }

    /// Which of some parameters changed after a moment.
    pub fn changed(&self, since: u64, of: &Bitmapset) -> Bitmapset {
        let changes = self.changes.borrow();
        of.iter().filter(|id| changes.get(*id).is_some_and(|at| *at > since)).collect()
    }

    /// Takes the parameters the parts of another run of the same plan gave.
    pub fn take_params(&self, from: &EState) {
        self.exec.borrow_mut().clone_from(&from.exec.borrow());
    }

    /// What the statement asks of the table `index` for the user; `None` when it asks nothing.
    pub fn permissions(&self, index: u32) -> SqlResult<Option<&RTEPermissionInfo>> {
        let number = self.range_table(index)?.perminfoindex as usize;
        match number.checked_sub(1).map(|i| self.stmt.perm_infos.get(i)) {
            None => Ok(None),
            Some(Some(Node::RTEPermissionInfo(info))) => Ok(Some(info)),
            Some(_) => Err(SqlError::internal(format!("invalid perminfoindex {number}"))),
        }
    }

    /// The subplan with this number, from 1.
    pub fn subplan(&self, number: i32) -> SqlResult<Rc<RefCell<PlanNode>>> {
        let plans = self.subplans.borrow();
        plans
            .get((number - 1) as usize)
            .cloned()
            .flatten()
            .ok_or_else(|| SqlError::internal(format!("subplan \"{number}\" was not initialized")))
    }

    /// The table `index` of the statement, from 1.
    pub fn range_table(&self, index: u32) -> SqlResult<&RangeTblEntry> {
        match self.stmt.rtable.get((index as usize).wrapping_sub(1)) {
            Some(Node::RangeTblEntry(rte)) => Ok(rte),
            _ => Err(SqlError::internal(format!("there is no table {index} in the statement"))),
        }
    }

    /// What a scan of the table `index` gives instead of its rows, in a second look at a changed row.
    pub fn instead_of(&self, index: u32) -> Option<Option<Slot>> {
        self.recheck.borrow().as_ref()?.get(&index).cloned()
    }

    /// The tables open so far.
    pub fn tables(&self) -> Vec<Oid> {
        self.relations.borrow().values().map(|rel| rel.oid).collect()
    }

    /// The relation of the table `index`.
    pub fn relation(&self, s: &mut Session, index: u32) -> SqlResult<Rc<Relation>> {
        if let Some(rel) = self.relations.borrow().get(&index) {
            return Ok(rel.clone());
        }
        let rel = s.relation(self.range_table(index)?.relid)?;
        self.relations.borrow_mut().insert(index, rel.clone());
        Ok(rel)
    }

    /// Notes a function the statement calls: one written by a user can change rows.
    pub fn calls(&self, function: &FnInfo) {
        use pg_language::{CLANGUAGE_ID, INTERNALLANGUAGE_ID};
        if ![CLANGUAGE_ID, INTERNALLANGUAGE_ID].contains(&function.language) {
            self.calls_out.set(true);
        }
    }

    /// Whether some `ctid` carries the place of its row.
    pub fn marks_rows(&self) -> bool {
        !self.marked.is_empty()
    }

    /// Whether that of a table does.
    pub fn marks(&self, index: i32) -> bool {
        u32::try_from(index).is_ok_and(|index| self.marked.contains(&index))
    }

    /// The relation of the table `index`, to read its rows (`ExecOpenScanRelation`).
    pub fn scanned(&self, s: &mut Session, index: u32) -> SqlResult<Rc<Relation>> {
        let rel = self.relation(s, index)?;
        if self.purpose == Purpose::Run && !rel.row.bool(pg_class::RELISPOPULATED)? {
            let message = format!("materialized view \"{}\" has not been populated", rel.name);
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
                .hint("Use the REFRESH MATERIALIZED VIEW command."));
        }
        Ok(rel)
    }

    /// What the nodes with the parameter `id` share, made by the first one.
    pub fn shared<T: 'static>(&self, id: i32, make: impl FnOnce() -> T) -> SqlResult<Rc<T>> {
        let make = || Rc::new(make()) as Rc<dyn Any>;
        let shared = self.shared.borrow_mut().entry(id).or_insert_with(make).clone();
        shared.downcast().map_err(|_| SqlError::internal("a parameter is shared by other nodes"))
    }
}

fn no_param(id: i32) -> SqlError {
    SqlError::internal(format!("there is no parameter {id} in the plan"))
}

/// The tables a statement changes or locks rows of.
fn marked(stmt: &PlannedStmt) -> HashSet<u32> {
    let mut marked = HashSet::default();
    let changes = stmt.command_type != CmdType::CmdSelect || stmt.has_modifying_cte;
    if !changes && stmt.row_marks.is_empty() {
        return marked;
    }
    let mut note = |numbers: &[Node]| {
        marked.extend(numbers.iter().filter_map(|n| match n {
            Node::IntItem(n) => u32::try_from(*n).ok(),
            _ => None,
        }));
    };
    let mut lock = Vec::new();
    // Only the top of a plan or of a subplan changes rows.
    for plan in stmt.plan_tree.iter().chain(&stmt.subplans) {
        let Node::ModifyTable(n) = plan else { continue };
        if n.operation != CmdType::CmdInsert {
            note(&n.result_relations);
        }
        lock.extend(&n.row_marks);
    }
    for mark in lock.into_iter().chain(&stmt.row_marks) {
        if let Node::PlanRowMark(mark) = mark {
            note(&[Node::IntItem(mark.rti as i32)]);
        }
    }
    marked
}

/// The set of the numbers in a list.
pub(crate) fn set_of(list: &[Node]) -> Bitmapset {
    list.iter()
        .filter_map(|n| match n {
            Node::IntItem(i) => usize::try_from(*i).ok(),
            _ => None,
        })
        .collect()
}

/// The numbers in a list.
pub(crate) fn numbers_of(list: &[Node]) -> SqlResult<Vec<i32>> {
    list.iter()
        .map(|n| match n {
            Node::IntItem(i) => Ok(*i),
            other => Err(SqlError::internal(format!("expected a number and got {}", other.tag()))),
        })
        .collect()
}
