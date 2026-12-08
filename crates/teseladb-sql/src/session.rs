//! The sessions of the native SQL (025 FR-041, FR-077, data-model.md §2).
//!
//! A session holds its variables, its prepared statements and its open cursors. Every entry shares the same kind of
//! session: on the drivers' port it hangs from the logical session (`lsid`), on the BI protocol and Flight SQL from the
//! connection, on HTTP from the cursor ([`SessionKey`]). The session answers what needs no execution (`SET`, `SHOW`
//! of a variable, the statements of a transaction and those that clean it) and gives the node the plan of the rest.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_bson::Value;
use teseladb_columns::array::{RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlparse::ast::{
    DiscardObject, Expr, Ident, Query, Reset, Select, SelectItem, Set, SetExpr, Statement,
    TableFactor, TransactionMode,
};
use teseladb_sqlplan::common::{Result as PlanResult, SqlError};
use teseladb_sqlplan::expr::planner::ContextProvider;
use teseladb_sqlplan::expr::{LogicalPlan, ShowKind, Statement as PlanStatement};
use teseladb_sqlplan::sql::planner::{ParserOptions, SqlToRel};
use teseladb_sqlplan::sql::scope::StatementKind;

use crate::catalog::{SessionCatalog, StatementCatalog};
use crate::cursor::Cursor;
use crate::statement::{Analysed, Prepared, scalars_of};
use crate::vars::{Vars, canonical_name};

/// What a statement gives.
#[derive(Debug)]
pub enum Answer {
    /// The plan the node runs: a query, its `EXPLAIN`, `SHOW TABLES`, `SHOW COLUMNS` or `SHOW FUNCTIONS`.
    Plan(LogicalPlan),
    /// Rows the session answers itself: `SHOW` of variables, with a `name` and a `value` column.
    Rows(RecordBatch),
    /// A `SET` done.
    Set,
    /// A statement accepted without an effect: those of a transaction.
    Accepted(StatementKind),
    /// `DISCARD`, `DEALLOCATE` or `RESET` done.
    Cleaned,
}

/// A session of the native SQL.
#[derive(Debug)]
pub struct Session {
    vars: Vars,
    prepared: BTreeMap<String, Rc<Prepared>>,
    cursors: BTreeMap<i64, Cursor>,
    analyses: u64,
}

impl Session {
    /// A session with its variables at their start values.
    pub fn new(vars: Vars) -> Self {
        Self { vars, prepared: BTreeMap::new(), cursors: BTreeMap::new(), analyses: 0 }
    }

    /// Its variables.
    pub fn vars(&self) -> &Vars {
        &self.vars
    }

    /// Its variables, to change.
    pub fn vars_mut(&mut self) -> &mut Vars {
        &mut self.vars
    }

    /// The statements of `sql`, analysed in their order.
    pub fn analyse(&mut self, sql: &str) -> PlanResult<Vec<Analysed>> {
        self.analyses += 1;
        Analysed::parse_all(sql)
    }

    /// How many texts the session has analysed.
    pub fn analyses(&self) -> u64 {
        self.analyses
    }

    /// Runs `statement` with its parameters over the tables of `catalog`.
    pub fn run(
        &mut self,
        statement: &Analysed,
        catalog: &StatementCatalog,
        params: &[Value],
    ) -> PlanResult<Answer> {
        match statement.kind() {
            StatementKind::Transaction => Ok(Answer::Accepted(StatementKind::Transaction)),
            StatementKind::Cleanup => self.clean(statement.statement()),
            StatementKind::Query
            | StatementKind::Explain
            | StatementKind::Show
            | StatementKind::Set => {
                if let Some(modes) = transaction_modes(statement.statement()) {
                    return Ok(self.set_transaction(modes));
                }
                let plan = plan_of(statement, catalog, Some(self.vars.time_zone()))?;
                self.answer(plan, params)
            }
        }
    }

    /// `SET [SESSION CHARACTERISTICS AS] TRANSACTION ...`: the node has one isolation, so the level is kept as the
    /// session's variable `transaction_isolation` (shown by `SHOW TRANSACTION ISOLATION LEVEL`) without an effect,
    /// as for any other variable the connectors set (contracts/bi-wire.md).
    fn set_transaction(&mut self, modes: &[TransactionMode]) -> Answer {
        for mode in modes {
            if let TransactionMode::IsolationLevel(level) = mode {
                // Any name the protocol's tools give is a valid level: keeping it cannot fail.
                let _ =
                    self.vars.set(TRANSACTION_ISOLATION, &level.to_string().to_ascii_lowercase());
            }
        }
        Answer::Set
    }

    /// Prepares `sql` under `name`: analysed and planned once, run later by [`Session::execute`].
    pub fn prepare(
        &mut self,
        name: &str,
        sql: &str,
        catalog: &StatementCatalog,
    ) -> PlanResult<&Prepared> {
        let mut statements = self.analyse(sql)?;
        if statements.len() != 1 {
            return Err(SqlError::Plan(format!(
                "a prepared statement has one statement, not {}",
                statements.len()
            )));
        }
        let analysed = statements.remove(0);
        let plan = match analysed.kind() {
            StatementKind::Query | StatementKind::Explain | StatementKind::Show => {
                Some(plan_of(&analysed, catalog, Some(self.vars.time_zone()))?)
            }
            StatementKind::Set | StatementKind::Transaction | StatementKind::Cleanup => None,
        };
        self.prepared.insert(name.to_owned(), Rc::new(Prepared::new(analysed, plan)));
        Ok(self.prepared[name].as_ref())
    }

    /// The prepared statement `name`.
    pub fn prepared(&self, name: &str) -> Option<&Prepared> {
        self.prepared.get(name).map(Rc::as_ref)
    }

    /// Runs the prepared statement `name` with `params`, without analysing or planning it again.
    pub fn execute(&mut self, name: &str, params: &[Value]) -> PlanResult<Answer> {
        let prepared = self.prepared.get(name).cloned().ok_or_else(|| {
            SqlError::Plan(format!("prepared statement \"{name}\" does not exist"))
        })?;
        match prepared.plan() {
            Some(plan) => self.answer(plan.clone(), params),
            None => {
                let analysed = prepared.analysed();
                match analysed.kind() {
                    StatementKind::Cleanup => self.clean(analysed.statement()),
                    StatementKind::Set => match transaction_modes(analysed.statement()) {
                        Some(modes) => Ok(self.set_transaction(modes)),
                        None => {
                            // A SET plans without tables: planning it is reading its name and its value.
                            let plan = plan_of(analysed, &StatementCatalog::new(""), None)?;
                            self.answer(plan, params)
                        }
                    },
                    kind => Ok(Answer::Accepted(kind)),
                }
            }
        }
    }

    /// Closes the prepared statement `name`; whether it was there.
    pub fn close_prepared(&mut self, name: &str) -> bool {
        self.prepared.remove(name).is_some()
    }

    /// Keeps an open cursor.
    pub fn open_cursor(&mut self, cursor: Cursor) {
        self.cursors.insert(cursor.id(), cursor);
    }

    /// The open cursor `id`.
    pub fn cursor_mut(&mut self, id: i64) -> Option<&mut Cursor> {
        self.cursors.get_mut(&id)
    }

    /// The next `rows` rows of cursor `id` and whether it is done; a done cursor is closed. `None` when it is not
    /// open.
    pub fn get_more(&mut self, id: i64, rows: usize) -> Option<(Vec<RecordBatch>, bool)> {
        let cursor = self.cursors.get_mut(&id)?;
        let batches = cursor.next_rows(rows);
        let done = cursor.is_exhausted();
        if done {
            self.cursors.remove(&id);
        }
        Some((batches, done))
    }

    /// Closes cursor `id`; whether it was open.
    pub fn kill_cursor(&mut self, id: i64) -> bool {
        self.cursors.remove(&id).is_some()
    }

    /// Closes every prepared statement and cursor and takes the variables back to their start values.
    pub fn discard_all(&mut self) {
        self.prepared.clear();
        self.cursors.clear();
        self.vars.reset_all();
    }

    fn answer(&mut self, plan: LogicalPlan, params: &[Value]) -> PlanResult<Answer> {
        match plan {
            LogicalPlan::Statement(PlanStatement::SetVariable(set)) => {
                self.vars.set(&set.variable, &set.value).map_err(SqlError::from)?;
                Ok(Answer::Set)
            }
            LogicalPlan::Show(show) => match show.kind {
                ShowKind::Variables { name, .. } => self.show(name.as_deref()).map(Answer::Rows),
                kind => Ok(Answer::Plan(LogicalPlan::Show(teseladb_sqlplan::expr::Show {
                    kind,
                    output_schema: show.output_schema,
                }))),
            },
            plan if params.is_empty() => Ok(Answer::Plan(plan)),
            plan => Ok(Answer::Plan(plan.with_param_values(scalars_of(params)?)?)),
        }
    }

    /// The rows of `SHOW name`, or of `SHOW ALL` without a name. A variable asked by name is answered under that
    /// name, as the original answers it, whichever of its aliases names it; `SHOW ALL` gives the names the session
    /// keeps.
    fn show(&self, name: Option<&str>) -> PlanResult<RecordBatch> {
        let rows: Vec<(String, String)> = match name {
            None => {
                self.vars.all().into_iter().map(|(n, v)| (n.to_owned(), v.to_owned())).collect()
            }
            // `SHOW TRANSACTION ISOLATION LEVEL` (planned as `transaction.isolation.level`).
            Some(name) if TRANSACTION_ISOLATION_NAMES.contains(&canonical_name(name).as_str()) => {
                let level = self.vars.get(TRANSACTION_ISOLATION).unwrap_or(DEFAULT_ISOLATION);
                vec![(TRANSACTION_ISOLATION.to_owned(), level.to_owned())]
            }
            Some(name) => {
                let value = self.vars.get(name).ok_or_else(|| {
                    SqlError::Plan(format!("unrecognized configuration parameter \"{name}\""))
                })?;
                vec![(name.to_owned(), value.to_owned())]
            }
        };
        let schema = Rc::new(Schema::new(vec![
            Field::new("name", DataType::Utf8, false),
            Field::new("value", DataType::Utf8, true),
        ]));
        let names = StringArray::from_iter_values(rows.iter().map(|(n, _)| n.as_str()));
        let values = StringArray::from_iter_values(rows.iter().map(|(_, v)| v.as_str()));
        // Two columns of as many rows, neither with a NULL: the batch is made.
        Ok(RecordBatch::try_new(schema, vec![Rc::new(names), Rc::new(values)])?)
    }

    /// `DISCARD`, `DEALLOCATE` or `RESET`.
    fn clean(&mut self, statement: &Statement) -> PlanResult<Answer> {
        match statement {
            Statement::Discard { object_type: DiscardObject::ALL } => self.discard_all(),
            Statement::Discard { object_type: DiscardObject::PLANS } => self.prepared.clear(),
            Statement::Deallocate { name, .. }
                if name.quote_style.is_none() && name.value.eq_ignore_ascii_case("all") =>
            {
                self.prepared.clear();
            }
            Statement::Deallocate { name, .. } => {
                if !self.close_prepared(&name.value) {
                    return Err(SqlError::Plan(format!(
                        "prepared statement \"{}\" does not exist",
                        name.value
                    )));
                }
            }
            Statement::Reset(reset) => match &reset.reset {
                Reset::ALL => self.vars.reset_all(),
                Reset::ConfigurationParameter(name) => self.vars.reset(&name.to_string()),
                Reset::SessionAuthorization => {}
            },
            _ => {}
        }
        Ok(Answer::Cleaned)
    }
}

/// The variable that keeps the isolation level a tool set.
const TRANSACTION_ISOLATION: &str = "transaction_isolation";

/// The names `SHOW` gives the isolation level under.
const TRANSACTION_ISOLATION_NAMES: [&str; 2] =
    [TRANSACTION_ISOLATION, "transaction.isolation.level"];

/// The level a session shows until a tool sets one: the protocol's default.
const DEFAULT_ISOLATION: &str = "read committed";

/// The modes of `statement` when it is `SET [SESSION CHARACTERISTICS AS] TRANSACTION ...`.
fn transaction_modes(statement: &Statement) -> Option<&[TransactionMode]> {
    match statement {
        Statement::Set(Set::SetTransaction { modes, .. }) => Some(modes.as_slice()),
        _ => None,
    }
}

/// The types the plan of `statement` over the tables of `catalog` infers for its parameters (`$1`, `$2`…), by number,
/// `None` where it cannot infer one (025 FR-076: what Flight SQL announces of a prepared statement); none for a
/// statement that is not planned (`SET`, a transaction, a cleanup).
///
/// # Errors
///
/// The planner's error.
pub fn parameter_types(
    statement: &Analysed,
    catalog: &StatementCatalog,
) -> PlanResult<Vec<Option<DataType>>> {
    match statement.kind() {
        StatementKind::Query | StatementKind::Explain | StatementKind::Show => {
            // The types of the parameters do not depend on the session's time zone.
            let plan = plan_of(statement, catalog, None)?;
            Ok(crate::statement::by_number(plan.get_parameter_types()?))
        }
        StatementKind::Set | StatementKind::Transaction | StatementKind::Cleanup => Ok(Vec::new()),
    }
}

/// The plan of a statement over the tables of `catalog`, in a session whose time zone is `time_zone` (`now()` is a
/// timestamp in it, FR-077; without one, the catalogue's options).
/// A name of the catalogue written without schema is first the session database's collection of that name, as
/// `catalog` resolves it, so the statement's rewrites take it as that collection's.
fn plan_of(
    statement: &Analysed,
    catalog: &StatementCatalog,
    time_zone: Option<&str>,
) -> PlanResult<LogicalPlan> {
    let session_catalog = SessionCatalog::new(catalog, time_zone)?;
    // A statement that reads only the protocol's catalogue folds its unquoted names to lower case, as the protocol
    // does: its tools write `TABLE_NAME AS ...` in a subquery and read it back as `result.table_name` (Metabase's
    // primary keys). A statement over collections keeps the case of its names (FR-018).
    let tables = statement.tables(catalog.database())?;
    let folds = !tables.is_empty() && tables.iter().all(|table| catalog.is_catalogue_table(table));
    let options = ParserOptions::from(&session_catalog.options().sql_parser)
        .with_enable_ident_normalization(folds);
    let statement =
        statement.statement_over(&|table| catalog.shadows_catalogue(table)).into_owned();
    let plan = SqlToRel::new_with_options(&session_catalog, options)
        .sql_statement_to_plan(unique_aliases(statement, folds))?;
    // A cast to text of a document or a list, which the cast kernel cannot do, is written as JSON text.
    crate::introspection::values::documents_as_text(plan)
}

/// `statement` with the names its outermost `SELECT` repeats, by alias or by the text of a column without one, made
/// unique as a result's columns are (`contracts/sql-command.md`): the second `n` is `n_2`, the third `n_3`. The
/// result is the statement's own, so two columns may share a name there as the contract says; the original refuses
/// `SELECT 1 AS n, 2 AS n` and `SELECT NULL, NULL`, because its projection and the schemas above it require unique
/// names, and a subquery or a view still does. A name compares as the planner of the statement normalizes it: with
/// `folds` (a statement over the catalogue alone) an unquoted name in lower case, so `n` and `N` repeat; otherwise as
/// written, so `n` and `N` are two names (FR-018).
///
/// The same names wherever the statement's result is shown: under `EXPLAIN` and `EXPLAIN ANALYZE` (the explained
/// statement), and through a `SELECT * FROM (statement) AS name` that only passes the rows on, which is how the BI
/// port's `Describe` and Flight SQL's schema of a statement read its columns without its rows
/// (`teseladb_server::sql::ports::describe_text`), so the names they declare are those of the rows.
fn unique_aliases(mut statement: Statement, folds: bool) -> Statement {
    rename_repeated(&mut statement, folds);
    statement
}

/// [`unique_aliases`] of `statement`, in place.
fn rename_repeated(statement: &mut Statement, folds: bool) {
    match statement {
        Statement::Query(query) => rename_in_query(query, folds),
        Statement::Explain { statement, .. } => rename_repeated(statement, folds),
        _ => {}
    }
}

/// The query whose rows `select` passes on as they are, when it is `SELECT * FROM (query) AS name` without a filter
/// or a join: its result's names are the query's.
fn passed_through(select: &mut Select) -> Option<&mut Query> {
    let [SelectItem::Wildcard(_)] = select.projection.as_slice() else { return None };
    if select.selection.is_some() || select.having.is_some() {
        return None;
    }
    let [from] = select.from.as_mut_slice() else { return None };
    if !from.joins.is_empty() {
        return None;
    }
    match &mut from.relation {
        TableFactor::Derived { subquery, .. } => Some(subquery),
        _ => None,
    }
}

/// [`unique_aliases`] of the result of `query`: of its `SELECT`, or of each `SELECT` of its set operation (`UNION`
/// and the others take their names from the first, and each branch's projection needs its own names unique, as
/// psql's `\d` lists publications with `SELECT pubname, NULL, NULL ... UNION ...`).
fn rename_in_query(query: &mut Query, folds: bool) {
    rename_in_body(query.body.as_mut(), folds);
}

/// [`unique_aliases`] of the result of `body`.
fn rename_in_body(body: &mut SetExpr, folds: bool) {
    match body {
        SetExpr::Select(select) => match passed_through(select) {
            Some(inner) => rename_in_query(inner, folds),
            None => rename_in_select(select, folds),
        },
        SetExpr::Query(query) => rename_in_query(query, folds),
        SetExpr::SetOperation { left, right, .. } => {
            rename_in_body(left, folds);
            rename_in_body(right, folds);
        }
        _ => {}
    }
}

/// The columns of `select` whose names repeat an earlier one's, named as the contract names a result's repeated
/// columns: the second `n` is `n_2`, the third `n_3` (the next free number when a column already has that name). A
/// column's name is its alias, or the text of its expression when it has none (`NULL`, `a`), compared as the
/// statement's planner normalizes a name ([`column_name`]). A column given by a wildcard keeps the planner's refusal.
fn rename_in_select(select: &mut Select, folds: bool) {
    let names: Vec<Option<String>> =
        select.projection.iter().map(|item| column_name(item, folds)).collect();
    let mut taken: Vec<String> = names.iter().flatten().cloned().collect();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for (item, name) in select.projection.iter_mut().zip(names) {
        let Some(name) = name else { continue };
        let n = seen.entry(name.clone()).or_insert(0);
        *n += 1;
        if *n == 1 {
            continue;
        }
        let renamed = (*n..)
            .map(|k| format!("{name}_{k}"))
            .find(|candidate| !taken.contains(candidate))
            .unwrap_or_default();
        taken.push(renamed.clone());
        let alias = Ident::with_quote('"', renamed);
        let renamed_item = match &*item {
            SelectItem::ExprWithAlias { expr, .. } | SelectItem::UnnamedExpr(expr) => {
                SelectItem::ExprWithAlias { expr: expr.clone(), alias }
            }
            other => other.clone(),
        };
        *item = renamed_item;
    }
}

/// The name the result gives `item`, as the statement's planner normalizes it: an unquoted name in lower case when it
/// `folds`, as written otherwise; `None` for a wildcard.
fn column_name(item: &SelectItem, folds: bool) -> Option<String> {
    let folded = |ident: &Ident| match ident.quote_style {
        None if folds => ident.value.to_lowercase(),
        _ => ident.value.clone(),
    };
    match item {
        SelectItem::ExprWithAlias { alias, .. } => Some(folded(alias)),
        SelectItem::UnnamedExpr(Expr::Identifier(ident)) => Some(folded(ident)),
        SelectItem::UnnamedExpr(expr) => Some(expr.to_string()),
        _ => None,
    }
}

/// What a session hangs from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionKey {
    /// A logical session of the drivers' port, by its `lsid`.
    Logical(Vec<u8>),
    /// A connection of the BI protocol or of Flight SQL.
    Connection(u64),
    /// A cursor of HTTP.
    Cursor(i64),
}

/// A session of a shard: there, or taken out by the statement it runs.
#[derive(Debug)]
enum Slot {
    /// Between two statements.
    Idle(Session),
    /// Taken out by a statement that runs ([`Sessions::take`]), with its variables as they were when it was taken.
    Running(Vars),
}

/// The sessions of a shard, whatever entry they come from.
///
/// A statement takes its session out while it runs ([`Sessions::take`]) and puts it back once it answered
/// ([`Sessions::put_back`]), so that whoever holds the sessions of the shard (a thread's own, in a cell) holds them
/// only for those two moments: a statement that gives the core back while it runs (it waits for Group 0 or for the
/// inference threads) leaves the other sessions of the shard free for the commands that run meanwhile.
#[derive(Debug, Default)]
pub struct Sessions {
    sessions: BTreeMap<SessionKey, Slot>,
}

impl Sessions {
    /// The session of `key`, started with `start` when it has none yet; `None` while a statement of it runs.
    pub fn get_or_start(
        &mut self,
        key: SessionKey,
        start: impl FnOnce() -> Vars,
    ) -> Option<&mut Session> {
        match self.sessions.entry(key).or_insert_with(|| Slot::Idle(Session::new(start()))) {
            Slot::Idle(session) => Some(session),
            Slot::Running(_) => None,
        }
    }

    /// The session of `key`, if it has one and no statement of it runs.
    pub fn get_mut(&mut self, key: &SessionKey) -> Option<&mut Session> {
        match self.sessions.get_mut(key)? {
            Slot::Idle(session) => Some(session),
            Slot::Running(_) => None,
        }
    }

    /// The variables of the session of `key`, if it has one: while a statement of it runs, as they were when the
    /// statement took it.
    pub fn vars(&self, key: &SessionKey) -> Option<&Vars> {
        match self.sessions.get(key)? {
            Slot::Idle(session) => Some(session.vars()),
            Slot::Running(vars) => Some(vars),
        }
    }

    /// The session of `key`, started with `start` when it has none yet, taken out for a statement to run it: its
    /// variables stay readable ([`Sessions::vars`]) and no other statement takes it until [`Sessions::put_back`].
    /// `None` while another statement of it runs.
    pub fn take(&mut self, key: SessionKey, start: impl FnOnce() -> Vars) -> Option<Session> {
        let slot = self.sessions.entry(key).or_insert_with(|| Slot::Idle(Session::new(start())));
        let Slot::Idle(session) = slot else { return None };
        let vars = session.vars().clone();
        match std::mem::replace(slot, Slot::Running(vars)) {
            Slot::Idle(session) => Some(session),
            Slot::Running(_) => None,
        }
    }

    /// Puts back the session of `key` a statement took ([`Sessions::take`]) once the statement answered. A session
    /// ended while the statement ran ([`Sessions::end`]) stays ended.
    pub fn put_back(&mut self, key: SessionKey, session: Session) {
        if let Some(slot) = self.sessions.get_mut(&key) {
            *slot = Slot::Idle(session);
        }
    }

    /// Ends the session of `key`, with its cursors and prepared statements; whether it had one.
    pub fn end(&mut self, key: &SessionKey) -> bool {
        self.sessions.remove(key).is_some()
    }

    /// How many sessions are open.
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// Whether no session is open.
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}
