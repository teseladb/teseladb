//! The attributes of a function: what `CREATE FUNCTION` and `ALTER FUNCTION` say after its name.

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::lsyscache::get_func_rettype;
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::{DefElem, Node, VariableSetKind, VariableSetStmt};
use teseladb_rel_parse::analyze::func::{function_signature, lookup_function};

use super::invalid;

/// Those both commands take.
#[derive(Default)]
pub(super) struct Common<'a> {
    pub volatility: Option<&'a DefElem>,
    pub strict: Option<&'a DefElem>,
    pub security: Option<&'a DefElem>,
    pub leakproof: Option<&'a DefElem>,
    /// Each `SET` and `RESET`, in their order.
    pub set: Vec<&'a VariableSetStmt>,
    pub cost: Option<&'a DefElem>,
    pub rows: Option<&'a DefElem>,
    pub support: Option<&'a DefElem>,
    pub parallel: Option<&'a DefElem>,
}

/// Those of `CREATE FUNCTION`.
#[derive(Default)]
pub(super) struct Attributes<'a> {
    pub common: Common<'a>,
    pub body: Option<&'a DefElem>,
    pub language: Option<&'a DefElem>,
    pub transform: Option<&'a DefElem>,
    pub window: Option<&'a DefElem>,
}

fn name(option: &DefElem) -> &str {
    option.defname.as_deref().unwrap_or_default()
}

/// The options of a list.
pub(super) fn options(list: &[Node]) -> impl Iterator<Item = SqlResult<&DefElem>> {
    list.iter().map(|node| match node {
        Node::DefElem(option) => Ok(&**option),
        _ => Err(SqlError::internal("an attribute of a function is not one")),
    })
}

fn once<'a>(place: &mut Option<&'a DefElem>, option: &'a DefElem, text: &str) -> SqlResult<()> {
    if place.is_some() {
        let message = "conflicting or redundant options";
        return Err(SqlError::new(states::SYNTAX_ERROR, message).at(text, option.location));
    }
    *place = Some(option);
    Ok(())
}

fn not_of_a_procedure(option: &DefElem, text: &str) -> SqlError {
    invalid("invalid attribute in procedure definition").at(text, option.location)
}

pub(super) fn not_recognized(option: &DefElem) -> SqlError {
    SqlError::internal(format!("option \"{}\" not recognized", name(option)))
}

impl<'a> Common<'a> {
    /// Keeps an attribute, if it is one of these.
    pub fn take(&mut self, option: &'a DefElem, is_procedure: bool, text: &str) -> SqlResult<bool> {
        let place = match name(option) {
            "security" => {
                once(&mut self.security, option, text)?;
                return Ok(true);
            }
            "set" => {
                let Some(Node::VariableSetStmt(set)) = &option.arg else {
                    return Err(SqlError::internal("a SET of a function is not one"));
                };
                self.set.push(set);
                return Ok(true);
            }
            "volatility" => &mut self.volatility,
            "strict" => &mut self.strict,
            "leakproof" => &mut self.leakproof,
            "cost" => &mut self.cost,
            "rows" => &mut self.rows,
            "support" => &mut self.support,
            "parallel" => &mut self.parallel,
            _ => return Ok(false),
        };
        if is_procedure {
            return Err(not_of_a_procedure(option, text));
        }
        once(place, option, text)?;
        Ok(true)
    }
}

impl<'a> Attributes<'a> {
    /// Reads those of a `CREATE`.
    pub fn read(list: &'a [Node], is_procedure: bool, text: &str) -> SqlResult<Attributes<'a>> {
        let mut found = Attributes::default();
        for option in options(list) {
            let option = option?;
            match name(option) {
                "as" => once(&mut found.body, option, text)?,
                "language" => once(&mut found.language, option, text)?,
                "transform" => once(&mut found.transform, option, text)?,
                "window" => {
                    once(&mut found.window, option, text)?;
                    if is_procedure {
                        return Err(not_of_a_procedure(option, text));
                    }
                }
                _ if found.common.take(option, is_procedure, text)? => {}
                _ => return Err(not_recognized(option)),
            }
        }
        Ok(found)
    }
}

/// The value of an attribute that is a word.
pub(super) fn word(option: &DefElem) -> SqlResult<&str> {
    let value = option.arg.as_ref().and_then(Node::as_string);
    value.ok_or_else(|| SqlError::internal(format!("the option \"{}\" has no text", name(option))))
}

/// The value of one that is a condition.
pub(super) fn condition(option: &DefElem) -> SqlResult<bool> {
    match option.arg {
        Some(Node::Boolean(value)) => Ok(value),
        _ => Err(SqlError::internal(format!("the option \"{}\" has no condition", name(option)))),
    }
}

pub(super) fn volatility(option: &DefElem) -> SqlResult<u8> {
    match word(option)? {
        "immutable" => Ok(pg_proc::PROVOLATILE_IMMUTABLE),
        "stable" => Ok(pg_proc::PROVOLATILE_STABLE),
        "volatile" => Ok(pg_proc::PROVOLATILE_VOLATILE),
        other => Err(SqlError::internal(format!("invalid volatility \"{other}\""))),
    }
}

pub(super) fn parallel(option: &DefElem) -> SqlResult<u8> {
    match word(option)? {
        "safe" => Ok(pg_proc::PROPARALLEL_SAFE),
        "unsafe" => Ok(pg_proc::PROPARALLEL_UNSAFE),
        "restricted" => Ok(pg_proc::PROPARALLEL_RESTRICTED),
        _ => {
            let message = "parameter \"parallel\" must be SAFE, RESTRICTED, or UNSAFE";
            Err(SqlError::new(states::SYNTAX_ERROR, message))
        }
    }
}

/// `COST` or `ROWS`, which the message calls by `what`.
pub(super) fn estimate(option: &DefElem, what: &str) -> SqlResult<f32> {
    let needs = || {
        let message = format!("{} requires a numeric value", name(option));
        SqlError::new(states::SYNTAX_ERROR, message)
    };
    let value = match &option.arg {
        Some(Node::Integer(value)) => f64::from(*value),
        Some(Node::Float(value)) => value.parse().map_err(|_| needs())?,
        _ => return Err(needs()),
    };
    let value = value as f32;
    if value <= 0.0 {
        let message = format!("{what} must be positive");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    Ok(value)
}

pub(super) fn rows_without_set() -> SqlError {
    let message = "ROWS is not applicable when function does not return a set";
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// The variables of a function after each `SET` and `RESET`, one after another: `update_proconfig_value`.
pub(super) fn settings(
    s: &mut Session,
    mut config: Option<Datum>,
    set: &[&VariableSetStmt],
) -> SqlResult<Option<Datum>> {
    let hooks = *s.slot::<Settings>();
    for one in set {
        if one.kind == VariableSetKind::VarResetAll {
            config = None;
            continue;
        }
        let name = one.name.as_deref().unwrap_or_default();
        config = match (hooks.value)(s, one)? {
            Some(value) => Some((hooks.add)(s, config.as_ref(), name, &value)?),
            None => (hooks.remove)(s, config.as_ref(), name)?,
        };
    }
    Ok(config)
}

/// The function that helps the planner with another one.
pub(super) fn support(s: &mut Session, option: &DefElem) -> SqlResult<Oid> {
    let one;
    let names: &[Node] = match &option.arg {
        Some(Node::TypeName(name)) => &name.names,
        Some(Node::List(names)) => names,
        Some(Node::String(name)) => {
            one = [Node::string(name.clone())];
            &one
        }
        None => {
            let message = format!("{} requires a parameter", name(option));
            return Err(SqlError::new(states::SYNTAX_ERROR, message));
        }
        Some(_) => {
            let message = format!("argument of {} must be a name", name(option));
            return Err(SqlError::new(states::SYNTAX_ERROR, message));
        }
    };
    let arguments = [pg_type::INTERNALOID];
    let function = lookup_function(s, names, Some(&arguments), true)?;
    let written = name_list_to_string(names);
    if !function.is_valid() {
        let signature = function_signature(s, &written, &[], &arguments)?;
        let message = format!("function {signature} does not exist");
        return Err(SqlError::new(states::UNDEFINED_FUNCTION, message));
    }
    if get_func_rettype(s, function)? != pg_type::INTERNALOID {
        let message = format!("support function {written} must return type internal");
        return Err(super::invalid_object(message));
    }
    let user = s.user;
    if !is_superuser(s, user)? {
        let message = "must be superuser to specify a support function";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    Ok(function)
}

/// Only a superuser can say that a function is `LEAKPROOF`.
pub(super) fn check_leakproof(s: &mut Session, leakproof: bool) -> SqlResult<()> {
    let user = s.user;
    if leakproof && !is_superuser(s, user)? {
        let message = "only superuser can define a leakproof function";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    Ok(())
}
