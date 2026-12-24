//! Translated from catalog/pg_operator.c of the reference (see NOTICE): the operators.

mod command;
mod links;
#[cfg(test)]
mod tests;

pub use command::{alter_operator, define_operator};
pub use links::drop_operator;

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check};
use teseladb_rel_catalog::dependency::{
    DependencyType, delete_records, delete_shared_records, record_all, record_on_current_extension,
    record_owner, unique,
};
use teseladb_rel_catalog::forms::{Form, PgNamespace, PgOperator, PgProc, PgType};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{get_func_rettype, get_operator, get_opname};
use teseladb_rel_catalog::namespace::{
    creation_namespace, name_list_to_string, operator_by_types, qualified_name,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_type::BOOLOID;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, ObjectType};

use crate::names::NAME_MAX;
use crate::rows::{add, new_oid, save};
use crate::schema::can_create_in;

pub(super) fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_FUNCTION_DEFINITION, text)
}

/// An operator to make.
#[derive(Clone, Debug, Default)]
pub(crate) struct NewOperator {
    pub(crate) name: String,
    pub(crate) schema: Oid,
    /// 0 for one that goes before its operand.
    pub(crate) left: Oid,
    pub(crate) right: Oid,
    pub(crate) function: Oid,
    pub(crate) commutator: Vec<Node>,
    pub(crate) negator: Vec<Node>,
    pub(crate) restrict: Oid,
    pub(crate) join: Oid,
    pub(crate) merges: bool,
    pub(crate) hashes: bool,
}

/// Whether the lexer can read an operator with this name.
fn valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > NAME_MAX {
        return false;
    }
    if !name.bytes().all(|c| b"~!@#^&|`?+-*/%<>=".contains(&c)) {
        return false;
    }
    if name.contains("/*") || name.contains("--") {
        return false;
    }
    // One of several characters ends in a sign only when it has one that is not of the operators of the standard.
    if name.len() > 1
        && name.ends_with(['+', '-'])
        && !name[..name.len() - 1].bytes().any(|c| b"~!@#^&|`?%".contains(&c))
    {
        return false;
    }
    // The lexer reads it as `<>`.
    name != "!="
}

fn check_name(name: &str) -> SqlResult<()> {
    if valid_name(name) {
        return Ok(());
    }
    Err(SqlError::new(states::INVALID_NAME, format!("\"{name}\" is not a valid operator name")))
}

/// What only some operators can have.
struct Abilities {
    commutator: bool,
    negator: bool,
    restrict: bool,
    join: bool,
    merges: bool,
    hashes: bool,
}

/// The first of these things that an operator has.
fn first(list: &[(bool, &'static str)]) -> Option<&'static str> {
    list.iter().find(|(has, _)| *has).map(|(_, what)| *what)
}

fn check_abilities(left: Oid, right: Oid, result: Oid, has: &Abilities) -> SqlResult<()> {
    if !(left.is_valid() && right.is_valid())
        && let Some(what) = first(&[
            (has.commutator, "have commutators"),
            (has.join, "have join selectivity"),
            (has.merges, "merge join"),
            (has.hashes, "hash"),
        ])
    {
        return Err(invalid(format!("only binary operators can {what}")));
    }
    if result != BOOLOID
        && let Some(what) = first(&[
            (has.negator, "have negators"),
            (has.restrict, "have restriction selectivity"),
            (has.join, "have join selectivity"),
            (has.merges, "merge join"),
            (has.hashes, "hash"),
        ])
    {
        return Err(invalid(format!("only boolean operators can {what}")));
    }
    Ok(())
}

fn require_owner(s: &mut Session, operator: Oid, name: &str) -> SqlResult<()> {
    let user = s.user;
    if owner_check(s, PgOperator::CATALOG, operator, user)? {
        return Ok(());
    }
    Err(denied(AclResult::NotOwner, ObjectType::ObjectOperator, name))
}

/// Notes what an operator depends on.
fn depend(s: &mut Session, form: &PgOperator, extension: bool, replaced: bool) -> SqlResult<()> {
    let own = ObjectAddress::new(PgOperator::CATALOG, form.oid);
    if replaced {
        delete_records(s, own.catalog, own.object, true)?;
        delete_shared_records(s, own)?;
    }
    let types = [form.oprleft, form.oprright, form.oprresult];
    let functions = [form.oprcode, form.oprrest, form.oprjoin];
    let mut on = vec![(PgNamespace::CATALOG, form.oprnamespace)];
    on.extend(types.map(|t| (PgType::CATALOG, t)));
    on.extend(functions.map(|f| (PgProc::CATALOG, f)));
    let on = on.into_iter().filter(|(_, o)| o.is_valid());
    let on = on.map(|(catalog, o)| ObjectAddress::new(catalog, o)).collect();
    record_all(s, own, &unique(on), DependencyType::Normal)?;
    record_owner(s, own.catalog, own.object, form.oprowner)?;
    if extension {
        record_on_current_extension(s, own, replaced)?;
    }
    Ok(())
}

fn new_form(s: &Session, name: &str, schema: Oid, left: Oid, right: Oid) -> PgOperator {
    PgOperator {
        oprname: name.to_owned(),
        oprnamespace: schema,
        oprowner: s.user,
        oprkind: if left.is_valid() { b'b' } else { b'l' },
        oprleft: left,
        oprright: right,
        ..PgOperator::default()
    }
}

/// Makes an operator another one names, which is to be filled in later.
fn make_shell(s: &mut Session, name: &str, schema: Oid, left: Oid, right: Oid) -> SqlResult<Oid> {
    check_name(name)?;
    let oid = new_oid::<PgOperator>(s)?;
    let form = PgOperator { oid, ..new_form(s, name, schema, left, right) };
    add(s, &form)?;
    depend(s, &form, true, false)?;
    increment(s)?;
    Ok(oid)
}

/// The commutator or the negator of a new operator, that has these types: a shell when there is none, and 0 when it is
/// the new one itself.
fn other_operator(
    s: &mut Session,
    names: &[Node],
    (left, right): (Oid, Oid),
    new: &NewOperator,
) -> SqlResult<Oid> {
    let found = operator_by_types(s, names, left, right)?;
    if found.is_valid() {
        return Ok(found);
    }
    let name = qualified_name(s, names)?;
    let schema = creation_namespace(s, name.schema.as_deref())?;
    if (&*name.name, schema, left, right) == (&*new.name, new.schema, new.left, new.right) {
        return Ok(Oid::INVALID);
    }
    can_create_in(s, schema)?;
    make_shell(s, &name.name, schema, left, right)
}

/// The link of a shell that is filled in stays, and nothing can change it.
fn keep_link(s: &mut Session, noun: &str, old: Oid, new: Oid, name: &str) -> SqlResult<Oid> {
    if !old.is_valid() || old == new {
        return Ok(new);
    }
    if !new.is_valid() {
        return Ok(old);
    }
    let other = get_opname(s, old)?.unwrap_or_else(|| old.to_string());
    Err(invalid(format!("{noun} operator {other} is already the {noun} of operator {name}")))
}

/// Makes an operator, or fills in its shell.
pub(crate) fn create_operator(s: &mut Session, new: &NewOperator) -> SqlResult<ObjectAddress> {
    let name = &*new.name;
    check_name(name)?;
    let result = get_func_rettype(s, new.function)?;
    let keys = [name.into(), new.left.into(), new.right.into(), new.schema.into()];
    let shell = s.lookup(CacheId::Opernamensp, &keys)?;
    let shell = shell.map(|row| PgOperator::of(&row)).transpose()?;
    if shell.as_ref().is_some_and(|f| f.oprcode.is_valid()) {
        let text = format!("operator {name} already exists");
        return Err(SqlError::new(states::DUPLICATE_FUNCTION, text));
    }
    if shell.as_ref().is_some_and(|f| f.oprowner != s.user) {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectOperator, name));
    }
    let old = shell.as_ref().map_or(Oid::INVALID, |f| f.oid);

    let (mut commutator, mut negator, mut own_commutator) = (Oid::INVALID, Oid::INVALID, false);
    if !new.commutator.is_empty() {
        commutator = other_operator(s, &new.commutator, (new.right, new.left), new)?;
        own_commutator = !commutator.is_valid();
        if !own_commutator {
            require_owner(s, commutator, &name_list_to_string(&new.commutator))?;
        }
    }
    if !new.negator.is_empty() {
        negator = other_operator(s, &new.negator, (new.left, new.right), new)?;
        if negator.is_valid() {
            require_owner(s, negator, &name_list_to_string(&new.negator))?;
        }
        if !negator.is_valid() || negator == old {
            return Err(invalid("operator cannot be its own negator".to_owned()));
        }
    }
    if let Some(shell) = &shell {
        commutator = keep_link(s, "commutator", shell.oprcom, commutator, name)?;
        negator = keep_link(s, "negator", shell.oprnegate, negator, name)?;
    }
    let has = Abilities {
        commutator: commutator.is_valid(),
        negator: negator.is_valid(),
        restrict: new.restrict.is_valid(),
        join: new.join.is_valid(),
        merges: new.merges,
        hashes: new.hashes,
    };
    check_abilities(new.left, new.right, result, &has)?;

    let mut form = PgOperator {
        oid: old,
        oprcanmerge: new.merges,
        oprcanhash: new.hashes,
        oprresult: result,
        oprcom: commutator,
        oprnegate: negator,
        oprcode: new.function,
        oprrest: new.restrict,
        oprjoin: new.join,
        ..new_form(s, name, new.schema, new.left, new.right)
    };
    if shell.is_some() {
        save(s, &form)?;
    } else {
        form.oid = new_oid::<PgOperator>(s)?;
        add(s, &form)?;
    }
    depend(s, &form, true, shell.is_some())?;
    if own_commutator {
        commutator = form.oid;
    }
    if commutator.is_valid() || negator.is_valid() {
        links::link(s, form.oid, commutator, negator, result)?;
    }
    Ok(ObjectAddress::new(PgOperator::CATALOG, form.oid))
}

/// An operator that is defined, of the user, for another to name.
fn known_operator(s: &mut Session, names: &[Node], left: Oid, right: Oid) -> SqlResult<Oid> {
    let found = operator_by_types(s, names, left, right)?;
    let form = get_operator(s, found)?;
    let error = match form {
        None => "operator does not exist",
        Some(form) if !form.oprcode.is_valid() => "operator is only a shell",
        Some(_) => {
            require_owner(s, found, &name_list_to_string(names))?;
            return Ok(found);
        }
    };
    let signature = teseladb_rel_parse::analyze::oper::operator_signature(s, names, left, right)?;
    Err(SqlError::new(states::UNDEFINED_FUNCTION, format!("{error}: {signature}")))
}
