//! The node as the BI protocol sees it (025 FR-069 to FR-072, FR-077): the [`Engine`] of a connection of the port of
//! the BI tools. Its statements run as the `sql` command with the connection's user and its logical session
//! ([`super::ports`]), so `SET` and `SHOW` keep their variables for the connection; its rows come from the command's
//! cursor, batch by batch, as the client takes them; a cancellation from another connection ends them with `57014`.
//!
//! A statement described before it runs (`Parse`, `Describe`) is a query run with a limit of zero rows, which plans
//! it without reading a table; anything else (`SHOW`, `EXPLAIN`) runs, and its rows wait for its `Execute`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use teseladb_auth::audit_param::Transport;
use teseladb_auth::scram::Credentials;
use teseladb_bson::Value;
use teseladb_rest::api::Executor;
use teseladb_sqlwire::connection::check_parameters;
use teseladb_sqlwire::engine::{
    Column as BiColumn, Description, Engine, Outcome, Rows, SessionInfo,
};
use teseladb_sqlwire::errors::{SqlError, sqlstate};
use teseladb_sqlwire::types::{ColumnType, Context, Value as BiValue, oid};
use teseladb_wire::ops::{Interrupt, with_connection_interrupt};

use super::ports::{
    self, Column, Cursor, Failure, NO_DATABASE, Started, bi_type, bi_value_of, bson_param,
    describe_text, is_query, parameter_count, row_values,
};
use crate::rest_executor::NodeExecutor;
use teseladb_columns::datatypes::DataType;

/// The settings of a start that are the protocol's own, not variables of the session.
const NOT_VARIABLES: [&str; 4] = ["user", "database", "options", "replication"];

/// The error of a failed command, with the SQLSTATE of the contract.
fn sql_error(f: &Failure) -> SqlError {
    SqlError::error(f.sqlstate(), f.message.clone())
}

/// Where in `sql` the error of `message` is, as the protocol's `P` field counts it (characters from 1), when the
/// message gives its place: the parser ends its messages with ` at Line: <l>, Column: <c>`, both from 1.
fn position_of(message: &str, sql: &str) -> Option<u32> {
    let at = message.rfind("Line: ")?;
    let (line, column) = message[at + "Line: ".len()..].split_once(", Column: ")?;
    let line: usize = line.trim().parse().ok()?;
    let digits: String = column.chars().take_while(char::is_ascii_digit).collect();
    let column: usize = digits.parse().ok()?;
    if line == 0 || column == 0 {
        return None;
    }
    let before: usize = sql.split('\n').take(line - 1).map(|l| l.chars().count() + 1).sum();
    // The place is in the text: its line exists and the column is in it or just past its end.
    let in_text = sql.split('\n').nth(line - 1).is_some_and(|l| column <= l.chars().count() + 1);
    in_text.then(|| u32::try_from(before + column).ok()).flatten()
}

/// The error of a failed command of statement `sql`, with its place in the text when it has one.
fn sql_error_in(f: &Failure, sql: &str) -> SqlError {
    let error = sql_error(f);
    match position_of(&f.message, sql) {
        Some(position) => error.at(position),
        None => error,
    }
}

/// The protocol's messages of a statement cut by its client and by its time.
const CANCELLED_BY_USER: &str = "canceling statement due to user request";
const CANCELLED_BY_TIMEOUT: &str = "canceling statement due to statement timeout";

/// The error of a failed command of a statement that `cancel` may have cut: a cut one (`57014`) says, as the
/// protocol does, whether its client cancelled it or its `statement_timeout` ended; the flag is lowered.
fn statement_error(f: &Failure, cancel: &AtomicBool, sql: &str) -> SqlError {
    if f.sqlstate() != sqlstate::QUERY_CANCELED {
        return sql_error_in(f, sql);
    }
    let by_user = cancel.swap(false, Ordering::Relaxed);
    let message = if by_user { CANCELLED_BY_USER } else { CANCELLED_BY_TIMEOUT };
    SqlError::error(sqlstate::QUERY_CANCELED, message)
}

/// The engine of one connection.
pub struct BiEngine {
    exec: Rc<RefCell<NodeExecutor>>,
    /// The logical session of the connection, whose variables its statements share (FR-077).
    lsid: [u8; 16],
    /// Set by a cancellation from another connection (FR-025).
    cancel: Arc<AtomicBool>,
    /// The settings of the start were given to the session.
    settings_given: bool,
    /// A statement that ran to be described, kept for its `Execute`: its text and what it gave.
    pending: Option<(String, Started)>,
    /// The user and authentication database the last start asked credentials for: what a failed authentication
    /// records.
    asked: Option<(String, String)>,
    /// Whether the user of [`BiEngine::asked`] exists with SCRAM-SHA-256 credentials: only such a user's failures
    /// count for it in the limit of failed password attempts, so that made-up names take no room there.
    asked_exists: bool,
    /// The client's address (its IP, without the port), which the limit of failed password attempts follows.
    address: String,
    /// The session's `statement_timeout`, sent as the `maxTimeMS` of each statement; `None` without one. Read again
    /// after each statement that may change it (`SET`, `RESET`, `DISCARD`) and after the start's settings.
    timeout_ms: Option<u64>,
    /// The value the client was last told of each parameter the protocol reports, by its protocol name.
    reported: Vec<(String, String)>,
    /// The reported parameters that changed since, for the connection's next `ParameterStatus`.
    changed: Vec<(String, String)>,
}

/// The parameters the protocol reports to the client when they change, by their protocol names, with the session's
/// variable of each; `server_version` and the encodings do not change.
const REPORTED: [(&str, &str); 6] = [
    ("application_name", "application_name"),
    ("TimeZone", "timezone"),
    ("DateStyle", "datestyle"),
    ("IntervalStyle", "intervalstyle"),
    ("standard_conforming_strings", "standard_conforming_strings"),
    ("integer_datetimes", "integer_datetimes"),
];

/// What the start of `session` announced of the reported parameters (`StartupParams::parameter_status`), or their
/// defaults for those it does not announce.
fn announced_values(session: &SessionInfo) -> Vec<(String, String)> {
    let application_name = session
        .settings
        .iter()
        .find(|(n, _)| n == "application_name")
        .map_or_else(String::new, |(_, v)| v.clone());
    [
        ("application_name", application_name.as_str()),
        ("TimeZone", teseladb_sql::vars::DEFAULT_TIME_ZONE),
        ("DateStyle", "ISO, YMD"),
        ("IntervalStyle", teseladb_names::SQL_WIRE_INTERVAL_STYLE),
        ("standard_conforming_strings", "on"),
        ("integer_datetimes", "on"),
    ]
    .into_iter()
    .map(|(n, v)| (n.to_owned(), v.to_owned()))
    .collect()
}

impl BiEngine {
    /// The engine of a connection from `address` that runs its commands with `exec`, in logical session `lsid`, cut
    /// by `cancel`.
    #[must_use]
    pub fn new(
        exec: Rc<RefCell<NodeExecutor>>,
        lsid: [u8; 16],
        cancel: Arc<AtomicBool>,
        address: String,
    ) -> BiEngine {
        BiEngine {
            exec,
            lsid,
            cancel,
            settings_given: false,
            pending: None,
            asked: None,
            asked_exists: false,
            address,
            timeout_ms: None,
            reported: Vec::new(),
            changed: Vec::new(),
        }
    }

    /// The client's address, as the limit of failed password attempts follows it.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The executor of the connection.
    #[must_use]
    pub fn executor(&self) -> &Rc<RefCell<NodeExecutor>> {
        &self.exec
    }

    /// The user and authentication database the start asked for, if it did.
    #[must_use]
    pub fn asked(&self) -> Option<&(String, String)> {
        self.asked.as_ref()
    }

    /// Whether the user the start asked for exists with SCRAM-SHA-256 credentials.
    #[must_use]
    pub fn asked_exists(&self) -> bool {
        self.asked_exists
    }

    fn database(session: &SessionInfo) -> &str {
        session.database.as_deref().unwrap_or(NO_DATABASE)
    }

    /// Runs `text` with `params` as the `sql` command.
    fn run(
        &mut self,
        session: &SessionInfo,
        text: &str,
        params: Vec<Value>,
    ) -> Result<Started, Failure> {
        self.run_with_batch(session, text, params, None)
    }

    /// Runs `text` with `params` as the `sql` command, its first batch of `first_batch` rows when given.
    fn run_with_batch(
        &mut self,
        session: &SessionInfo,
        text: &str,
        params: Vec<Value>,
        first_batch: Option<i64>,
    ) -> Result<Started, Failure> {
        let mut command = ports::command(text, params, first_batch, Some(self.lsid));
        if let Some(ms) = self.timeout_ms {
            command.push("maxTimeMS", i64::try_from(ms).unwrap_or(i64::MAX));
        }
        let mut exec = self.exec.borrow_mut();
        // The connection's cancellation reaches the statement's operation, and so the statement between two of its
        // steps, before its first rows too (FR-025).
        let flag = Interrupt(self.cancel.clone());
        with_connection_interrupt(&flag, || {
            ports::start(&mut *exec, Self::database(session), command)
        })
    }

    /// The value of the session's variable `name` (`SHOW`), or `None` when it has none.
    fn show_value(&mut self, session: &SessionInfo, name: &str) -> Option<String> {
        let mut started = self.run(session, &format!("SHOW {name}"), Vec::new()).ok()?;
        let mut exec = self.exec.borrow_mut();
        let executor: &mut dyn Executor = &mut *exec;
        let value = match started.cursor.next_row(executor) {
            Some(Ok(row)) => match row.get("value") {
                Some(Value::String(text)) => Some(text.clone()),
                _ => None,
            },
            _ => None,
        };
        started.cursor.close(executor);
        value
    }

    /// Reads again what `SET`, `RESET` or `DISCARD` may have changed: the session's `statement_timeout`, and the
    /// parameters the protocol reports, whose changes go to the client as `ParameterStatus`.
    fn read_variables(&mut self, session: &SessionInfo) {
        let timeout = self.show_value(session, "statement_timeout");
        self.timeout_ms =
            timeout.and_then(|t| teseladb_sql::vars::parse_duration_ms(&t)).filter(|ms| *ms > 0);
        if self.reported.is_empty() {
            self.reported = announced_values(session);
        }
        for (name, variable) in REPORTED {
            let Some(value) = self.show_value(session, variable) else { continue };
            let known = self.reported.iter_mut().find(|(n, _)| n.as_str() == name);
            match known {
                Some((_, old)) if *old == value => {}
                Some((_, old)) => {
                    old.clone_from(&value);
                    self.changed.push((name.to_owned(), value));
                }
                None => {
                    self.reported.push((name.to_owned(), value.clone()));
                    self.changed.push((name.to_owned(), value));
                }
            }
        }
    }

    /// Gives the session the settings of the start once (`application_name`, `DateStyle`, `statement_timeout`…): a
    /// variable the node does not use is kept without effect (FR-077), and one it does not take is left out.
    fn give_settings(&mut self, session: &SessionInfo) {
        if self.settings_given {
            return;
        }
        self.settings_given = true;
        self.give_start_settings(session);
        self.read_variables(session);
    }

    /// `SET`s each setting of the start.
    fn give_start_settings(&mut self, session: &SessionInfo) {
        for (name, value) in &session.settings {
            let plain = !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
            if !plain || NOT_VARIABLES.contains(&name.as_str()) {
                continue;
            }
            let text = format!("SET {name} = '{}'", value.replace('\'', "''"));
            if let Ok(mut started) = self.run(session, &text, Vec::new()) {
                started.cursor.close(&mut *self.exec.borrow_mut());
            }
        }
    }

    /// Kills the cursor of the statement kept for its `Execute`, if any.
    fn drop_pending(&mut self) {
        if let Some((_, mut started)) = self.pending.take()
            && let Ok(mut exec) = self.exec.try_borrow_mut()
        {
            started.cursor.close(&mut *exec);
        }
    }
}

impl Drop for BiEngine {
    fn drop(&mut self) {
        self.drop_pending();
    }
}

/// The columns of a command's answer as the protocol announces them.
fn bi_columns(columns: &[Column]) -> Vec<BiColumn> {
    columns.iter().map(|c| BiColumn { name: c.name.clone(), ty: bi_type(&c.data_type()) }).collect()
}

/// The first word of a statement, upper case: the tag of a statement without rows (`SET`, `RESET`).
fn first_word(text: &str) -> String {
    text.split_whitespace().next().unwrap_or_default().to_ascii_uppercase()
}

/// What a statement does to the session's variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VariablesChange {
    /// Nothing.
    None,
    /// It may change some (`SET`, `RESET x`, `DISCARD PLANS`).
    Some,
    /// It takes all of them back to their start (`RESET ALL`, `DISCARD ALL`).
    All,
}

/// What statement `text` does to the session's variables, by its first words.
fn variables_change(text: &str) -> VariablesChange {
    let mut words = text.split_whitespace().map(str::to_ascii_lowercase);
    let first = words.next().unwrap_or_default();
    let second = words.next().unwrap_or_default();
    let second = second.trim_end_matches(';');
    match first.as_str() {
        "reset" | "discard" if second == "all" => VariablesChange::All,
        "set" | "reset" | "discard" => VariablesChange::Some,
        _ => VariablesChange::None,
    }
}

/// The words after `SHOW` that list something rather than name one variable.
const SHOW_LISTS: [&str; 5] = ["all", "tables", "columns", "functions", "create"];

/// The name of the column of `SHOW <variable>` as the protocol answers it, or `None` for any other statement: one
/// column named by the variable, holding its value, which the connectors read as the first column (the drivers'
/// `getTransactionIsolation`, the toolkits' `scalar()`). The session answers a `name` and a `value` column; the
/// port gives the value alone.
fn shown_variable(text: &str) -> Option<String> {
    let mut words = ports::trimmed(text).split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("show") {
        return None;
    }
    let rest: Vec<String> = words.map(str::to_ascii_lowercase).collect();
    let first = rest.first()?;
    if SHOW_LISTS.contains(&first.as_str()) {
        return None;
    }
    Some(match rest.join(" ").as_str() {
        "transaction isolation level" => "transaction_isolation".to_owned(),
        "time zone" => "timezone".to_owned(),
        name => name.trim_matches('"').to_owned(),
    })
}

/// Whether a command's columns are those of the session's `SHOW` of a variable: `name` then `value`.
fn is_name_and_value(columns: &[Column]) -> bool {
    matches!(columns, [n, v] if n.name == "name" && v.name == "value")
}

/// Whether statement `text` is `SHOW ALL`.
fn is_show_all(text: &str) -> bool {
    let mut words = ports::trimmed(text).split_whitespace();
    matches!((words.next(), words.next(), words.next()), (Some(s), Some(a), None)
        if s.eq_ignore_ascii_case("show") && a.eq_ignore_ascii_case("all"))
}

/// The columns the port announces for a statement's answer, how many of the command's leading columns its rows leave
/// out, and how many empty text columns they gain at their end: `SHOW <variable>` gives its value alone, under the
/// variable's name; `SHOW ALL` gives the protocol's `name`, `setting` and `description` (empty: the node keeps none).
fn announced(sql: &str, columns: &[Column]) -> (Vec<BiColumn>, usize, usize) {
    let text = |name: &str| BiColumn { name: name.to_owned(), ty: ColumnType::Utf8 };
    if is_name_and_value(columns) && is_show_all(sql) {
        return (vec![text("name"), text("setting"), text("description")], 0, 1);
    }
    match shown_variable(sql) {
        Some(name) if is_name_and_value(columns) => (vec![text(&name)], 1, 0),
        _ => (bi_columns(columns), 0, 0),
    }
}

impl Engine for BiEngine {
    fn credentials(&mut self, user: &str, auth_source: &str) -> Option<Credentials> {
        self.asked = Some((user.to_owned(), auth_source.to_owned()));
        let credentials = self.exec.borrow_mut().scram_credentials(user, auth_source);
        self.asked_exists = credentials.is_some();
        // An address or a user past its failed attempts gets the credentials of a user that does not exist: the
        // exchange goes on and fails with the same 28P01, right password or not, and tells nothing of the limit.
        let key = teseladb_auth::throttle::user_key(user, auth_source);
        let now = crate::clock::wall_ms();
        let refused = super::listener::with_failed_logins(&self.exec.borrow(), |f| {
            f.refuses(Some(&self.address), Some(&key), now)
        });
        if refused {
            return None;
        }
        credentials
    }

    fn describe(
        &mut self,
        session: &SessionInfo,
        sql: &str,
        param_types: &[u32],
    ) -> Result<Description, SqlError> {
        // A cancellation that came while nothing ran cuts nothing, the statements run to describe included.
        self.cancel.store(false, Ordering::Relaxed);
        self.give_settings(session);
        self.drop_pending();
        // The count is the highest `$n` of the client's text: checked before anything of its size is made.
        let count = parameter_count(sql);
        check_parameters(count)?;
        let param_types: Vec<u32> = (0..count)
            .map(|i| {
                param_types.get(i).copied().filter(|t| *t != oid::UNSPECIFIED).unwrap_or(oid::TEXT)
            })
            .collect();
        if ports::trimmed(sql).trim().is_empty() {
            return Ok(Description { param_types, columns: None });
        }
        if is_query(sql) {
            // NULL for each parameter: the plan of a limit of zero rows reads nothing whatever they are.
            let nulls = vec![Value::Null; count];
            if let Ok(mut started) = self.run(session, &describe_text(sql), nulls) {
                started.cursor.close(&mut *self.exec.borrow_mut());
                return Ok(Description {
                    param_types,
                    columns: Some(bi_columns(&started.columns)),
                });
            }
            // A query the wrapping does not take (two columns of one name, as a join of two tables with an `id`
            // each gives): with parameters, it is planned as it is with NULL for each and a first batch of no rows,
            // and closed. A `NoData` here would leave the client without the description of the rows its
            // `Execute` sends, which the drivers refuse.
            if count > 0 {
                let nulls = vec![Value::Null; count];
                if let Ok(mut started) = self.run_with_batch(session, sql, nulls, Some(0)) {
                    started.cursor.close(&mut *self.exec.borrow_mut());
                    let columns =
                        (!started.columns.is_empty()).then(|| bi_columns(&started.columns));
                    return Ok(Description { param_types, columns });
                }
            }
            // Without parameters it runs as it is below.
        }
        if count > 0 {
            // Without its parameters it cannot run: its rows are described when it runs.
            return Ok(Description { param_types, columns: None });
        }
        let started = self.run(session, sql, Vec::new()).map_err(|f| sql_error_in(&f, sql))?;
        let columns = (!started.columns.is_empty()).then(|| announced(sql, &started.columns).0);
        self.pending = Some((sql.to_owned(), started));
        Ok(Description { param_types, columns })
    }

    fn execute(
        &mut self,
        session: &SessionInfo,
        sql: &str,
        params: &[BiValue],
    ) -> Result<Outcome, SqlError> {
        // A cancellation that came while nothing ran cuts nothing.
        self.cancel.store(false, Ordering::Relaxed);
        self.give_settings(session);
        let kept = match self.pending.take() {
            Some((text, started)) if text == sql && params.is_empty() => Some(started),
            Some((_, mut started)) => {
                started.cursor.close(&mut *self.exec.borrow_mut());
                None
            }
            None => None,
        };
        let ran = match kept {
            Some(s) => Ok(s),
            None => {
                let params = params.iter().map(bson_param).collect();
                self.run(session, sql, params)
            }
        };
        // Each statement goes to the audit log with the port's transport (FR-078).
        let failed = ran.as_ref().err().map(Failure::sqlstate);
        self.exec.borrow_mut().audit_statement(
            Transport::Sql,
            Self::database(session),
            sql,
            failed,
        );
        let started = ran.map_err(|f| statement_error(&f, &self.cancel, sql))?;
        match variables_change(sql) {
            VariablesChange::None => {}
            // Back to the values of the start (contracts/bi-wire.md, "Limpieza"): those the start gave as `SET`.
            VariablesChange::All => {
                self.give_start_settings(session);
                self.read_variables(session);
            }
            VariablesChange::Some => self.read_variables(session),
        }
        if started.columns.is_empty() && !started.cursor.is_open() {
            return Ok(Outcome::Command(first_word(sql)));
        }
        let data_types: Vec<DataType> = started.columns.iter().map(Column::data_type).collect();
        let types: Vec<(DataType, ColumnType)> =
            data_types.into_iter().map(|d| (d.clone(), bi_type(&d))).collect();
        let (columns, skip, blank) = announced(sql, &started.columns);
        let rows = CursorRows {
            exec: self.exec.clone(),
            cursor: started.cursor,
            columns: started.columns,
            types,
            skip,
            blank,
            cancel: self.cancel.clone(),
            // The statement's `statement_timeout` holds its later batches too, from when it was asked to run.
            deadline_ms: self.timeout_ms.map(|t| crate::clock::wall_ms().saturating_add(t)),
        };
        Ok(Outcome::Rows { columns, rows: Box::new(rows) })
    }

    fn context(&self, _session: &SessionInfo) -> Context {
        // The text of an instant is written in UTC with its offset: the session's time zone (reported to the client
        // when it changes) changes what the statement computes, and any client reads the same instant.
        Context::default()
    }

    fn reported_changes(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.changed)
    }
}

/// The rows of a statement, read from its cursor as the client takes them.
struct CursorRows {
    exec: Rc<RefCell<NodeExecutor>>,
    cursor: Cursor,
    columns: Vec<Column>,
    /// The type of each column and the type it is announced as.
    types: Vec<(DataType, ColumnType)>,
    /// The leading columns the port leaves out ([`announced`]).
    skip: usize,
    /// The empty text columns its rows gain at their end ([`announced`]).
    blank: usize,
    cancel: Arc<AtomicBool>,
    /// When the statement's `statement_timeout` ends, in wall milliseconds; `None` without one.
    deadline_ms: Option<u64>,
}

impl Rows for CursorRows {
    fn next_row(&mut self) -> Option<Result<Vec<BiValue>, SqlError>> {
        let mut exec = self.exec.borrow_mut();
        if self.cancel.swap(false, Ordering::Relaxed) {
            self.cursor.close(&mut *exec);
            return Some(Err(SqlError::error(sqlstate::QUERY_CANCELED, CANCELLED_BY_USER)));
        }
        // Each `getMore` has what is left of the statement's time; none left cuts it here.
        if let Some(deadline) = self.deadline_ms {
            let left = deadline.saturating_sub(crate::clock::wall_ms());
            if left == 0 {
                self.cursor.close(&mut *exec);
                return Some(Err(SqlError::error(sqlstate::QUERY_CANCELED, CANCELLED_BY_TIMEOUT)));
            }
            self.cursor.set_max_time_ms(Some(left));
        }
        let executor: &mut dyn Executor = &mut *exec;
        let flag = Interrupt(self.cancel.clone());
        let next = with_connection_interrupt(&flag, || self.cursor.next_row(executor));
        match next? {
            // An error of a later batch has no place in the text.
            Err(f) => Some(Err(statement_error(&f, &self.cancel, ""))),
            Ok(row) => {
                let values = row_values(&row, &self.columns)
                    .into_iter()
                    .zip(&self.types)
                    .skip(self.skip)
                    .map(|(v, (data_type, ty))| bi_value_of(v, data_type, ty))
                    .chain(std::iter::repeat_n(BiValue::Utf8(String::new()), self.blank))
                    .collect();
                Some(Ok(values))
            }
        }
    }
}

impl Drop for CursorRows {
    fn drop(&mut self) {
        if let Ok(mut exec) = self.exec.try_borrow_mut() {
            self.cursor.close(&mut *exec);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_of_an_error_is_counted_in_characters_from_one_over_the_lines() {
        let message =
            "sql parser error: Expected: an expression, found: FROM at Line: 1, Column: 8";
        assert_eq!(position_of(message, "SELECT FROM t"), Some(8));
        let message = "Expected: end of statement, found: x at Line: 2, Column: 3";
        // `SELECT ñ` has 8 characters and its line end one more: the place is 9 + 3.
        assert_eq!(position_of(message, "SELECT ñ\nWHx"), Some(12));
        assert_eq!(position_of("table 'shop.x' not found", "SELECT * FROM x"), None);
        assert_eq!(position_of("at Line: 3, Column: 1", "SELECT 1"), None, "no such line");
        // Through the command's failure: the field `P` of the response.
        let failure = Failure {
            code: 9,
            message: "Expected: an expression, found: FROM at Line: 1, Column: 8".to_owned(),
            sql_state: None,
            labels: Vec::new(),
        };
        let error = sql_error_in(&failure, "SELECT FROM t");
        assert_eq!((error.code, error.position), ("42601", Some(8)));
    }

    #[test]
    fn show_all_gets_the_protocols_three_columns() {
        let col = |name: &str| Column { name: name.to_owned(), type_text: "Utf8".to_owned() };
        let shown = [col("name"), col("value")];
        let (columns, skip, blank) = announced("show all;", &shown);
        let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!((names, skip, blank), (vec!["name", "setting", "description"], 0, 1));
        let (columns, skip, blank) = announced("SHOW DateStyle", &shown);
        assert_eq!((columns.len(), skip, blank), (1, 1, 0));
        assert!(!is_show_all("SHOW ALL x"));
    }

    #[test]
    fn the_statements_that_change_variables_are_told_apart_from_the_rest() {
        assert_eq!(variables_change("SET statement_timeout = '5s'"), VariablesChange::Some);
        assert_eq!(variables_change("reset statement_timeout"), VariablesChange::Some);
        assert_eq!(variables_change("RESET ALL"), VariablesChange::All);
        assert_eq!(variables_change("discard all;"), VariablesChange::All);
        assert_eq!(variables_change("SELECT 1"), VariablesChange::None);
        assert_eq!(variables_change("SHOW statement_timeout"), VariablesChange::None);
    }

    #[test]
    fn show_of_one_variable_is_named_by_it_and_the_lists_are_not() {
        assert_eq!(shown_variable("SHOW DateStyle;").as_deref(), Some("datestyle"));
        assert_eq!(
            shown_variable("show transaction isolation level").as_deref(),
            Some("transaction_isolation")
        );
        assert_eq!(shown_variable("SHOW TIME ZONE").as_deref(), Some("timezone"));
        for list in
            ["SHOW ALL", "SHOW TABLES", "SHOW COLUMNS FROM orders", "SHOW FUNCTIONS", "SELECT 1"]
        {
            assert_eq!(shown_variable(list), None, "{list}");
        }
    }

    fn failure(code: i32, message: &str) -> Failure {
        Failure { code, message: message.to_owned(), sql_state: None, labels: Vec::new() }
    }

    #[test]
    fn a_statement_cut_by_its_client_says_so_and_lowers_the_flag() {
        let cancel = AtomicBool::new(true);
        let error = statement_error(&failure(50, "operation exceeded time limit"), &cancel, "x");
        assert_eq!(error.code, sqlstate::QUERY_CANCELED);
        assert_eq!(error.message, CANCELLED_BY_USER);
        assert!(!cancel.load(Ordering::Relaxed), "the flag is lowered for the next statement");
    }

    #[test]
    fn a_statement_cut_by_its_time_says_it_was_the_timeout() {
        let cancel = AtomicBool::new(false);
        let error = statement_error(&failure(50, "operation exceeded time limit"), &cancel, "x");
        assert_eq!(error.code, sqlstate::QUERY_CANCELED);
        assert_eq!(error.message, CANCELLED_BY_TIMEOUT);
    }

    #[test]
    fn an_error_that_is_not_a_cut_keeps_its_own_state_and_leaves_the_flag() {
        let cancel = AtomicBool::new(true);
        let error = statement_error(
            &failure(9, "Expected: an expression, found: FROM at Line: 1, Column: 8"),
            &cancel,
            "SELECT FROM t",
        );
        assert_eq!((error.code, error.position), (sqlstate::SYNTAX_ERROR, Some(8)));
        assert!(cancel.load(Ordering::Relaxed), "a cancellation still pending is not taken");
    }

    #[test]
    fn a_place_of_line_or_column_zero_or_past_the_line_is_no_place() {
        assert_eq!(position_of("at Line: 0, Column: 1", "SELECT 1"), None);
        assert_eq!(position_of("at Line: 1, Column: 0", "SELECT 1"), None);
        // Just past the end of the line is a place (an unexpected end); further is not.
        assert_eq!(position_of("at Line: 1, Column: 9", "SELECT 1"), Some(9));
        assert_eq!(position_of("at Line: 1, Column: 10", "SELECT 1"), None);
        assert_eq!(position_of("at Line: x, Column: 1", "SELECT 1"), None);
        assert_eq!(position_of("at Line: 1, Column: ", "SELECT 1"), None);
        assert_eq!(position_of("at Line: 1 Column: 2", "SELECT 1"), None);
    }

    #[test]
    fn the_last_place_of_a_message_is_the_one_taken() {
        let message = "near Line: 1, Column: 1: Expected x at Line: 1, Column: 3";
        assert_eq!(position_of(message, "SELECT"), Some(3));
    }

    #[test]
    fn the_tag_of_a_statement_is_its_first_word_upper_case() {
        assert_eq!(first_word("  set  x = 1"), "SET");
        assert_eq!(first_word("reset all"), "RESET");
        assert_eq!(first_word(""), "");
        assert_eq!(first_word("   "), "");
    }

    #[test]
    fn an_empty_statement_or_a_discard_of_plans_change_what_they_say() {
        assert_eq!(variables_change(""), VariablesChange::None);
        assert_eq!(variables_change("DISCARD PLANS"), VariablesChange::Some);
        assert_eq!(
            variables_change("SET ALL = 1"),
            VariablesChange::Some,
            "only RESET and DISCARD"
        );
    }

    #[test]
    fn a_show_without_a_name_or_of_a_quoted_name_is_read_as_it_is_written() {
        assert_eq!(shown_variable("SHOW"), None);
        assert_eq!(shown_variable("SHOW \"search_path\"").as_deref(), Some("search_path"));
        assert_eq!(shown_variable("show  all"), None);
    }

    #[test]
    fn the_columns_of_any_other_answer_are_announced_as_they_are() {
        let col = |name: &str| Column { name: name.to_owned(), type_text: "Utf8".to_owned() };
        let rows = [col("a"), col("b")];
        let (columns, skip, blank) = announced("SELECT a, b FROM t", &rows);
        let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!((names, skip, blank), (vec!["a", "b"], 0, 0));
        // A `SHOW` of a variable whose answer is not the session's `name` and `value` keeps its columns.
        let (columns, skip, blank) = announced("SHOW DateStyle", &rows);
        assert_eq!((columns.len(), skip, blank), (2, 0, 0));
        let shown = [col("name"), col("value")];
        assert!(is_name_and_value(&shown));
        assert!(!is_name_and_value(&[col("value"), col("name")]));
        assert!(!is_name_and_value(&shown[..1]));
    }
}
