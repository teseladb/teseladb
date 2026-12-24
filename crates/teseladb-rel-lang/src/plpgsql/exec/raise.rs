//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): `RAISE`, `ASSERT` and
//! `GET DIAGNOSTICS`.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, SqlState, states};

use super::Exec;
use crate::cast::{self, Val};
use crate::context;
use crate::plpgsql::ast::{Diagnostic, Expr, Raise, RaiseOption};
use crate::plpgsql::compile::build::condition_code;

const OUTSIDE: SqlState = states::STACKED_DIAGNOSTICS_ACCESSED_WITHOUT_ACTIVE_HANDLER;

/// The code of a condition; the one of success is as if there was none.
fn code_of(name: &str) -> SqlResult<Option<SqlState>> {
    let code = condition_code(name, true)?;
    Ok((code != states::SUCCESSFUL_COMPLETION).then_some(code))
}

/// Gives an option of `RAISE` its value.
fn give(option: RaiseOption, place: &mut Option<String>, text: String) -> SqlResult<()> {
    if place.is_some() {
        return Err(repeated(option));
    }
    *place = Some(text);
    Ok(())
}

fn repeated(option: RaiseOption) -> SqlError {
    let word = RaiseOption::WORDS.iter().find(|(_, o)| *o == option).map_or("", |(w, _)| w);
    let message = format!("RAISE option already specified: {}", word.to_ascii_uppercase());
    SqlError::new(states::SYNTAX_ERROR, message)
}

impl Exec {
    /// The message of a `RAISE`, with its parameters in their places.
    fn formatted(&mut self, s: &mut Session, format: &str, params: &[Expr]) -> SqlResult<String> {
        let mut params = params.iter();
        let mut text = String::with_capacity(format.len());
        let mut chars = format.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                text.push(c);
                continue;
            }
            if chars.next_if_eq(&'%').is_some() {
                text.push('%');
                continue;
            }
            let param = params.next();
            let param = param
                .ok_or_else(|| SqlError::internal("unexpected RAISE parameter list length"))?;
            let val = self.eval(s, param)?;
            match &val.value {
                Some(value) => text.push_str(&cast::text_of(s, value, val.type_oid)?),
                None => text.push_str("<NULL>"),
            }
        }
        if params.next().is_some() {
            return Err(SqlError::internal("unexpected RAISE parameter list length"));
        }
        Ok(text)
    }

    /// `RAISE`
    pub(super) fn raise(&mut self, s: &mut Session, raise: &Raise) -> SqlResult<()> {
        if raise.condition.is_none() && raise.message.is_none() && raise.options.is_empty() {
            let Some(caught) = &self.caught else {
                let message =
                    "RAISE without parameters cannot be used outside an exception handler";
                return Err(SqlError::new(OUTSIDE, message));
            };
            self.rethrown = true;
            return Err(caught.error.clone());
        }
        let mut code = raise.condition.as_deref().map(code_of).transpose()?.flatten();
        let mut condition = raise.condition.clone();
        let mut message = None;
        if let Some(format) = &raise.message {
            message = Some(self.formatted(s, format, &raise.params)?);
        }
        let mut error = SqlError::internal("");
        for (option, expr) in &raise.options {
            let val = self.eval(s, expr)?;
            let Some(value) = &val.value else {
                let message = "RAISE statement option cannot be null";
                return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
            };
            let text = cast::text_of(s, value, val.type_oid)?;
            let fields = &mut error.fields;
            let place = match option {
                RaiseOption::ErrCode => {
                    if code.is_some() {
                        return Err(repeated(*option));
                    }
                    code = code_of(&text)?;
                    condition = Some(text);
                    continue;
                }
                RaiseOption::Message => &mut message,
                RaiseOption::Detail => &mut fields.detail,
                RaiseOption::Hint => &mut fields.hint,
                RaiseOption::Column => &mut fields.column,
                RaiseOption::Constraint => &mut fields.constraint,
                RaiseOption::Datatype => &mut fields.data_type,
                RaiseOption::Table => &mut fields.table,
                RaiseOption::Schema => &mut fields.schema,
            };
            give(*option, place, text)?;
        }
        let fails = raise.severity >= Severity::Error;
        if fails {
            code = code.or(Some(states::RAISE_EXCEPTION));
        }
        error.severity = raise.severity;
        error.message = message
            .or(condition)
            .unwrap_or_else(|| code.unwrap_or(states::SUCCESSFUL_COMPLETION).as_str().to_owned());
        error.code = code.unwrap_or(match raise.severity {
            Severity::Warning => states::WARNING,
            _ => states::SUCCESSFUL_COMPLETION,
        });
        if fails {
            return Err(error);
        }
        context::notice(s, error);
        Ok(())
    }

    /// `ASSERT`
    pub(super) fn assert(
        &mut self,
        s: &mut Session,
        condition: &Expr,
        message: Option<&Expr>,
    ) -> SqlResult<()> {
        if !s.guc.on("plpgsql.check_asserts", true) || self.is_true(s, condition)? {
            return Ok(());
        }
        let mut text = None;
        if let Some(message) = message {
            let val = self.eval(s, message)?;
            if let Some(value) = &val.value {
                text = Some(cast::text_of(s, value, val.type_oid)?);
            }
        }
        let text = text.unwrap_or_else(|| "assertion failed".to_owned());
        Err(SqlError::new(states::ASSERT_FAILURE, text))
    }

    /// `GET DIAGNOSTICS`
    pub(super) fn get_diagnostics(
        &mut self,
        s: &mut Session,
        stacked: bool,
        items: &[(usize, Diagnostic)],
    ) -> SqlResult<()> {
        if stacked && self.caught.is_none() {
            let message = "GET STACKED DIAGNOSTICS cannot be used outside an exception handler";
            return Err(SqlError::new(OUTSIDE, message));
        }
        for (target, item) in items {
            match item {
                Diagnostic::RowCount => {
                    let count = Some((self.processed as i64).into());
                    self.assign(s, *target, Val::new(count, pg_type::INT8OID))?;
                    continue;
                }
                Diagnostic::RoutineOid => {
                    let oid = Some(self.function.oid.into());
                    self.assign(s, *target, Val::new(oid, pg_type::OIDOID))?;
                    continue;
                }
                Diagnostic::Context => {
                    let text = context::lines(s).join("\n");
                    self.assign_text(s, *target, Some(&text))?;
                    continue;
                }
                _ => {}
            }
            let Some(caught) = self.caught.clone() else {
                return Err(SqlError::internal("a diagnostic of an error without one"));
            };
            let (error, fields) = (&caught.error, &caught.error.fields);
            let text = match item {
                Diagnostic::ErrorContext => Some(&*caught.context),
                Diagnostic::ErrorDetail => fields.detail.as_deref(),
                Diagnostic::ErrorHint => fields.hint.as_deref(),
                Diagnostic::ReturnedSqlState => Some(error.code.as_str()),
                Diagnostic::ColumnName => fields.column.as_deref(),
                Diagnostic::ConstraintName => fields.constraint.as_deref(),
                Diagnostic::DatatypeName => fields.data_type.as_deref(),
                Diagnostic::MessageText => Some(&*error.message),
                Diagnostic::TableName => fields.table.as_deref(),
                Diagnostic::SchemaName => fields.schema.as_deref(),
                Diagnostic::RowCount | Diagnostic::RoutineOid | Diagnostic::Context => None,
            };
            self.assign_text(s, *target, text)?;
        }
        Ok(())
    }
}
