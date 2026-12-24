//! The parameters of `CREATE FUNCTION`, `CREATE PROCEDURE` and `CREATE AGGREGATE`: `interpret_function_parameter_list`.

use teseladb_rel_catalog::lsyscache::get_element_type;
use teseladb_rel_core::ids::{pg_language, pg_type};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{FunctionParameter, FunctionParameterMode, Node, ObjectType, TypeName};
use teseladb_rel_parse::analyze::coerce::coerce_to_specific_type;
use teseladb_rel_parse::analyze::collate::assign_expr_collations;
use teseladb_rel_parse::analyze::expr::transform_expr;
use teseladb_rel_parse::analyze::kind::ExprKind;
use teseladb_rel_parse::analyze::state::ParseState;
use teseladb_rel_parse::analyze::type_name::lookup_type_name;
use teseladb_rel_parse::type_text;

use super::{invalid, require_type};

/// The parameters of a function, as its row in `pg_proc` has them.
#[derive(Clone, Debug, Default)]
pub struct Parameters {
    /// The types of those of input.
    pub input: Vec<Oid>,
    /// The names of those of input, empty for one without a name.
    pub input_names: Vec<String>,
    /// The types of them all, when some are not only of input or one is `VARIADIC`.
    pub all: Option<Vec<Oid>>,
    /// Their modes, in the same case.
    pub modes: Option<Vec<u8>>,
    /// The names of them all, when one has a name.
    pub names: Option<Vec<String>>,
    /// The default values of the last ones of input.
    pub defaults: Vec<Node>,
    /// The type of the array of the `VARIADIC` one; 0 without one.
    pub variadic: Oid,
    /// The type of the result that those of output need; 0 without any.
    pub result: Oid,
}

/// A parameter without a mode is of input.
fn mode_of(parameter: &FunctionParameter) -> FunctionParameterMode {
    match parameter.mode {
        FunctionParameterMode::FuncParamDefault => FunctionParameterMode::FuncParamIn,
        mode => mode,
    }
}

fn only_input(mode: FunctionParameterMode) -> bool {
    matches!(mode, FunctionParameterMode::FuncParamIn | FunctionParameterMode::FuncParamVariadic)
}

fn only_output(mode: FunctionParameterMode) -> bool {
    matches!(mode, FunctionParameterMode::FuncParamOut | FunctionParameterMode::FuncParamTable)
}

struct Reading<'a> {
    text: &'a str,
    language: Oid,
    kind: ObjectType,
    found: Parameters,
    outputs: usize,
}

/// Reads the parameters of a function of a language, or of an aggregate, which has none. The text is that of the command.
pub fn interpret(
    s: &mut Session,
    parameters: &[Node],
    language: Oid,
    kind: ObjectType,
    text: &str,
) -> SqlResult<Parameters> {
    let mut list: Vec<&FunctionParameter> = Vec::with_capacity(parameters.len());
    for parameter in parameters {
        let Node::FunctionParameter(parameter) = parameter else {
            return Err(SqlError::internal("a parameter of a function is not one"));
        };
        list.push(parameter);
    }
    let mut reading = Reading { text, language, kind, found: Parameters::default(), outputs: 0 };
    let mut types = Vec::with_capacity(list.len());
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    for (place, parameter) in list.iter().enumerate() {
        let of = reading.type_of(s, parameter)?;
        reading.place(s, parameter, of)?;
        reading.check_name(&list[..place], parameter)?;
        reading.default(s, &mut p, parameter, of)?;
        types.push(of);
    }
    let Reading { mut found, outputs, .. } = reading;
    if outputs > 0 || found.variadic.is_valid() {
        found.all = Some(types);
        found.modes = Some(list.iter().map(|p| mode_of(p) as i32 as u8).collect());
        if outputs > 1 {
            found.result = pg_type::RECORDOID;
        }
    }
    let name = |p: &&FunctionParameter| p.name.clone().unwrap_or_default();
    let names: Vec<String> = list.iter().map(name).collect();
    found.names = names.iter().any(|n| !n.is_empty()).then_some(names);
    Ok(found)
}

impl Reading<'_> {
    fn at(&self, error: SqlError, location: i32) -> SqlError {
        error.at(self.text, location)
    }

    fn wrong(&self, message: impl Into<String>, parameter: &FunctionParameter) -> SqlError {
        self.at(invalid(message), parameter.location)
    }

    fn type_of(&self, s: &mut Session, parameter: &FunctionParameter) -> SqlResult<Oid> {
        let missing = || SqlError::internal("a parameter of a function has no type");
        let name: &TypeName = parameter.arg_type.as_deref().ok_or_else(missing)?;
        let Some((form, _)) = lookup_type_name(s, name, true, false, Some(self.text))? else {
            let message = format!("type {} does not exist", type_text(name));
            return Err(self.at(SqlError::new(states::UNDEFINED_OBJECT, message), name.location));
        };
        if !form.typisdefined {
            let refused = if self.language == pg_language::SQLLANGUAGE_ID {
                Some("SQL function")
            } else if self.kind == ObjectType::ObjectAggregate {
                Some("aggregate")
            } else {
                None
            };
            let written = type_text(name);
            if let Some(what) = refused {
                let message = format!("{what} cannot accept shell type {written}");
                return Err(self.at(invalid(message), name.location));
            }
            let mut notice = SqlError::notice(format!("argument type {written} is only a shell"));
            notice.code = states::WRONG_OBJECT_TYPE;
            s.notice(self.at(notice, name.location));
        }
        require_type(s, form.oid)?;
        if name.setof {
            let what = match self.kind {
                ObjectType::ObjectAggregate => "aggregates",
                ObjectType::ObjectProcedure => "procedures",
                _ => "functions",
            };
            return Err(self.wrong(format!("{what} cannot accept set arguments"), parameter));
        }
        Ok(form.oid)
    }

    /// Puts it among those of input, those of output or both.
    fn place(&mut self, s: &mut Session, of: &FunctionParameter, oid: Oid) -> SqlResult<()> {
        let mode = mode_of(of);
        let is_procedure = self.kind == ObjectType::ObjectProcedure;
        if !only_output(mode) {
            if self.found.variadic.is_valid() {
                return Err(self.wrong("VARIADIC parameter must be the last input parameter", of));
            }
            self.found.input.push(oid);
            self.found.input_names.push(of.name.clone().unwrap_or_default());
        }
        if !only_input(mode) {
            if is_procedure {
                // After a `VARIADIC` one, a `CALL` would not know what each value is for.
                if self.found.variadic.is_valid() {
                    return Err(self.wrong("VARIADIC parameter must be the last parameter", of));
                }
                self.found.result = pg_type::RECORDOID;
            } else if self.outputs == 0 {
                self.found.result = oid;
            }
            self.outputs += 1;
        }
        if mode == FunctionParameterMode::FuncParamVariadic {
            self.found.variadic = oid;
            let any = [pg_type::ANYARRAYOID, pg_type::ANYCOMPATIBLEARRAYOID, pg_type::ANYOID];
            if !any.contains(&oid) && !get_element_type(s, oid)?.is_valid() {
                return Err(self.wrong("VARIADIC parameter must be an array", of));
            }
        }
        Ok(())
    }

    /// Two of input cannot have the same name, nor two of output.
    fn check_name(
        &self,
        before: &[&FunctionParameter],
        parameter: &FunctionParameter,
    ) -> SqlResult<()> {
        let Some(name) = parameter.name.as_deref().filter(|n| !n.is_empty()) else {
            return Ok(());
        };
        let mode = mode_of(parameter);
        for other in before {
            let of = mode_of(other);
            let apart =
                (only_input(mode) && only_output(of)) || (only_input(of) && only_output(mode));
            if !apart && other.name.as_deref() == Some(name) {
                let message = format!("parameter name \"{name}\" used more than once");
                return Err(self.wrong(message, parameter));
            }
        }
        Ok(())
    }

    fn default(
        &mut self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        parameter: &FunctionParameter,
        of: Oid,
    ) -> SqlResult<()> {
        let is_input = !only_output(mode_of(parameter));
        let Some(written) = &parameter.defexpr else {
            let message = if self.found.defaults.is_empty() {
                return Ok(());
            } else if is_input {
                "input parameters after one with a default value must also have defaults"
            } else if self.kind == ObjectType::ObjectProcedure {
                "procedure OUT parameters cannot appear after one with a default value"
            } else {
                return Ok(());
            };
            return Err(self.wrong(message, parameter));
        };
        if !is_input {
            let message = "only input parameters can have default values";
            return Err(self.wrong(message, parameter));
        }
        let value = transform_expr(s, p, written.clone(), ExprKind::FunctionDefault)?;
        let mut value = coerce_to_specific_type(s, p, value, of, "DEFAULT")?;
        assign_expr_collations(s, p, &mut value)?;
        if !p.top.rtable.is_empty() {
            let message = "cannot use table references in parameter default value";
            let error = SqlError::new(states::INVALID_COLUMN_REFERENCE, message);
            return Err(self.at(error, parameter.location));
        }
        self.found.defaults.push(value);
        Ok(())
    }
}
