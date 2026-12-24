//! Translated from commands/operatorcmds.c of the reference (see NOTICE): the commands of the operators.

use teseladb_rel_catalog::acl::{AclResult, denied_type, is_superuser, object_check, require};
use teseladb_rel_catalog::forms::{Form, PgOperator, PgProc, PgType};
use teseladb_rel_catalog::lsyscache::get_func_rettype;
use teseladb_rel_catalog::namespace::{creation_namespace, name_list_to_string, qualified_name};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_type::{FLOAT8OID, INT2OID, INT4OID, INTERNALOID, OIDOID};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_EXECUTE, ACL_USAGE, AlterOperatorStmt, DefElem, Node, ObjectType, TypeName,
};
use teseladb_rel_parse::analyze::func::lookup_function;
use teseladb_rel_parse::analyze::oper::lookup_operator_with_args;
use teseladb_rel_parse::analyze::type_name::typename_type_id_and_mod;

use super::{
    Abilities, NewOperator, check_abilities, create_operator, depend, invalid, known_operator,
    links, require_owner,
};
use crate::define;
use crate::rows::{cached, save};
use crate::schema::can_create_in;

/// The functions below it come with the server.
const FIRST_GENBKI: u32 = 10000;

fn operand(option: &DefElem) -> SqlResult<TypeName> {
    let name = define::type_name(option)?;
    if name.setof {
        return Err(invalid("SETOF type not allowed for operator argument".to_owned()));
    }
    Ok(name)
}

fn usable_type(s: &mut Session, type_oid: Oid) -> SqlResult<()> {
    let user = s.user;
    let result = object_check(s, PgType::CATALOG, type_oid, user, ACL_USAGE)?;
    if result == AclResult::Ok { Ok(()) } else { Err(denied_type(s, result, type_oid)?) }
}

fn usable_function(s: &mut Session, function: Oid, name: &[Node]) -> SqlResult<()> {
    let user = s.user;
    let result = object_check(s, PgProc::CATALOG, function, user, ACL_EXECUTE)?;
    require(result, ObjectType::ObjectFunction, &name_list_to_string(name))
}

/// `CREATE OPERATOR`.
pub fn define_operator(
    s: &mut Session,
    names: &[Node],
    options: &[Node],
) -> SqlResult<ObjectAddress> {
    let place = qualified_name(s, names)?;
    let schema = creation_namespace(s, place.schema.as_deref())?;
    can_create_in(s, schema)?;
    let mut new = NewOperator { name: place.name, schema, ..NewOperator::default() };
    let (mut left, mut right) = (None, None);
    let (mut function, mut restrict, mut join) = (Vec::new(), Vec::new(), Vec::new());
    for option in define::options(options)? {
        match define::name(option) {
            "leftarg" => left = Some(operand(option)?),
            "rightarg" => right = Some(operand(option)?),
            "function" | "procedure" => function = define::qualified_name(option)?,
            "commutator" => new.commutator = define::qualified_name(option)?,
            "negator" => new.negator = define::qualified_name(option)?,
            "restrict" => restrict = define::qualified_name(option)?,
            "join" => join = define::qualified_name(option)?,
            "hashes" => new.hashes = define::boolean(s, option)?,
            "merges" => new.merges = define::boolean(s, option)?,
            // What said the same in old versions.
            "sort1" | "sort2" | "ltcmp" | "gtcmp" => new.merges = true,
            other => {
                let text = format!("operator attribute \"{other}\" not recognized");
                s.notice(SqlError::message(Severity::Warning, states::SYNTAX_ERROR, text));
            }
        }
    }
    if function.is_empty() {
        return Err(invalid("operator function must be specified".to_owned()));
    }
    if let Some(name) = &left {
        new.left = typename_type_id_and_mod(s, name, None)?.0;
    }
    if let Some(name) = &right {
        new.right = typename_type_id_and_mod(s, name, None)?.0;
    }
    if left.is_none() && right.is_none() {
        return Err(invalid("operator argument types must be specified".to_owned()));
    }
    if right.is_none() {
        let error = invalid("operator right argument type must be specified".to_owned());
        return Err(error.detail("Postfix operators are not supported."));
    }
    let operands: Vec<Oid> = [new.left, new.right].into_iter().filter(|t| t.is_valid()).collect();
    for operand in &operands {
        usable_type(s, *operand)?;
    }
    new.function = lookup_function(s, &function, Some(&operands), false)?;
    usable_function(s, new.function, &function)?;
    let result = get_func_rettype(s, new.function)?;
    usable_type(s, result)?;
    new.restrict = restriction_estimator(s, &restrict)?;
    new.join = join_estimator(s, &join)?;
    create_operator(s, &new)
}

fn superuser(s: &mut Session) -> SqlResult<bool> {
    let user = s.user;
    is_superuser(s, user)
}

/// An estimator gives a number, and one that does not come with the server is only for a superuser.
fn check_estimator(s: &mut Session, function: Oid, name: &[Node], kind: &str) -> SqlResult<Oid> {
    if get_func_rettype(s, function)? != FLOAT8OID {
        let name = name_list_to_string(name);
        let text = format!("{kind} estimator function {name} must return type float8");
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text));
    }
    if function.0 < FIRST_GENBKI {
        usable_function(s, function, name)?;
    } else if !superuser(s)? {
        let text = format!("must be superuser to specify a non-built-in {kind} estimator function");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    Ok(function)
}

/// The function that says how many rows a condition leaves, 0 without a name.
fn restriction_estimator(s: &mut Session, name: &[Node]) -> SqlResult<Oid> {
    if name.is_empty() {
        return Ok(Oid::INVALID);
    }
    let arguments = [INTERNALOID, OIDOID, INTERNALOID, INT4OID];
    let function = lookup_function(s, name, Some(&arguments), false)?;
    check_estimator(s, function, name, "restriction")
}

/// The one for a join, which may not take the last argument.
fn join_estimator(s: &mut Session, name: &[Node]) -> SqlResult<Oid> {
    if name.is_empty() {
        return Ok(Oid::INVALID);
    }
    let arguments = [INTERNALOID, OIDOID, INTERNALOID, INT2OID, INTERNALOID];
    let long = lookup_function(s, name, Some(&arguments), true)?;
    let short = lookup_function(s, name, Some(&arguments[..4]), true)?;
    let function = match (long.is_valid(), short.is_valid()) {
        (true, true) => {
            let name = name_list_to_string(name);
            let text = format!("join estimator function {name} has multiple matches");
            return Err(SqlError::new(states::AMBIGUOUS_FUNCTION, text));
        }
        (true, false) => long,
        (false, true) => short,
        // Its error names the long one.
        (false, false) => lookup_function(s, name, Some(&arguments), false)?,
    };
    check_estimator(s, function, name, "join")
}

/// What `ALTER OPERATOR` says of an operator.
#[derive(Default)]
struct Changes {
    restrict: Option<Vec<Node>>,
    join: Option<Vec<Node>>,
    commutator: Vec<Node>,
    negator: Vec<Node>,
    merges: Option<bool>,
    hashes: Option<bool>,
}

fn changes(s: &mut Session, options: &[Node]) -> SqlResult<Changes> {
    let mut out = Changes::default();
    for option in define::options(options)? {
        // `NONE` leaves the place empty.
        let name = match option.arg {
            None => Vec::new(),
            Some(_) => define::qualified_name(option)?,
        };
        let refused = match define::name(option) {
            "restrict" => {
                out.restrict = Some(name);
                continue;
            }
            "join" => {
                out.join = Some(name);
                continue;
            }
            "commutator" => {
                out.commutator = define::qualified_name(option)?;
                continue;
            }
            "negator" => {
                out.negator = define::qualified_name(option)?;
                continue;
            }
            "merges" => {
                out.merges = Some(define::boolean(s, option)?);
                continue;
            }
            "hashes" => {
                out.hashes = Some(define::boolean(s, option)?);
                continue;
            }
            "leftarg" | "rightarg" | "function" | "procedure" => "cannot be changed",
            _ => "not recognized",
        };
        let text = format!("operator attribute \"{}\" {refused}", define::name(option));
        return Err(SqlError::new(states::SYNTAX_ERROR, text));
    }
    Ok(out)
}

/// `ALTER OPERATOR … SET`.
pub fn alter_operator(s: &mut Session, stmt: &AlterOperatorStmt) -> SqlResult<ObjectAddress> {
    let named = stmt.opername.as_ref();
    let named = named.ok_or_else(|| SqlError::internal("the command has no operator"))?;
    let oid = lookup_operator_with_args(s, named, false)?;
    let what = format!("operator {oid}");
    let mut form: PgOperator = cached(s, CacheId::Operoid, &[oid.into()], &what)?;
    let wanted = changes(s, &stmt.options)?;
    require_owner(s, oid, &form.oprname)?;
    let restrict = restriction_estimator(s, wanted.restrict.as_deref().unwrap_or_default())?;
    let join = join_estimator(s, wanted.join.as_deref().unwrap_or_default())?;
    let (mut commutator, mut negator) = (Oid::INVALID, Oid::INVALID);
    if !wanted.commutator.is_empty() {
        commutator = known_operator(s, &wanted.commutator, form.oprright, form.oprleft)?;
    }
    if !wanted.negator.is_empty() {
        negator = known_operator(s, &wanted.negator, form.oprleft, form.oprright)?;
        if negator == oid {
            return Err(invalid("operator cannot be its own negator".to_owned()));
        }
    }
    let other = |new: Oid, old: Oid| new.is_valid() && old.is_valid() && new != old;
    let set = [
        ("commutator", other(commutator, form.oprcom)),
        ("negator", other(negator, form.oprnegate)),
        ("merges", form.oprcanmerge && wanted.merges == Some(false)),
        ("hashes", form.oprcanhash && wanted.hashes == Some(false)),
    ];
    if let Some((attribute, _)) = set.iter().find(|(_, changed)| *changed) {
        let text = "cannot be changed if it has already been set";
        return Err(invalid(format!("operator attribute \"{attribute}\" {text}")));
    }
    let has = Abilities {
        commutator: commutator.is_valid(),
        negator: negator.is_valid(),
        restrict: restrict.is_valid(),
        join: join.is_valid(),
        merges: wanted.merges == Some(true),
        hashes: wanted.hashes == Some(true),
    };
    check_abilities(form.oprleft, form.oprright, form.oprresult, &has)?;
    if wanted.restrict.is_some() {
        form.oprrest = restrict;
    }
    if wanted.join.is_some() {
        form.oprjoin = join;
    }
    if commutator.is_valid() {
        form.oprcom = commutator;
    }
    if negator.is_valid() {
        form.oprnegate = negator;
    }
    form.oprcanmerge = wanted.merges.unwrap_or(form.oprcanmerge);
    form.oprcanhash = wanted.hashes.unwrap_or(form.oprcanhash);
    save(s, &form)?;
    depend(s, &form, false, true)?;
    if commutator.is_valid() || negator.is_valid() {
        links::link(s, oid, commutator, negator, form.oprresult)?;
    }
    Ok(ObjectAddress::new(PgOperator::CATALOG, oid))
}
