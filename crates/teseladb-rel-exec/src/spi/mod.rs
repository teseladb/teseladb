//! The statements a function runs and its cursors. Translated from executor/spi.c of the reference (see NOTICE).

#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_rel_core::services::{
    CheckMoment, CheckRun, FetchDirection, Isolation, Snapshot, Spi, SpiPlan, SpiResult,
};
use teseladb_rel_core::sites::{ResultSites, RowSite};
use teseladb_rel_core::{Datum, FnCall, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::hooks::{
    CommandTag, Languages, ParseContext, StatementContext, in_statement,
};
use teseladb_rel_nodes::kept::{CursorDefinition, KeptStatement, Portals, Reserve};
use teseladb_rel_nodes::pipeline::{Collect, Dest, Params, Pipeline, TopLevel};
use teseladb_rel_nodes::{
    CURSOR_OPT_NO_SCROLL, CURSOR_OPT_SCROLL, CmdType, Node, PlannedStmt, RawStmt,
};

use crate::backward::reads_backward;
use crate::execution::Checking;
use crate::sites::{Placed, asking};

/// The service.
pub fn spi() -> Rc<dyn Spi> {
    Rc::new(Statements)
}

struct Statements;

/// The statements of a text.
struct Plan {
    text: String,
    /// How its names were read, to read them again.
    context: ParseContext,
    types: Vec<Oid>,
    kept: Vec<Rc<dyn KeptStatement>>,
}

/// The rows of a statement a rule added to another go nowhere.
struct Nowhere;

impl Dest for Nowhere {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, _: &mut Session, _: &Row) -> SqlResult<bool> {
        Ok(true)
    }
}

const SELECT: &str = "SELECT";

/// The plan as this service made it.
fn plan_of(plan: &SpiPlan) -> SqlResult<Rc<Plan>> {
    plan.clone().downcast().map_err(|_| SqlError::internal("a plan of another service"))
}

impl Plan {
    fn params(&self, args: &[Option<Datum>]) -> SqlResult<Params> {
        if self.types.len() != args.len() {
            return Err(SqlError::internal(format!(
                "a statement with {} parameters got {}",
                self.types.len(),
                args.len()
            )));
        }
        Ok(self.types.iter().copied().zip(args.iter().cloned()).collect())
    }

    /// The plans of one of its statements for some values.
    fn plans(
        &self,
        s: &mut Session,
        kept: &dyn KeptStatement,
        params: &Params,
    ) -> SqlResult<Vec<Rc<PlannedStmt>>> {
        self.context.clone().scope(s, |s| kept.plans(s, params))
    }

    /// Says of an error that it is of this text.
    fn within<T>(&self, result: SqlResult<T>) -> SqlResult<T> {
        result.map_err(|e| in_statement(e, &self.text, self.context.mode))
    }
}

/// The name of the command of a kept statement that gives no rows.
fn name_without_rows(kept: &dyn KeptStatement) -> &'static str {
    match kept.tag() {
        SELECT => "SELECT INTO",
        tag => tag,
    }
}

/// Whether a plan changes nothing (`CommandIsReadOnly`).
fn is_read_only(plan: &PlannedStmt) -> bool {
    plan.command_type == CmdType::CmdSelect && plan.row_marks.is_empty() && !plan.has_modifying_cte
}

/// Fails for a statement that a function that is not volatile cannot run.
fn check_read_only(s: &mut Session, plan: &PlannedStmt) -> SqlResult<()> {
    if is_read_only(plan) {
        return Ok(());
    }
    let tag = s.slot::<CommandTag>().0;
    let name = tag(&Node::from(plan.clone()));
    Err(SqlError::unsupported(format!("{name} is not allowed in a non-volatile function")))
}

/// Whether a plan reads at a snapshot (`PlannedStmtRequiresSnapshot`).
fn needs_snapshot(plan: &PlannedStmt) -> bool {
    !matches!(
        plan.utility_stmt,
        Some(
            Node::TransactionStmt(_)
                | Node::LockStmt(_)
                | Node::VariableSetStmt(_)
                | Node::VariableShowStmt(_)
                | Node::ConstraintsSetStmt(_)
                | Node::FetchStmt(_)
                | Node::ListenStmt(_)
                | Node::NotifyStmt(_)
                | Node::UnlistenStmt(_)
                | Node::CheckPointStmt(_)
                | Node::WaitStmt(_)
        )
    )
}

/// How a function runs a statement.
struct Options<'a> {
    text: &'a str,
    params: &'a Params,
    read_only: bool,
    limit: u64,
    /// `CALL` and `DO` can end the transaction.
    nonatomic: bool,
    /// When it reads, for a query of a foreign key.
    check: Option<Moment>,
}

/// When a query of a foreign key reads.
struct Moment {
    /// Whether it sees what is committed now, whatever the level of isolation.
    latest: bool,
    /// The snapshot that has to see what it changes too.
    crosscheck: Option<Snapshot>,
}

impl Options<'_> {
    fn reads_latest(&self) -> bool {
        self.check.as_ref().is_some_and(|c| c.latest)
    }
}

/// Runs a plan whose rows go to `dest`. Gives its tag and how many rows it read or changed.
fn run_query(
    s: &mut Session,
    plan: &Rc<PlannedStmt>,
    options: &Options<'_>,
    dest: &mut dyn Dest,
) -> SqlResult<(String, u64)> {
    let tag = match plan.command_type {
        CmdType::CmdSelect => SELECT,
        CmdType::CmdInsert => "INSERT",
        CmdType::CmdUpdate => "UPDATE",
        CmdType::CmdDelete => "DELETE",
        CmdType::CmdMerge => "MERGE",
        _ => return Err(SqlError::internal("SPI_ERROR_OPUNKNOWN")),
    };
    let limit = if plan.can_set_tag { options.limit } else { 0 };
    let params = options.params.clone();
    let execute = s.slot::<Pipeline>().execute;
    s.slot::<Checking>().0 = options.check.as_ref().map(|moment| moment.crosscheck.clone());
    let execution = execute(s, plan.clone(), params);
    // A stage that fails before it gets there leaves it.
    s.slot::<Checking>().0 = None;
    let mut execution = execution?;
    let processed = execution.run(s, true, limit, dest)?;
    execution.finish(s)?;
    Ok((tag.to_owned(), processed))
}

/// Runs a command. Gives its tag, and how many rows it counted when it is one that makes a table or copies.
fn run_command(
    s: &mut Session,
    plan: &PlannedStmt,
    options: &Options<'_>,
    dest: &mut dyn Dest,
) -> SqlResult<(String, Option<u64>)> {
    let utility = s.slot::<Pipeline>().utility;
    s.slot::<TopLevel>().0 = false;
    let context = s.slot::<StatementContext>();
    let before = std::mem::replace(&mut context.nonatomic, options.nonatomic);
    let result = utility(s, plan, options.text, options.params.clone(), dest);
    s.slot::<StatementContext>().nonatomic = before;
    let tag = result?.tag;
    let (name, count) = match tag.rsplit_once(' ') {
        Some((name, count)) if count.bytes().all(|b| b.is_ascii_digit()) => {
            (name.strip_suffix(" 0").unwrap_or(name).to_owned(), count.parse().ok())
        }
        _ => (tag, None),
    };
    let count = match &plan.utility_stmt {
        // Without any it was there already, or it was asked for without its rows.
        Some(Node::CreateTableAsStmt(_)) => Some(count.filter(|_| name == SELECT).unwrap_or(0)),
        Some(Node::CopyStmt(_)) => Some(count.unwrap_or(0)),
        _ => None,
    };
    Ok((name, count))
}

fn run_plan(
    s: &mut Session,
    plan: &Rc<PlannedStmt>,
    options: &Options<'_>,
) -> SqlResult<(SpiResult, Vec<RowSite>)> {
    let mut rows = Placed::default();
    let mut nowhere = Nowhere;
    let dest: &mut dyn Dest = if plan.can_set_tag { &mut rows } else { &mut nowhere };
    let (tag, processed) = if plan.utility_stmt.is_none() {
        let (tag, processed) = asking(s, |s| run_query(s, plan, options, dest))?;
        (tag, Some(processed))
    } else {
        run_command(s, plan, options, dest)?
    };
    let Placed { rows: Collect { desc, rows }, sites } = rows;
    let processed = processed.unwrap_or(rows.len() as u64);
    Ok((SpiResult { desc, rows, processed, tag }, sites))
}

/// Runs something with a new snapshot.
fn with_snapshot<T>(
    s: &mut Session,
    snapshot: Snapshot,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let txn = s.txn();
    txn.push_snapshot(s, snapshot);
    let result = run(s);
    txn.pop_snapshot(s);
    result
}

/// Runs the plans a statement became and gives what the one that counts did. `advances` says that the snapshot is of this
/// call and has to see what each plan did before the next one.
fn run_plans(
    s: &mut Session,
    plans: &[Rc<PlannedStmt>],
    options: &Options<'_>,
    advances: bool,
) -> SqlResult<Option<(SpiResult, Vec<RowSite>)>> {
    let mut result = None;
    for plan in plans {
        match &plan.utility_stmt {
            Some(Node::CopyStmt(copy)) if copy.filename.is_none() => {
                return Err(SqlError::internal("SPI_ERROR_COPY"));
            }
            Some(Node::TransactionStmt(_)) => {
                return Err(SqlError::internal("SPI_ERROR_TRANSACTION"));
            }
            _ => {}
        }
        if options.read_only {
            check_read_only(s, plan)?;
        }
        if advances {
            let txn = s.txn();
            txn.command_counter_increment(s)?;
            txn.update_active_snapshot(s)?;
        }
        let done = run_plan(s, plan, options)?;
        if plan.can_set_tag {
            result = Some(done);
        }
    }
    Ok(result)
}

fn run(
    s: &mut Session,
    plan: &Plan,
    args: &[Option<Datum>],
    (read_only, limit): (bool, u64),
    check: Option<Moment>,
) -> SqlResult<SpiResult> {
    let params = plan.params(args)?;
    let nonatomic =
        check.is_none() && s.slot::<StatementContext>().nonatomic && s.txn().depth(s) <= 1;
    let text = &plan.text;
    let options = Options { text, params: &params, read_only, limit, nonatomic, check };
    // The snapshot that a check asks for is there before its query is planned: which partitions there are depends on it.
    let (result, sites) = if options.reads_latest() {
        let snapshot = s.txn().catalog_snapshot(s)?;
        with_snapshot(s, snapshot, |s| run_kept(s, plan, &options))?
    } else {
        run_kept(s, plan, &options)?
    };
    // Last, as what it ran could run others.
    s.slot::<ResultSites>().0 = sites;
    Ok(result)
}

/// Runs the statements of a plan, each one with a snapshot of its own unless there is one for all.
fn run_kept(
    s: &mut Session,
    plan: &Plan,
    options: &Options<'_>,
) -> SqlResult<(SpiResult, Vec<RowSite>)> {
    let (read_only, given) = (options.read_only, options.reads_latest());
    let mut last = (SpiResult::default(), Vec::new());
    for kept in &plan.kept {
        let plans = plan.plans(s, &**kept, options.params)?;
        let reads = plans.len() > 1 || plans.first().is_some_and(|p| needs_snapshot(p));
        let done = if given {
            run_plans(s, &plans, options, reads && !read_only)?
        } else if reads && !options.nonatomic && !read_only {
            let snapshot = s.txn().statement_snapshot(s)?;
            with_snapshot(s, snapshot, |s| run_plans(s, &plans, options, true))?
        } else {
            run_plans(s, &plans, options, false)?
        };
        if let Some(done) = done {
            last = done;
        }
        if !read_only {
            s.txn().command_counter_increment(s)?;
        }
    }
    Ok(last)
}

/// How a cursor moves, when who opens it does not say: as its plan allows.
fn cursor_options(
    s: &mut Session,
    plans: &[Rc<PlannedStmt>],
    scroll: Option<bool>,
) -> SqlResult<i32> {
    let one = match plans {
        [one] if one.command_type != CmdType::CmdUtility => Some(one),
        _ => None,
    };
    let locks = one.is_some_and(|p| !p.row_marks.is_empty());
    let scroll = match (scroll, one.and_then(|p| p.plan_tree.as_ref())) {
        (Some(scroll), _) => scroll,
        (None, Some(tree)) => !locks && reads_backward(s, tree)?,
        (None, None) => false,
    };
    if scroll && locks {
        let message = "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported";
        return Err(SqlError::unsupported(message).detail("Scrollable cursors must be READ ONLY."));
    }
    Ok(if scroll { CURSOR_OPT_SCROLL } else { CURSOR_OPT_NO_SCROLL })
}

fn open(
    s: &mut Session,
    plan: &Plan,
    kept: &dyn KeptStatement,
    name: Option<&str>,
    args: &[Option<Datum>],
    read_only: bool,
    scroll: Option<bool>,
) -> SqlResult<String> {
    let params = plan.params(args)?;
    // The plan may run a function that closes the cursor.
    let reserve = s.slot::<Reserve>().0;
    let name = reserve(s, name)?;
    let statements = plan.plans(s, kept, &params)?;
    let options = cursor_options(s, &statements, scroll)?;
    let txn = s.txn();
    let snapshot = if read_only {
        for one in &statements {
            check_read_only(s, one)?;
        }
        txn.active_snapshot(s)?
    } else {
        txn.command_counter_increment(s)?;
        txn.statement_snapshot(s)?
    };
    let open = s.slot::<Portals>().open;
    open(
        s,
        CursorDefinition {
            name,
            text: Rc::from(plan.text.as_str()),
            tag: kept.tag(),
            statements,
            params,
            options,
            snapshot,
        },
    )
}

/// The characteristics of a transaction.
struct Modes {
    isolation: Isolation,
    read_only: bool,
    deferrable: bool,
}

impl Modes {
    /// Those of the transaction in course.
    fn current(s: &mut Session) -> Modes {
        let txn = s.txn();
        Modes {
            isolation: txn.isolation(s),
            read_only: txn.read_only(s),
            deferrable: txn.deferrable(s),
        }
    }

    /// Those of a new one.
    fn of_new(s: &Session) -> Modes {
        Modes {
            isolation: match s.guc.get("default_transaction_isolation") {
                Some("serializable") => Isolation::Serializable,
                Some("repeatable read") => Isolation::RepeatableRead,
                Some("read uncommitted") => Isolation::ReadUncommitted,
                _ => Isolation::ReadCommitted,
            },
            read_only: s.guc.on("default_transaction_read_only", false),
            deferrable: s.guc.on("default_transaction_deferrable", false),
        }
    }
}

fn end(s: &mut Session, commit: bool) -> SqlResult<()> {
    let hold = s.slot::<Portals>().hold_pinned;
    hold(s)?;
    let txn = s.txn();
    if commit { txn.commit(s) } else { txn.rollback(s) }
}

impl Spi for Statements {
    fn prepare(&self, s: &mut Session, text: &str, types: &[Oid]) -> SqlResult<SpiPlan> {
        let context = s.slot::<ParseContext>().clone();
        let mode = context.mode;
        let parse = s.slot::<Pipeline>().parse;
        let keep = s.slot::<Portals>().keep;
        let all = |s: &mut Session| -> SqlResult<Vec<Rc<dyn KeptStatement>>> {
            let raw: Vec<RawStmt> = parse(s, text)?;
            raw.into_iter().map(|raw| keep(s, raw, text, types)).collect()
        };
        let kept = all(s).map_err(|e| in_statement(e, text, mode))?;
        Ok(Rc::new(Plan { text: text.to_owned(), context, types: types.to_vec(), kept }))
    }

    fn execute(
        &self,
        s: &mut Session,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
        limit: u64,
    ) -> SqlResult<SpiResult> {
        let plan = plan_of(plan)?;
        plan.within(run(s, &plan, args, (read_only, limit), None))
    }

    fn execute_check(
        &self,
        s: &mut Session,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        how: CheckRun,
    ) -> SqlResult<SpiResult> {
        let plan = plan_of(plan)?;
        let crosscheck = match how.moment {
            CheckMoment::LatestCrosschecked => {
                // It sees what the transaction itself has done.
                s.txn().command_counter_increment(s)?;
                Some(s.txn().statement_snapshot(s)?)
            }
            CheckMoment::Statement | CheckMoment::Latest => None,
        };
        let moment = Moment { latest: how.moment != CheckMoment::Statement, crosscheck };
        plan.within(run(s, &plan, args, (how.read_only, how.limit), Some(moment)))
    }

    fn open(
        &self,
        s: &mut Session,
        name: Option<&str>,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
    ) -> SqlResult<String> {
        self.open_scroll(s, name, plan, args, read_only, None)
    }

    fn open_scroll(
        &self,
        s: &mut Session,
        name: Option<&str>,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
        scroll: Option<bool>,
    ) -> SqlResult<String> {
        let plan = plan_of(plan)?;
        let wrong = |message| Err(SqlError::new(states::INVALID_CURSOR_DEFINITION, message));
        let [kept] = &plan.kept[..] else {
            return wrong("cannot open multi-query plan as cursor".to_owned());
        };
        if kept.desc().is_none() {
            return wrong(format!("cannot open {} query as cursor", name_without_rows(&**kept)));
        }
        let name = name.filter(|n| !n.is_empty());
        if let Some(name) = name
            && self.is_open(s, name)?
        {
            let message = format!("cursor \"{name}\" already exists");
            return Err(SqlError::new(states::DUPLICATE_CURSOR, message));
        }
        plan.within(open(s, &plan, &**kept, name, args, read_only, scroll))
    }

    fn fetch(&self, s: &mut Session, cursor: &str, count: i64) -> SqlResult<SpiResult> {
        self.scroll(s, cursor, FetchDirection::Forward, count, false)
    }

    fn scroll(
        &self,
        s: &mut Session,
        cursor: &str,
        direction: FetchDirection,
        count: i64,
        only_move: bool,
    ) -> SqlResult<SpiResult> {
        let portals = *s.slot::<Portals>();
        let mut found = Placed::default();
        let dest: Option<&mut dyn Dest> = if only_move { None } else { Some(&mut found) };
        let processed = asking(s, |s| (portals.fetch)(s, cursor, direction, count, dest))?;
        let desc = (portals.desc)(s, cursor)?;
        s.slot::<ResultSites>().0 = found.sites;
        Ok(SpiResult { desc, rows: found.rows.rows, processed, tag: String::new() })
    }

    fn close(&self, s: &mut Session, cursor: &str) -> SqlResult<()> {
        let close = s.slot::<Portals>().close;
        close(s, cursor)
    }

    fn is_open(&self, s: &mut Session, cursor: &str) -> SqlResult<bool> {
        let is_open = s.slot::<Portals>().is_open;
        Ok(is_open(s, cursor))
    }

    fn pin(&self, s: &mut Session, cursor: &str, pinned: bool) -> SqlResult<()> {
        let pin = s.slot::<Portals>().pin;
        pin(s, cursor, pinned)
    }

    fn end_transaction(&self, s: &mut Session, commit: bool, chain: bool) -> SqlResult<()> {
        let refused =
            |message| Err(SqlError::new(states::INVALID_TRANSACTION_TERMINATION, message));
        if !s.slot::<StatementContext>().nonatomic {
            return refused("invalid transaction termination");
        }
        let txn = s.txn();
        if txn.depth(s) > 1 {
            return refused(if commit {
                "cannot commit while a subtransaction is active"
            } else {
                "cannot roll back while a subtransaction is active"
            });
        }
        let kept = chain.then(|| Modes::current(s));
        let result = end(s, commit);
        if result.is_err() && txn.depth(s) > 0 {
            // The error of the end is the one to give.
            let _ = txn.rollback(s);
        }
        let modes = kept.unwrap_or_else(|| Modes::of_new(s));
        let started = txn.begin(s, modes.isolation, modes.read_only, modes.deferrable);
        result.and(started)
    }

    fn call(&self, s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        let languages = s.slot::<Languages>().0;
        languages(s, call)
    }
}
