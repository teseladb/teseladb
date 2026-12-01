//! The extended query of the BI protocol (025 FR-069, `contracts/bi-wire.md`, "Consultas"): prepared statements and
//! portals of the connection. `Execute` with a limit of rows suspends its portal and the next `Execute` goes on.
//! After an error the node drops every message until `Sync`, which answers `ReadyForQuery`.

use crate::connection::{
    Connection, MAX_PORTALS, MAX_STATEMENT_BYTES, MAX_STATEMENTS, Paused, Portal, PortalState,
    Sent, Statement, Then, check_columns, check_parameters,
};
use crate::engine::{Engine, Outcome};
use crate::errors::{SqlError, sqlstate};
use crate::messages::{Backend, Frontend, Target};
use crate::simple::{Kind, answer_itself, classify, is_blank, row_description, split};
use crate::types::{self, oid};

/// The result formats of a Bind for `columns` columns: none, one for all or one per column. Any other count would
/// leave columns in a format the client did not ask for, so the protocol refuses it.
fn check_result_formats(formats: &[i16], columns: usize) -> Result<(), SqlError> {
    if formats.len() > 1 && formats.len() != columns {
        return Err(SqlError::error(
            sqlstate::PROTOCOL_VIOLATION,
            format!(
                "bind message has {} result formats but query has {columns} columns",
                formats.len()
            ),
        ));
    }
    Ok(())
}

impl Connection {
    /// Takes one message of the extended query.
    pub(crate) fn extended(&mut self, message: Frontend, engine: &mut dyn Engine) {
        if let Frontend::Sync = message {
            self.skipping = false;
            // The unnamed portal lives until the end of its query.
            self.portals.remove("");
            let tx = self.tx;
            self.send(&Backend::ReadyForQuery(tx));
            return;
        }
        if self.skipping {
            return;
        }
        let done = match message {
            Frontend::Parse { name, query, param_types } => {
                self.parse(name, query, param_types, engine)
            }
            Frontend::Bind { portal, statement, param_formats, params, result_formats } => {
                self.bind(portal, &statement, &param_formats, &params, result_formats, engine)
            }
            Frontend::Describe { target, name } => self.describe(target, &name),
            Frontend::Execute { portal, max_rows } => self.execute(&portal, max_rows, engine),
            Frontend::Close { target, name } => {
                match target {
                    Target::Statement => self.statements.remove(&name).map(drop),
                    Target::Portal => self.portals.remove(&name).map(drop),
                };
                self.send(&Backend::CloseComplete);
                Ok(())
            }
            // The output is written as the messages run: there is nothing held back to flush.
            Frontend::Flush => Ok(()),
            Frontend::CopyData(_)
            | Frontend::CopyDone
            | Frontend::CopyFail(_)
            | Frontend::FunctionCall(_) => Err(SqlError::error(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "copies and function calls are not supported",
            )),
            Frontend::Query(_) | Frontend::Sync | Frontend::Terminate | Frontend::Password(_) => {
                Ok(())
            }
        };
        if let Err(e) = done {
            self.send(&e.response());
            self.skipping = true;
        }
    }

    fn parse(
        &mut self,
        name: String,
        query: String,
        param_types: Vec<u32>,
        engine: &mut dyn Engine,
    ) -> Result<(), SqlError> {
        let statements: Vec<&str> = split(&query).into_iter().filter(|s| !is_blank(s)).collect();
        if statements.len() > 1 {
            return Err(SqlError::error(
                sqlstate::SYNTAX_ERROR,
                "cannot insert multiple commands into a prepared statement",
            ));
        }
        if !name.is_empty() && self.statements.contains_key(&name) {
            return Err(SqlError::error(
                sqlstate::INVALID_STATEMENT_NAME,
                format!("prepared statement \"{name}\" already exists"),
            ));
        }
        // The unnamed statement takes the place of the one before; a named one adds to them.
        let held: usize =
            self.statements.iter().filter(|(n, _)| **n != name).map(|(_, s)| s.sql.len()).sum();
        let adds = !self.statements.contains_key(&name);
        if (adds && self.statements.len() >= MAX_STATEMENTS)
            || held.saturating_add(query.len()) > MAX_STATEMENT_BYTES
        {
            return Err(SqlError::error(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                format!(
                    "a connection keeps {MAX_STATEMENTS} prepared statements and {MAX_STATEMENT_BYTES} bytes of \
                     their text at most: close some first"
                ),
            ));
        }
        let (param_types, columns) = match classify(&query) {
            Kind::Run => {
                let session = self.session.as_ref().expect("a ready connection has its session");
                let description = engine.describe(session, &query, &param_types);
                self.report_changes(engine);
                let description = description?;
                check_parameters(description.param_types.len())?;
                if let Some(columns) = &description.columns {
                    check_columns(columns)?;
                }
                (description.param_types, description.columns)
            }
            Kind::Refused(what) => return Err(crate::simple::refused(&what)),
            _ => (param_types, None),
        };
        self.statements.insert(name, Statement { sql: query, param_types, columns });
        self.send(&Backend::ParseComplete);
        Ok(())
    }

    fn bind(
        &mut self,
        portal: String,
        statement: &str,
        param_formats: &[i16],
        params: &[Option<Vec<u8>>],
        result_formats: Vec<i16>,
        engine: &mut dyn Engine,
    ) -> Result<(), SqlError> {
        if !self.portals.contains_key(&portal) && self.portals.len() >= MAX_PORTALS {
            return Err(SqlError::error(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                format!("a connection keeps {MAX_PORTALS} portals open at most: close some first"),
            ));
        }
        let ctx = self.context(engine);
        let stmt = self.statements.get(statement).ok_or_else(|| {
            SqlError::error(
                sqlstate::INVALID_STATEMENT_NAME,
                format!("prepared statement \"{statement}\" does not exist"),
            )
        })?;
        if params.len() != stmt.param_types.len() {
            return Err(SqlError::error(
                sqlstate::PROTOCOL_VIOLATION,
                format!(
                    "bind message supplies {} parameters, but prepared statement \"{statement}\" requires {}",
                    params.len(),
                    stmt.param_types.len()
                ),
            ));
        }
        if param_formats.len() > 1 && param_formats.len() != params.len() {
            return Err(SqlError::error(
                sqlstate::PROTOCOL_VIOLATION,
                "the formats of the parameters do not match them",
            ));
        }
        if let Some(columns) = &stmt.columns {
            check_result_formats(&result_formats, columns.len())?;
        }
        if let Some(bad) =
            result_formats.iter().chain(param_formats).find(|f| !matches!(**f, 0 | 1))
        {
            return Err(SqlError::error(
                sqlstate::INVALID_PARAMETER_VALUE,
                format!("unsupported format code: {bad}"),
            ));
        }
        let values = params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let ty = stmt.param_types.get(i).copied().unwrap_or(oid::UNSPECIFIED);
                types::parse_param(
                    p.as_deref(),
                    ty,
                    crate::connection::format_of(param_formats, i),
                    ctx,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let bound = Portal {
            sql: stmt.sql.clone(),
            columns: stmt.columns.clone(),
            formats: result_formats,
            state: PortalState::Bound(values),
        };
        self.portals.insert(portal, bound);
        self.send(&Backend::BindComplete);
        Ok(())
    }

    fn describe(&mut self, target: Target, name: &str) -> Result<(), SqlError> {
        match target {
            Target::Statement => {
                let stmt = self.statements.get(name).ok_or_else(|| {
                    SqlError::error(
                        sqlstate::INVALID_STATEMENT_NAME,
                        format!("prepared statement \"{name}\" does not exist"),
                    )
                })?;
                let params = Backend::ParameterDescription(stmt.param_types.clone());
                let rows =
                    stmt.columns.as_ref().map_or(Backend::NoData, |c| row_description(c, &[]));
                self.send(&params);
                self.send(&rows);
            }
            Target::Portal => {
                let portal = self.portals.get(name).ok_or_else(|| {
                    SqlError::error(
                        sqlstate::INVALID_CURSOR_NAME,
                        format!("portal \"{name}\" does not exist"),
                    )
                })?;
                let rows = portal
                    .columns
                    .as_ref()
                    .map_or(Backend::NoData, |c| row_description(c, &portal.formats));
                self.send(&rows);
            }
        }
        Ok(())
    }

    fn execute(
        &mut self,
        name: &str,
        max_rows: i32,
        engine: &mut dyn Engine,
    ) -> Result<(), SqlError> {
        let mut portal = self.portals.remove(name).ok_or_else(|| {
            SqlError::error(
                sqlstate::INVALID_CURSOR_NAME,
                format!("portal \"{name}\" does not exist"),
            )
        })?;
        // A portal that failed is gone; one that ran keeps its place for the next `Execute` or its `Close`, and one
        // whose rows filled the output takes it again when they end or reach the limit.
        match self.execute_portal(&mut portal, max_rows, engine)? {
            None => {
                self.portals.insert(name.to_owned(), portal);
            }
            Some(paused) => {
                let then = Then::Execute {
                    name: name.to_owned(),
                    sql: portal.sql,
                    max_rows: u64::try_from(max_rows.max(0)).unwrap_or(0),
                };
                self.paused = Some(Paused { formats: portal.formats, then, ..paused });
            }
        }
        Ok(())
    }

    /// Runs or goes on with a portal; the result whose rows stopped at a full output, if they did.
    fn execute_portal(
        &mut self,
        portal: &mut Portal,
        max_rows: i32,
        engine: &mut dyn Engine,
    ) -> Result<Option<Paused>, SqlError> {
        if matches!(portal.state, PortalState::Bound(_)) {
            let PortalState::Bound(values) =
                std::mem::replace(&mut portal.state, PortalState::Done)
            else {
                unreachable!("the state was just matched as bound");
            };
            let kind = classify(&portal.sql);
            if kind == Kind::Empty {
                self.send(&Backend::EmptyQueryResponse);
                return Ok(None);
            }
            if let Some(tag) = answer_itself(self, &kind, engine)? {
                self.send(&Backend::CommandComplete(tag));
                return Ok(None);
            }
            match self.run(&portal.sql, &values, engine)? {
                Outcome::Command(tag) => {
                    self.send(&Backend::CommandComplete(tag));
                    return Ok(None);
                }
                Outcome::Rows { columns, rows } => {
                    check_columns(&columns)?;
                    // A statement whose columns were not known at Bind is checked once they are.
                    check_result_formats(&portal.formats, columns.len())?;
                    portal.columns = Some(columns);
                    portal.state = PortalState::Running(rows, 0);
                }
            }
        }
        let PortalState::Running(mut rows, mut sent) =
            std::mem::replace(&mut portal.state, PortalState::Done)
        else {
            // A portal that already ended completes again with no rows.
            self.send(&Backend::CommandComplete("SELECT 0".to_owned()));
            return Ok(None);
        };
        let columns = portal.columns.clone().unwrap_or_default();
        let ctx = self.context(engine);
        let limit = u64::try_from(max_rows.max(0)).unwrap_or(0);
        let mut this_time = 0;
        let formats = &portal.formats;
        match self.send_rows(
            rows.as_mut(),
            &columns,
            formats,
            limit,
            &mut sent,
            &mut this_time,
            ctx,
        )? {
            Sent::Ended => self.send(&Backend::CommandComplete(format!("SELECT {sent}"))),
            Sent::Limit => {
                portal.state = PortalState::Running(rows, sent);
                self.send(&Backend::PortalSuspended);
            }
            Sent::Full => {
                // `execute` puts the portal's text and formats in.
                let (then, formats) = (Then::Simple(Vec::new()), Vec::new());
                return Ok(Some(Paused { rows, columns, formats, sent, this_time, then }));
            }
        }
        Ok(None)
    }
}
