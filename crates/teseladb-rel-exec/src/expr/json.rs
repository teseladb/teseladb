//! `JSON_EXISTS`, `JSON_QUERY` and `JSON_VALUE` with what they do when there is an error or nothing. Translated from
//! executor/execExpr.c and executor/execExprInterp.c of the reference (see NOTICE).
//!
//! The functions of the path are of the crate of the type, which registers them under their names in the reference
//! (`JsonPathExists`, `JsonPathQuery`, `JsonPathValue`, `json_populate_type`), with these arguments:
//!
//! - of a path: the document, the path, the wrapper (`JsonWrapper` as an integer), the name of the column or a null, what
//!   `JsonPathValue` gives (0 the text of the item, 1 a `jsonb`) and, for each variable, its name, its modifier and its
//!   value, with the type of the value in the types of the call. They leave an error in `soft_error` when it is there, and
//!   say that the path found nothing with `set.done`.
//! - `json_populate_type`: the `jsonb`, whether the quotes are left out and the modifier; the type is that of the result.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{JsonBehavior, JsonBehaviorType, JsonExpr, JsonExprOp, Node};

use super::compile::Compiler;
use super::domain::base_type;
use super::{At, Machine, Reg, Step};
use crate::lookup::{Site, call_unlisted};
use crate::typing::{describe, need};

/// What a jump looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Flow {
    Error,
    Empty,
}

/// An expression with a path while it runs.
pub(super) struct JsonState {
    expr: JsonExpr,
    document: Reg,
    path: Reg,
    /// The register, the name, the type and the modifier of each variable.
    variables: Vec<(Reg, String, Oid, i32)>,
    /// The input function of the type it gives, with the argument it takes.
    input: Option<(usize, Oid)>,
    coercion: Option<At>,
    on_empty: Option<At>,
    on_error: Option<At>,
    end: At,
    /// Whether the value is that of `ON ERROR` or that of `ON EMPTY`.
    error: bool,
    empty: bool,
    /// The error kept instead of failing.
    pub kept: Option<SqlError>,
}

fn is_error(behavior: Option<&JsonBehavior>) -> bool {
    behavior.is_some_and(|b| b.btype == JsonBehaviorType::JsonBehaviorError)
}

fn is_null_constant(behavior: &JsonBehavior) -> bool {
    matches!(&behavior.expr, Some(Node::Const(c)) if c.constvalue.is_none())
}

/// How a message writes what `ON ERROR` or `ON EMPTY` give.
fn behavior_name(behavior: Option<&JsonBehavior>) -> &'static str {
    match behavior.map(|b| b.btype) {
        Some(JsonBehaviorType::JsonBehaviorError) => "ERROR",
        Some(JsonBehaviorType::JsonBehaviorEmpty) => "EMPTY",
        Some(JsonBehaviorType::JsonBehaviorTrue) => "TRUE",
        Some(JsonBehaviorType::JsonBehaviorFalse) => "FALSE",
        Some(JsonBehaviorType::JsonBehaviorUnknown) => "UNKNOWN",
        Some(JsonBehaviorType::JsonBehaviorEmptyArray) => "EMPTY ARRAY",
        Some(JsonBehaviorType::JsonBehaviorEmptyObject) => "EMPTY OBJECT",
        Some(JsonBehaviorType::JsonBehaviorDefault) => "DEFAULT",
        Some(JsonBehaviorType::JsonBehaviorNull) | None => "NULL",
    }
}

impl Compiler<'_> {
    pub(super) fn json_expr(&mut self, s: &mut Session, n: &JsonExpr, out: Reg) -> SqlResult<()> {
        let returning = n
            .returning
            .as_ref()
            .ok_or_else(|| SqlError::internal("a SQL/JSON expression does not say its type"))?;
        let on_error = n
            .on_error
            .as_ref()
            .ok_or_else(|| SqlError::internal("a SQL/JSON expression lacks ON ERROR"))?;
        let (document, path) = (self.reg(), self.reg());
        self.expr(s, need(n.formatted_expr.as_ref())?, document)?;
        let mut nulls = vec![self.push(Step::JumpIfNull { value: document, to: 0 })];
        self.expr(s, need(n.path_spec.as_ref())?, path)?;
        nulls.push(self.push(Step::JumpIfNull { value: path, to: 0 }));
        let mut variables = Vec::with_capacity(n.passing_values.len());
        for (value, name) in n.passing_values.iter().zip(&n.passing_names) {
            let reg = self.reg();
            let d = describe(s, value)?;
            self.expr(s, value, reg)?;
            let name = name.as_string().unwrap_or("").to_owned();
            variables.push((reg, name, d.oid, d.modifier));
        }
        self.land(&nulls);
        let input = if n.use_io_coercion && !n.use_json_coercion {
            let info = s.type_info(returning.typid)?;
            let parameter = if info.element.is_valid() { info.element } else { returning.typid };
            let site = Site::new(s, info.io[0], Oid::INVALID)?;
            Some((self.site(site), parameter))
        } else {
            None
        };
        let state = self.program.machine.jsons.len();
        self.program.machine.jsons.push(JsonState {
            expr: n.clone(),
            document,
            path,
            variables,
            input,
            coercion: None,
            on_empty: None,
            on_error: None,
            end: 0,
            error: false,
            empty: false,
            kept: None,
        });
        self.push(Step::JsonPath { state, out });
        let fails = on_error.btype == JsonBehaviorType::JsonBehaviorError;
        let soft = (!fails).then_some(state);
        if n.use_json_coercion {
            self.program.machine.jsons[state].coercion = Some(self.here());
            self.json_coercion(s, n, state, soft, n.op == JsonExprOp::JsonExistsOp, out)?;
            if soft.is_some() {
                self.push(Step::JsonCheck { state, out });
            }
        }
        let is_domain = s.type_info(returning.typid)?.kind == t::TYPTYPE_DOMAIN;
        let mut to_end = Vec::new();
        if !fails && (!is_null_constant(on_error) || is_domain) {
            self.program.machine.jsons[state].on_error = Some(self.here());
            to_end.push(self.push(Step::JumpUnless { state, flow: Flow::Error, to: 0 }));
            self.behavior(s, n, on_error, state, soft, out)?;
            self.push(Step::JsonCheck { state, out });
            to_end.push(self.push(Step::Jump { to: 0 }));
        }
        if let Some(on_empty) = &n.on_empty
            && !is_error(Some(on_empty))
            && (!is_null_constant(on_empty) || is_domain)
        {
            self.program.machine.jsons[state].on_empty = Some(self.here());
            to_end.push(self.push(Step::JumpUnless { state, flow: Flow::Empty, to: 0 }));
            self.behavior(s, n, on_empty, state, soft, out)?;
            if soft.is_some() {
                self.push(Step::JsonCheck { state, out });
            }
        }
        self.land(&to_end);
        self.program.machine.jsons[state].end = self.here();
        Ok(())
    }

    /// The value of `ON ERROR` or of `ON EMPTY`.
    fn behavior(
        &mut self,
        s: &mut Session,
        n: &JsonExpr,
        behavior: &JsonBehavior,
        state: usize,
        soft: Option<usize>,
        out: Reg,
    ) -> SqlResult<()> {
        let outer = std::mem::replace(&mut self.soft, soft);
        let done = self.expr(s, need(behavior.expr.as_ref())?, out);
        self.soft = outer;
        done?;
        if behavior.coerce {
            self.json_coercion(s, n, state, soft, false, out)?;
        }
        Ok(())
    }

    fn json_coercion(
        &mut self,
        s: &mut Session,
        n: &JsonExpr,
        state: usize,
        soft: Option<usize>,
        exists: bool,
        out: Reg,
    ) -> SqlResult<()> {
        let to = n.returning.as_ref().map_or(Oid::INVALID, |r| r.typid);
        let to_int = exists && base_type(s, to)? == t::INT4OID;
        self.push(Step::JsonCoerce { state, exists, to_int, out });
        if to_int && s.type_info(to)?.kind == t::TYPTYPE_DOMAIN {
            let outer = std::mem::replace(&mut self.soft, soft);
            let done = self.domain(s, to, out);
            self.soft = outer;
            done?;
        }
        Ok(())
    }
}

impl Machine {
    /// Runs the path and says where to go on.
    pub(super) fn json_path(&mut self, s: &mut Session, state: usize, out: Reg) -> SqlResult<At> {
        let (regs, j) = (&mut self.regs, &mut self.jsons[state]);
        (j.error, j.empty, j.kept) = (false, false, None);
        regs[out] = None;
        let (Some(document), Some(path)) = (regs[j.document].clone(), regs[j.path].clone()) else {
            return Ok(j.coercion.unwrap_or(j.end));
        };
        let returning = j.expr.returning.as_ref().map_or((t::TEXTOID, -1), |r| (r.typid, r.typmod));
        let is_json = matches!(returning.0, t::JSONOID | t::JSONBOID);
        let as_json = j.expr.use_json_coercion || is_json;
        let (name, result) = match j.expr.op {
            JsonExprOp::JsonExistsOp => ("JsonPathExists", t::BOOLOID),
            JsonExprOp::JsonQueryOp => ("JsonPathQuery", t::JSONBOID),
            JsonExprOp::JsonValueOp if as_json => ("JsonPathValue", t::JSONBOID),
            JsonExprOp::JsonValueOp => ("JsonPathValue", t::TEXTOID),
            other => {
                return Err(SqlError::internal(format!(
                    "unrecognized SQL/JSON expression op {}",
                    other as i32
                )));
            }
        };
        let mut args = vec![
            Some(document),
            Some(path),
            Some((j.expr.wrapper as i32).into()),
            j.expr.column_name.as_deref().map(Datum::text),
            Some(i32::from(as_json).into()),
        ];
        let mut types = vec![t::JSONBOID, t::JSONPATHOID, t::INT4OID, t::TEXTOID, t::INT4OID];
        for (reg, name, oid, modifier) in &j.variables {
            args.extend([Some(Datum::text(name)), Some((*modifier).into()), regs[*reg].clone()]);
            types.extend([t::TEXTOID, t::INT4OID, *oid]);
        }
        let throws = is_error(j.expr.on_error.as_deref());
        let (value, called) = call_unlisted(s, name, types, result, &args, !throws)?;
        let empty = called.set.done;
        let mut error = called.soft_error.flatten().is_some();
        if !error && !empty {
            regs[out] = value;
            // A document of the value itself goes to the input function as its text.
            if let Some((site, parameter)) = j.input
                && let Some(value) = regs[out].take()
            {
                let text = if result == t::JSONBOID {
                    s.call(functions::F_JSONB_OUT, Oid::INVALID, &[Some(value)])?
                } else {
                    Some(value)
                };
                let site = &mut self.sites[site];
                site.state.soft_error = (!throws).then_some(None);
                let args = [text, Some(parameter.into()), Some(returning.1.into())];
                regs[out] = site.call(s, &args)?;
                if site.state.soft_error.take().flatten().is_some() {
                    regs[out] = None;
                    error = true;
                }
            }
        }
        if empty {
            if let Some(on_empty) = &j.expr.on_empty {
                if !is_error(Some(on_empty)) {
                    j.empty = true;
                    return Ok(j.on_empty.unwrap_or(j.end));
                }
            } else if !throws {
                j.error = true;
                return Ok(j.on_error.unwrap_or(j.end));
            }
            let mut message = "no SQL/JSON item found for specified path".to_owned();
            if let Some(column) = &j.expr.column_name {
                message.push_str(&format!(" of column \"{column}\""));
            }
            return Err(SqlError::new(states::NO_SQL_JSON_ITEM, message));
        }
        if error {
            j.error = true;
            return Ok(j.on_error.unwrap_or(j.end));
        }
        Ok(j.coercion.unwrap_or(j.end))
    }

    /// Whether the value of `ON ERROR` or `ON EMPTY` is wanted.
    pub(super) fn json_flow(&self, state: usize, flow: Flow) -> bool {
        match flow {
            Flow::Error => self.jsons[state].error,
            Flow::Empty => self.jsons[state].empty,
        }
    }

    /// Makes a value of the type of the expression from a `jsonb`, or from a boolean when it `exists`.
    pub(super) fn json_coerce(
        &mut self,
        s: &mut Session,
        state: usize,
        exists: bool,
        to_int: bool,
        out: Reg,
    ) -> SqlResult<()> {
        let j = &mut self.jsons[state];
        if j.kept.is_some() {
            self.regs[out] = None;
            return Ok(());
        }
        let mut value = self.regs[out].take();
        if exists {
            let found = value.as_ref().map_or(Ok(false), Datum::as_bool)?;
            if to_int {
                self.regs[out] = Some(i32::from(found).into());
                return Ok(());
            }
            let text = Datum::text(if found { "true" } else { "false" });
            value = s.call(functions::F_JSONB_IN, Oid::INVALID, &[Some(text)])?;
        }
        let returning = j.expr.returning.as_ref().map_or((t::TEXTOID, -1), |r| (r.typid, r.typmod));
        let args = [value, Some(j.expr.omit_quotes.into()), Some(returning.1.into())];
        let types = vec![t::JSONBOID, t::BOOLOID, t::INT4OID];
        let soft = !is_error(j.expr.on_error.as_deref());
        let (value, called) =
            call_unlisted(s, "json_populate_type", types, returning.0, &args, soft)?;
        j.kept = called.soft_error.flatten();
        self.regs[out] = value.filter(|_| j.kept.is_none());
        Ok(())
    }

    /// Turns an error that was kept into the value of `ON ERROR`, or fails when it is of that value.
    pub(super) fn json_check(&mut self, state: usize, out: Reg) -> SqlResult<()> {
        let j = &mut self.jsons[state];
        let Some(kept) = j.kept.take() else { return Ok(()) };
        let (clause, behavior) = match (j.error, j.empty) {
            (true, _) => ("ON ERROR", j.expr.on_error.as_deref()),
            (_, true) => ("ON EMPTY", j.expr.on_empty.as_deref()),
            _ => {
                self.regs[out] = None;
                j.error = true;
                return Ok(());
            }
        };
        let name = behavior_name(behavior);
        Err(SqlError::new(
            states::DATATYPE_MISMATCH,
            format!("could not coerce {clause} expression ({name}) to the RETURNING type"),
        )
        .detail(kept.message))
    }
}
