//! Translated from UpdateOperatorLinks of catalog/pg_operator.c of the reference (see NOTICE): the operators that name
//! each other.

use teseladb_rel_catalog::forms::{Form, PgOperator};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{get_operator, get_opname};
use teseladb_rel_core::ids::pg_operator;
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};

use super::invalid;
use crate::rows::{cached, erase, save};

/// What an operator can be of another.
#[derive(Clone, Copy)]
enum Link {
    Commutator,
    Negator,
}

impl Link {
    fn noun(self) -> &'static str {
        match self {
            Link::Commutator => "commutator",
            Link::Negator => "negator",
        }
    }

    fn place(self, form: &mut PgOperator) -> &mut Oid {
        match self {
            Link::Commutator => &mut form.oprcom,
            Link::Negator => &mut form.oprnegate,
        }
    }
}

/// Makes the commutator and the negator of an operator name it too. `result` is its type, 0 for a shell.
pub(super) fn link(
    s: &mut Session,
    base: Oid,
    commutator: Oid,
    negator: Oid,
    result: Oid,
) -> SqlResult<()> {
    // It can be its own commutator, and its row has just been written.
    increment(s)?;
    link_one(s, base, commutator, result, Link::Commutator)?;
    link_one(s, base, negator, result, Link::Negator)
}

fn link_one(s: &mut Session, base: Oid, other: Oid, result: Oid, link: Link) -> SqlResult<()> {
    if !other.is_valid() {
        return Ok(());
    }
    let Some(mut form) = get_operator(s, other)? else { return Ok(()) };
    let (name, noun) = (form.oprname.clone(), link.noun());
    let old = *link.place(&mut form);
    if old != base && old.is_valid() {
        let third = get_opname(s, old)?.unwrap_or_else(|| old.to_string());
        let text = format!("{noun} operator {name} is already the {noun} of operator {third}");
        return Err(invalid(text));
    }
    // A shell has no type yet: it is looked at when it is filled in.
    if result.is_valid() && form.oprresult.is_valid() && result != form.oprresult {
        let base = get_opname(s, base)?.unwrap_or_default();
        return Err(invalid(format!(
            "{noun} operator {name} does not return the same data type as operator {base}"
        )));
    }
    if old != base {
        *link.place(&mut form) = base;
        save(s, &form)?;
        // The commutator can be the negator too.
        increment(s)?;
    }
    Ok(())
}

fn unlink(s: &mut Session, other: Oid, link: Link) -> SqlResult<()> {
    if !other.is_valid() {
        return Ok(());
    }
    let Some(mut form) = get_operator(s, other)? else { return Ok(()) };
    let place = link.place(&mut form);
    if place.is_valid() {
        *place = Oid::INVALID;
        save(s, &form)?;
        increment(s)?;
    }
    Ok(())
}

/// Takes out an operator and what the others say of it.
pub fn drop_operator(s: &mut Session, operator: Oid) -> SqlResult<()> {
    let what = format!("operator {operator}");
    let form: PgOperator = cached(s, CacheId::Operoid, &[operator.into()], &what)?;
    unlink(s, form.oprcom, Link::Commutator)?;
    unlink(s, form.oprnegate, Link::Negator)?;
    erase(s, PgOperator::CATALOG, &[(pg_operator::OID, operator.into())]).map(|_| ())
}
