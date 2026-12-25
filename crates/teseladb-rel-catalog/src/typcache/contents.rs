//! What is in the rows, the ranges, the domains and the enumerations.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_constraint as con, pg_enum, pg_type as t};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::{Node, from_text};

use super::{ORDER_PROC, usable};
use crate::forms::{Form, PgConstraint, PgEnum, PgRange};
use crate::lsyscache::{
    format_type_be, get_base_type_and_typmod, get_multirange_range, get_opclass_family,
    get_opclass_input_type, get_opfamily_proc, get_type,
};

/// The columns of a composite type, or of a `record` the session gave a number to.
pub fn rowtype_desc(s: &mut Session, type_oid: Oid, typmod: i32) -> SqlResult<Rc<TupleDesc>> {
    if type_oid == t::RECORDOID {
        return teseladb_rel_core::record::row_type(s, type_oid, typmod);
    }
    let form = usable(s, type_oid)?;
    if form.typtype != t::TYPTYPE_COMPOSITE {
        let text = format!("type {} is not composite", format_type_be(s, type_oid)?);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    Ok(s.relation(form.typrelid)?.desc.clone())
}

/// The same for a domain over one too.
pub fn rowtype_desc_domain(
    s: &mut Session,
    type_oid: Oid,
    typmod: i32,
) -> SqlResult<Rc<TupleDesc>> {
    if type_oid == t::RECORDOID {
        return rowtype_desc(s, type_oid, typmod);
    }
    let (base, typmod) = get_base_type_and_typmod(s, type_oid, typmod)?;
    rowtype_desc(s, base, typmod)
}

/// What a range has besides a type.
#[derive(Clone, Copy, Debug)]
pub struct RangeInfo {
    /// The type of its bounds.
    pub subtype: Oid,
    /// The collation they are ordered by.
    pub collation: Oid,
    /// The family of their order.
    pub family: Oid,
    /// The function that orders two of them.
    pub compare: Oid,
    /// The function that writes a range in one way only, if it has one.
    pub canonical: Oid,
    /// The function that gives how far apart two bounds are, if it has one.
    pub difference: Oid,
    /// Its multirange.
    pub multirange: Oid,
}

/// The parts of a range.
pub fn range_info(s: &mut Session, range: Oid) -> SqlResult<RangeInfo> {
    let row = s
        .lookup(CacheId::Rangetype, &[range.into()])?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for range type {range}")))?;
    let r = PgRange::of(&row)?;
    let family = get_opclass_family(s, r.rngsubopc)?;
    let input = get_opclass_input_type(s, r.rngsubopc)?;
    let compare = get_opfamily_proc(s, family, input, input, ORDER_PROC)?;
    if !compare.is_valid() {
        return Err(SqlError::internal(format!(
            "missing support function {ORDER_PROC}({input},{input}) in opfamily {family}"
        )));
    }
    Ok(RangeInfo {
        subtype: r.rngsubtype,
        collation: r.rngcollation,
        family,
        compare,
        canonical: r.rngcanonical,
        difference: r.rngsubdiff,
        multirange: r.rngmultitypid,
    })
}

/// The range of a multirange and its parts.
pub fn multirange_info(s: &mut Session, multirange: Oid) -> SqlResult<(Oid, RangeInfo)> {
    let range = get_multirange_range(s, multirange)?;
    if !range.is_valid() {
        let text = format!("cache lookup failed for multirange type {multirange}");
        return Err(SqlError::internal(text));
    }
    Ok((range, range_info(s, range)?))
}

/// What the values of a domain have to meet.
#[derive(Clone, Debug)]
pub struct DomainConstraint {
    /// The name of the constraint.
    pub name: String,
    /// The condition, not planned; none when it is that the value is not null.
    pub check: Option<Node>,
}

/// What the values of a domain have to meet, in the order it is checked: not being null, and then the conditions from the
/// innermost domain out, by name.
pub fn domain_constraints(s: &mut Session, domain: Oid) -> SqlResult<Vec<DomainConstraint>> {
    let (mut not_null, mut checks, mut type_oid) = (false, Vec::new(), domain);
    loop {
        let form = get_type(s, type_oid)?;
        if form.typtype != t::TYPTYPE_DOMAIN {
            break;
        }
        not_null |= form.typnotnull;
        let filter = [(con::CONTYPID, type_oid.into())];
        let rows = s.catalog().known(s, con::CONSTRAINT_RELATION_ID, &filter)?;
        let mut own = Vec::new();
        for row in rows.iter() {
            let c = PgConstraint::of(row)?;
            if c.contype != con::CONSTRAINT_CHECK {
                continue;
            }
            let tree = c.conbin.as_deref().ok_or_else(|| {
                SqlError::internal(format!(
                    "domain \"{}\" constraint \"{}\" has NULL conbin",
                    form.typname, c.conname
                ))
            })?;
            let check = from_text(tree).map_err(|e| {
                SqlError::internal(format!("the condition of constraint \"{}\": {e}", c.conname))
            })?;
            own.push(DomainConstraint { name: c.conname, check: Some(check) });
        }
        own.sort_by(|a, b| a.name.cmp(&b.name));
        own.append(&mut checks);
        checks = own;
        type_oid = form.typbasetype;
    }
    if not_null {
        checks.insert(0, DomainConstraint { name: "NOT NULL".to_owned(), check: None });
    }
    Ok(checks)
}

/// The values of an enumeration in their order.
pub fn enum_labels(s: &mut Session, type_oid: Oid) -> SqlResult<Vec<PgEnum>> {
    let filter = [(pg_enum::ENUMTYPID, type_oid.into())];
    let rows = s.catalog().known(s, pg_enum::ENUM_RELATION_ID, &filter)?;
    let mut labels = rows.iter().map(|r| PgEnum::of(r)).collect::<SqlResult<Vec<_>>>()?;
    labels.sort_by(|a, b| a.enumsortorder.total_cmp(&b.enumsortorder));
    Ok(labels)
}
