//! The relations, the schemas and the publications that go together.

use teseladb_rel_core::ids::{
    pg_class, pg_publication, pg_publication_namespace as ns, pg_publication_rel as rel,
};
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};

use super::is_publishable;
use crate::forms::{Form, PgClass, PgPublication, PgPublicationNamespace, PgPublicationRel};
use crate::inherit::{NO_LOCK, all_inheritors};
use crate::lsyscache::{get_rel_namespace, get_rel_relkind};

/// What a partitioned table stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parts {
    /// Itself.
    Root,
    /// Its partitions that are not partitioned.
    Leaf,
    /// Itself and all its partitions.
    All,
}

fn add_new(to: &mut Vec<Oid>, more: Vec<Oid>) {
    for oid in more {
        if !to.contains(&oid) {
            to.push(oid);
        }
    }
}

fn scan<F: Form>(s: &mut Session, column: i16, value: Oid) -> SqlResult<Vec<F>> {
    let rows = s.catalog().scan(s, F::CATALOG, &[(column, value.into())])?;
    rows.iter().map(|row| F::of(row)).collect()
}

/// Whether a publication names some schema.
pub fn has_schemas(s: &mut Session, publication: Oid) -> SqlResult<bool> {
    Ok(!scan::<PgPublicationNamespace>(s, ns::PNPUBID, publication)?.is_empty())
}

/// Whether a publication names some table to publish it. All those it names are to publish them or to leave them out.
pub fn has_tables(s: &mut Session, publication: Oid) -> SqlResult<bool> {
    let named = scan::<PgPublicationRel>(s, rel::PRPUBID, publication)?;
    Ok(named.first().is_some_and(|r| !r.prexcept))
}

/// Adds what a relation stands for.
pub fn part_relations(
    s: &mut Session,
    to: &mut Vec<Oid>,
    parts: Parts,
    relation: Oid,
) -> SqlResult<()> {
    let is_partitioned = |s: &mut Session, oid| {
        get_rel_relkind(s, oid).map(|kind| kind == pg_class::RELKIND_PARTITIONED_TABLE)
    };
    if parts == Parts::Root || !is_partitioned(s, relation)? {
        to.push(relation);
        return Ok(());
    }
    for (part, _) in all_inheritors(s, relation, NO_LOCK)? {
        if parts == Parts::All || !is_partitioned(s, part)? {
            to.push(part);
        }
    }
    Ok(())
}

/// The highest of the partitioned tables above a partition that a publication publishes, with its place from 1.
/// `ancestors` go from the nearest to the root.
pub fn topmost_ancestor(
    s: &mut Session,
    publication: Oid,
    ancestors: &[Oid],
) -> SqlResult<Option<(Oid, usize)>> {
    let mut found = None;
    for (ancestor, level) in ancestors.iter().zip(1..) {
        if included_publications(s, *ancestor)?.contains(&publication) {
            found = Some((*ancestor, level));
            continue;
        }
        let schema = get_rel_namespace(s, *ancestor)?;
        if schema_publications(s, schema)?.contains(&publication) {
            found = Some((*ancestor, level));
        }
    }
    Ok(found)
}

fn relation_rows(s: &mut Session, relation: Oid) -> SqlResult<Vec<PgPublicationRel>> {
    let rows = s.catalog().list(s, CacheId::Publicationrelmap, &[relation.into()])?;
    rows.iter().map(|row| PgPublicationRel::of(row)).collect()
}

fn publications_of(s: &mut Session, relation: Oid, except: bool) -> SqlResult<Vec<Oid>> {
    let rows = relation_rows(s, relation)?;
    Ok(rows.iter().filter(|r| r.prexcept == except).map(|r| r.prpubid).collect())
}

/// The publications that name a relation to publish it.
pub fn included_publications(s: &mut Session, relation: Oid) -> SqlResult<Vec<Oid>> {
    publications_of(s, relation, false)
}

/// Those that name it to leave it out.
pub fn excluded_publications(s: &mut Session, relation: Oid) -> SqlResult<Vec<Oid>> {
    publications_of(s, relation, true)
}

/// Whether some publication names a relation, to publish it or to leave it out.
pub fn is_named(s: &mut Session, relation: Oid) -> SqlResult<bool> {
    Ok(!relation_rows(s, relation)?.is_empty())
}

fn relations_of(
    s: &mut Session,
    publication: Oid,
    parts: Parts,
    except: bool,
) -> SqlResult<Vec<Oid>> {
    let mut found = Vec::new();
    for row in scan::<PgPublicationRel>(s, rel::PRPUBID, publication)? {
        if row.prexcept == except {
            part_relations(s, &mut found, parts, row.prrelid)?;
        }
    }
    found.sort_unstable();
    found.dedup();
    Ok(found)
}

/// The relations a publication that is not of all the tables names, by identifier.
pub fn included_relations(s: &mut Session, publication: Oid, parts: Parts) -> SqlResult<Vec<Oid>> {
    relations_of(s, publication, parts, false)
}

/// The tables one that is of all of them leaves out, by identifier.
pub fn excluded_tables(s: &mut Session, publication: Oid, parts: Parts) -> SqlResult<Vec<Oid>> {
    relations_of(s, publication, parts, true)
}

/// The publications of all the tables.
pub fn all_tables_publications(s: &mut Session) -> SqlResult<Vec<Oid>> {
    let filter = [(pg_publication::PUBALLTABLES, true.into())];
    let rows = s.catalog().known(s, PgPublication::CATALOG, &filter)?;
    rows.iter().map(|row| row.oid(pg_publication::OID)).collect()
}

fn classes(
    s: &mut Session,
    column: i16,
    value: teseladb_rel_core::Datum,
) -> SqlResult<Vec<PgClass>> {
    let rows = s.catalog().scan(s, PgClass::CATALOG, &[(column, value)])?;
    rows.iter().map(|row| PgClass::of(row)).collect()
}

/// The relations of a kind that a publication of all of them publishes. With `via_root` the partitions are published as
/// the table they are of.
pub fn all_relations(
    s: &mut Session,
    publication: Oid,
    kind: u8,
    via_root: bool,
) -> SqlResult<Vec<Oid>> {
    let except = if kind == pg_class::RELKIND_RELATION {
        let parts = if via_root { Parts::Root } else { Parts::Leaf };
        excluded_tables(s, publication, parts)?
    } else {
        Vec::new()
    };
    let mut found = Vec::new();
    let mut add = |s: &mut Session, kind: u8| -> SqlResult<()> {
        for class in classes(s, pg_class::RELKIND, kind.into())? {
            let through_root = class.relispartition && via_root;
            if is_publishable(&class) && !through_root && !except.contains(&class.oid) {
                found.push(class.oid);
            }
        }
        Ok(())
    };
    add(s, kind)?;
    if via_root {
        add(s, pg_class::RELKIND_PARTITIONED_TABLE)?;
    }
    Ok(found)
}

/// The schemas a publication names.
pub fn schemas(s: &mut Session, publication: Oid) -> SqlResult<Vec<Oid>> {
    let rows = scan::<PgPublicationNamespace>(s, ns::PNPUBID, publication)?;
    Ok(rows.iter().map(|r| r.pnnspid).collect())
}

/// The publications that name a schema.
pub fn schema_publications(s: &mut Session, schema: Oid) -> SqlResult<Vec<Oid>> {
    let rows = s.catalog().list(s, CacheId::Publicationnamespacemap, &[schema.into()])?;
    rows.iter().map(|row| row.oid(ns::PNPUBID)).collect()
}

/// The tables of a schema that can be published. Some partitions of its partitioned tables can be of another.
pub fn schema_relations(s: &mut Session, schema: Oid, parts: Parts) -> SqlResult<Vec<Oid>> {
    let mut found = Vec::new();
    for class in classes(s, pg_class::RELNAMESPACE, schema.into())? {
        if !is_publishable(&class) {
            continue;
        }
        match class.relkind {
            pg_class::RELKIND_RELATION => found.push(class.oid),
            pg_class::RELKIND_PARTITIONED_TABLE => {
                let mut of = Vec::new();
                part_relations(s, &mut of, parts, class.oid)?;
                add_new(&mut found, of);
            }
            _ => {}
        }
    }
    Ok(found)
}

/// The tables of all the schemas a publication names.
pub fn all_schema_relations(
    s: &mut Session,
    publication: Oid,
    parts: Parts,
) -> SqlResult<Vec<Oid>> {
    let mut found = Vec::new();
    for schema in schemas(s, publication)? {
        found.extend(schema_relations(s, schema, parts)?);
    }
    Ok(found)
}

/// The tables a publication that is not of all of them publishes, by their name or by that of their schema.
pub(super) fn published_tables(
    s: &mut Session,
    publication: Oid,
    parts: Parts,
) -> SqlResult<Vec<Oid>> {
    let mut found = included_relations(s, publication, parts)?;
    let more = all_schema_relations(s, publication, parts)?;
    add_new(&mut found, more);
    Ok(found)
}
