//! The rows of the catalogs, read and written by their forms.

use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgConstraint, PgType};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, from_text};

/// The row of a cache with this key, or an error of the server that names what was looked for.
pub(crate) fn cached<F: Form>(
    s: &mut Session,
    cache: CacheId,
    keys: &[Datum],
    what: &str,
) -> SqlResult<F> {
    let row = s.lookup(cache, keys)?;
    let row = row.ok_or_else(|| SqlError::internal(format!("cache lookup failed for {what}")))?;
    F::of(&row)
}

pub(crate) fn class(s: &mut Session, relation: Oid) -> SqlResult<PgClass> {
    cached(s, CacheId::Reloid, &[relation.into()], &format!("relation {relation}"))
}

pub(crate) fn type_row(s: &mut Session, type_oid: Oid) -> SqlResult<PgType> {
    cached(s, CacheId::Typeoid, &[type_oid.into()], &format!("type {type_oid}"))
}

pub(crate) fn constraint(s: &mut Session, constraint: Oid) -> SqlResult<PgConstraint> {
    cached(s, CacheId::Constroid, &[constraint.into()], &format!("constraint {constraint}"))
}

pub(crate) fn column(s: &mut Session, relation: Oid, number: i16) -> SqlResult<PgAttribute> {
    let keys = [relation.into(), number.into()];
    let what = format!("attribute {number} of relation {relation}");
    cached(s, CacheId::Attnum, &keys, &what)
}

/// The rows of a catalog whose columns have these values.
pub(crate) fn forms<F: Form>(s: &mut Session, filter: &[(i16, Datum)]) -> SqlResult<Vec<F>> {
    let catalog = s.catalog();
    catalog.scan(s, F::CATALOG, filter)?.iter().map(|row| F::of(row)).collect()
}

pub(crate) fn add<F: Form>(s: &mut Session, form: &F) -> SqlResult<()> {
    let catalog = s.catalog();
    catalog.insert(s, F::CATALOG, form.row())
}

pub(crate) fn save<F: Form>(s: &mut Session, form: &F) -> SqlResult<()> {
    let catalog = s.catalog();
    catalog.update(s, F::CATALOG, form.row())
}

/// Changes the row of a relation in place, as [`teseladb_rel_core::Catalog::update_in_place`] says, if it is not as it
/// has to be.
pub(crate) fn save_in_place(
    s: &mut Session,
    relation: Oid,
    change: &dyn Fn(&PgClass) -> PgClass,
) -> SqlResult<()> {
    let catalog = s.catalog();
    catalog.update_in_place(s, PgClass::CATALOG, &[(pg_class::OID, relation.into())], &|row| {
        let new = change(&PgClass::of(row)?).row();
        Ok((new != *row).then_some(new))
    })
}

/// Takes out the rows of a catalog whose columns have these values.
pub(crate) fn erase(s: &mut Session, catalog: Oid, filter: &[(i16, Datum)]) -> SqlResult<usize> {
    let service = s.catalog();
    let found = service.scan(s, catalog, filter)?;
    for row in &found {
        service.delete(s, catalog, row)?;
    }
    Ok(found.len())
}

/// The next identifier for a row of a catalog.
pub(crate) fn new_oid<F: Form>(s: &mut Session) -> SqlResult<Oid> {
    let catalog = s.catalog();
    catalog.new_oid(s, F::CATALOG)
}

/// The tree a catalog keeps as text.
pub(crate) fn stored(text: &str) -> SqlResult<Node> {
    from_text(text).map_err(|e| SqlError::internal(format!("a tree of a catalog: {e}")))
}
