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

use super::ports::{
    self, Column, Cursor, Failure, NO_DATABASE, Started, bi_type, bi_value, bson_param,
    describe_text, is_query, parameter_count, row_values,
};
use crate::rest_executor::NodeExecutor;

/// The settings of a start that are the protocol's own, not variables of the session.
const NOT_VARIABLES: [&str; 4] = ["user", "database", "options", "replication"];

/// The error of a failed command, with the SQLSTATE of the contract.
fn sql_error(f: &Failure) -> SqlError {
    SqlError::error(f.sqlstate(), f.message.clone())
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
    /// The client's address (its IP, without the port), which the limit of failed password attempts follows.
    address: String,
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
        BiEngine { exec, lsid, cancel, settings_given: false, pending: None, asked: None, address }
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
        let command = ports::command(text, params, None, Some(self.lsid));
        let mut exec = self.exec.borrow_mut();
        ports::start(&mut *exec, Self::database(session), command)
    }

    /// Gives the session the settings of the start once (`application_name`, `DateStyle`…): a variable the node
    /// does not use is kept without effect (FR-077), and one it does not take is left out.
    fn give_settings(&mut self, session: &SessionInfo) {
        if self.settings_given {
            return;
        }
        self.settings_given = true;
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

/// The columns the port announces for a statement's answer, and how many of the command's leading columns its rows
/// leave out: `SHOW <variable>` gives its value alone, under the variable's name.
fn announced(sql: &str, columns: &[Column]) -> (Vec<BiColumn>, usize) {
    match shown_variable(sql) {
        Some(name) if is_name_and_value(columns) => {
            (vec![BiColumn { name, ty: ColumnType::Utf8 }], 1)
        }
        _ => (bi_columns(columns), 0),
    }
}

impl Engine for BiEngine {
    fn credentials(&mut self, user: &str, auth_source: &str) -> Option<Credentials> {
        self.asked = Some((user.to_owned(), auth_source.to_owned()));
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
        self.exec.borrow_mut().scram_credentials(user, auth_source)
    }

    fn describe(
        &mut self,
        session: &SessionInfo,
        sql: &str,
        param_types: &[u32],
    ) -> Result<Description, SqlError> {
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
            // A query the wrapping does not take (two columns of one name): run as it is below.
        }
        if count > 0 {
            // Without its parameters it cannot run: its rows are described when it runs.
            return Ok(Description { param_types, columns: None });
        }
        let started = self.run(session, sql, Vec::new()).map_err(|f| sql_error(&f))?;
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
        let started = ran.map_err(|f| sql_error(&f))?;
        if started.columns.is_empty() && !started.cursor.is_open() {
            return Ok(Outcome::Command(first_word(sql)));
        }
        let types: Vec<ColumnType> =
            started.columns.iter().map(|c| bi_type(&c.data_type())).collect();
        let (columns, skip) = announced(sql, &started.columns);
        let rows = CursorRows {
            exec: self.exec.clone(),
            cursor: started.cursor,
            columns: started.columns,
            types,
            skip,
            cancel: self.cancel.clone(),
        };
        Ok(Outcome::Rows { columns, rows: Box::new(rows) })
    }

    fn context(&self, _session: &SessionInfo) -> Context {
        // The text of an instant is written in UTC: the session's time zone changes what the statement computes, and
        // the `TimeZone` announced at the start is UTC.
        Context::default()
    }
}

/// The rows of a statement, read from its cursor as the client takes them.
struct CursorRows {
    exec: Rc<RefCell<NodeExecutor>>,
    cursor: Cursor,
    columns: Vec<Column>,
    types: Vec<ColumnType>,
    /// The leading columns the port leaves out ([`announced`]).
    skip: usize,
    cancel: Arc<AtomicBool>,
}

impl Rows for CursorRows {
    fn next_row(&mut self) -> Option<Result<Vec<BiValue>, SqlError>> {
        let mut exec = self.exec.borrow_mut();
        if self.cancel.swap(false, Ordering::Relaxed) {
            self.cursor.close(&mut *exec);
            return Some(Err(SqlError::error(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request",
            )));
        }
        let executor: &mut dyn Executor = &mut *exec;
        match self.cursor.next_row(executor)? {
            Err(f) => Some(Err(sql_error(&f))),
            Ok(row) => {
                let values = row_values(&row, &self.columns)
                    .into_iter()
                    .zip(&self.types)
                    .skip(self.skip)
                    .map(|(v, ty)| bi_value(v, ty))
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
