//! What is known of a foreign key, and how two of its values are compared. Translated from `ri_FetchConstraintInfo`,
//! `ri_LoadConstraintInfo` and `ri_CompareWithCast` of utils/adt/ri_triggers.c, and from `FindFKPeriodOpers` of
//! catalog/pg_constraint.c, of the reference (see NOTICE).

use std::cell::OnceCell;
use std::rc::Rc;

use teseladb_rel_catalog::acl::{object_check, require};
use teseladb_rel_catalog::coercion::{CoercionPath, find_coercion_pathway};
use teseladb_rel_catalog::forms::{Form, PgConstraint, PgProc};
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_func_name, get_func_nargs, get_index_column_opclass, get_opclass_family,
    get_opclass_input_type, get_opcode, get_opfamily_member_for_cmptype, get_rel_relkind,
    op_input_types,
};
use teseladb_rel_catalog::typcache::is_binary_coercible;
use teseladb_rel_core::ids::{pg_class, pg_constraint, pg_operator, pg_type};
use teseladb_rel_core::services::SpiPlan;
use teseladb_rel_core::trigger::Trigger;
use teseladb_rel_core::{
    CacheId, Datum, HashMap, Oid, Relation, Session, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::{
    ACL_EXECUTE, CoercionContext, CompareType, FKCONSTR_MATCH_FULL, FKCONSTR_MATCH_PARTIAL,
    FKCONSTR_MATCH_SIMPLE, ObjectType,
};

use super::direct::Direct;
use super::query::What;

/// The operators of the last column of a key with `PERIOD`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Period {
    /// `<@` between two of its type.
    pub contained: Oid,
    /// `<@` between one and the multirange that `range_agg` gives.
    pub in_aggregate: Oid,
    /// `*`
    pub intersection: Oid,
}

/// A foreign key (`RI_ConstraintInfo`).
pub(super) struct Info {
    pub oid: Oid,
    /// The one of the partitioned table this comes from, or itself.
    pub root: Oid,
    pub name: String,
    pub pk: Oid,
    pub fk: Oid,
    /// `MATCH FULL`
    pub full: bool,
    pub pk_columns: Vec<i16>,
    pub fk_columns: Vec<i16>,
    /// The operators between a value of each table, between two of the referenced and between two of the referencing.
    pub pf_operators: Vec<Oid>,
    pub pp_operators: Vec<Oid>,
    pub ff_operators: Vec<Oid>,
    /// The columns of `ON DELETE SET`, when it names some.
    pub set_columns: Vec<i16>,
    pub period: Option<Period>,
    pub index: Oid,
    pub pk_is_partitioned: bool,
    /// How the index is read without a query, when it can be.
    pub direct: OnceCell<Option<Direct>>,
}

/// The foreign keys known and the plans of their queries, while the catalogs do not change.
#[derive(Default)]
pub(super) struct Known {
    version: u64,
    keys: HashMap<Oid, Rc<Info>>,
    pub plans: HashMap<(Oid, What), SpiPlan>,
}

/// What is known with the catalogs as they are now.
pub(super) fn known(s: &mut Session) -> &mut Known {
    let version = s.catalog().version(s);
    let known = s.slot::<Known>();
    if known.version != version {
        *known = Known { version, ..Known::default() };
    }
    known
}

/// The foreign key of a trigger of a table, the referenced one or the other.
pub(super) fn info_of(
    s: &mut Session,
    trigger: &Trigger,
    table: &Relation,
    referenced: bool,
) -> SqlResult<Rc<Info>> {
    if !trigger.constraint.is_valid() {
        let message = format!(
            "no pg_constraint entry for trigger \"{}\" on table \"{}\"",
            trigger.name, table.name
        );
        let hint = "Remove this referential integrity trigger and its mates, then do ALTER TABLE \
                    ADD CONSTRAINT.";
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message).hint(hint));
    }
    let info = load(s, trigger.constraint)?;
    let (own, other) = if referenced { (info.pk, info.fk) } else { (info.fk, info.pk) };
    if own != table.oid || other != trigger.constraint_relation {
        return Err(SqlError::internal(format!(
            "wrong pg_constraint entry for trigger \"{}\" on table \"{}\"",
            trigger.name, table.name
        )));
    }
    Ok(info)
}

fn constraint(s: &mut Session, oid: Oid) -> SqlResult<PgConstraint> {
    let row = s
        .lookup(CacheId::Constroid, &[oid.into()])?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for constraint {oid}")))?;
    PgConstraint::of(&row)
}

fn load(s: &mut Session, oid: Oid) -> SqlResult<Rc<Info>> {
    if let Some(info) = known(s).keys.get(&oid) {
        return Ok(info.clone());
    }
    let of = constraint(s, oid)?;
    if of.contype != pg_constraint::CONSTRAINT_FOREIGN {
        let message = format!("constraint {oid} is not a foreign key constraint");
        return Err(SqlError::internal(message));
    }
    let full = match of.confmatchtype {
        FKCONSTR_MATCH_FULL => true,
        FKCONSTR_MATCH_SIMPLE => false,
        FKCONSTR_MATCH_PARTIAL => {
            return Err(SqlError::unsupported("MATCH PARTIAL not yet implemented"));
        }
        other => {
            return Err(SqlError::internal(format!("unrecognized confmatchtype: {other}")));
        }
    };
    let (mut root, mut parent) = (oid, of.conparentid);
    while parent.is_valid() {
        root = parent;
        parent = constraint(s, parent)?.conparentid;
    }
    let count = of.conkey.as_ref().map_or(0, Vec::len);
    let period = if of.conperiod {
        let class = get_index_column_opclass(s, of.conindid, count as i16)?;
        Some(period_operators(s, class)?)
    } else {
        None
    };
    let info = Rc::new(Info {
        oid,
        root,
        name: of.conname,
        pk: of.confrelid,
        fk: of.conrelid,
        full,
        pk_columns: of_length(of.confkey, count, ("confkey", oid))?,
        fk_columns: of_length(of.conkey, count, ("conkey", oid))?,
        pf_operators: of_length(of.conpfeqop, count, ("conpfeqop", oid))?,
        pp_operators: of_length(of.conppeqop, count, ("conppeqop", oid))?,
        ff_operators: of_length(of.conffeqop, count, ("conffeqop", oid))?,
        set_columns: of.confdelsetcols.unwrap_or_default(),
        period,
        index: of.conindid,
        pk_is_partitioned: get_rel_relkind(s, of.confrelid)? == pg_class::RELKIND_PARTITIONED_TABLE,
        direct: OnceCell::new(),
    });
    known(s).keys.insert(oid, info.clone());
    Ok(info)
}

/// A list of a constraint, which has one value for each column of the key.
fn of_length<T>(list: Option<Vec<T>>, count: usize, (name, oid): (&str, Oid)) -> SqlResult<Vec<T>> {
    let list =
        list.ok_or_else(|| SqlError::internal(format!("null {name} for constraint {oid}")))?;
    if count == 0 || list.len() != count {
        let message = format!("{name} of constraint {oid} is not a list of {count} values");
        return Err(SqlError::internal(message));
    }
    Ok(list)
}

fn period_operators(s: &mut Session, class: Oid) -> SqlResult<Period> {
    let family = get_opclass_family(s, class)?;
    let taken = get_opclass_input_type(s, class)?;
    let intersection = match taken {
        pg_type::ANYRANGEOID => pg_operator::OID_RANGE_INTERSECT_RANGE_OP,
        pg_type::ANYMULTIRANGEOID => pg_operator::OID_MULTIRANGE_INTERSECT_MULTIRANGE_OP,
        _ => {
            return Err(SqlError::unsupported("invalid type for PERIOD part of foreign key")
                .detail("Only range and multirange are supported."));
        }
    };
    let contained = |s: &mut Session, right: Oid| -> SqlResult<Oid> {
        let how = CompareType::CompareContainedBy;
        let operator = get_opfamily_member_for_cmptype(s, family, taken, right, how)?;
        if operator.is_valid() {
            return Ok(operator);
        }
        let of = format_type_be(s, taken)?;
        let message = format!("could not identify a contained-by operator for type {of}");
        Err(SqlError::new(states::UNDEFINED_OBJECT, message))
    };
    Ok(Period {
        contained: contained(s, taken)?,
        in_aggregate: contained(s, pg_type::ANYMULTIRANGEOID)?,
        intersection: Oid(intersection.unsigned_abs()),
    })
}

/// Fails if the user cannot run a function that is not called by a query.
pub(super) fn check_can_run(s: &mut Session, function: Oid) -> SqlResult<()> {
    let user = s.user;
    let result = object_check(s, PgProc::CATALOG, function, user, ACL_EXECUTE)?;
    let name = get_func_name(s, function)?.unwrap_or_default();
    require(result, ObjectType::ObjectFunction, &name)
}

/// The function that makes of a value of a type the one an operator takes, or none if it is the same value:
/// `ri_HashCompareOp`.
fn conversion(s: &mut Session, operator: Oid, from: Oid) -> SqlResult<Option<Oid>> {
    let to = op_input_types(s, operator)?.0;
    if to == from {
        return Ok(None);
    }
    match find_coercion_pathway(s, to, from, CoercionContext::CoercionImplicit)? {
        Some(CoercionPath::Function(function)) => Ok(Some(function)),
        Some(CoercionPath::Relabel) => Ok(None),
        _ if is_binary_coercible(s, from, to)? => Ok(None),
        _ => {
            let (from, to) = (format_type_be(s, from)?, format_type_be(s, to)?);
            let message = format!("no conversion function from {from} to {to}");
            Err(SqlError::internal(message))
        }
    }
}

/// Whether an operator holds between two values of a type, with a collation.
pub(super) fn compare(
    s: &mut Session,
    operator: Oid,
    (of, collation): (Oid, Oid),
    left: &Datum,
    right: &Datum,
) -> SqlResult<bool> {
    let mut args = [Some(left.clone()), Some(right.clone())];
    if let Some(function) = conversion(s, operator, of)? {
        check_can_run(s, function)?;
        let count = get_func_nargs(s, function)?;
        for value in &mut args {
            // The value, its modifier and whether the conversion was written: a function can take only the first ones.
            let given = [value.take(), Some((-1i32).into()), Some(false.into())];
            *value = s.call(function, Oid::INVALID, given.get(..count).unwrap_or(&given))?;
        }
    }
    let function = get_opcode(s, operator)?;
    Ok(s.call(function, collation, &args)? == Some(Datum::Bool(true)))
}
