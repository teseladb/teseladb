//! Translated from catalog/pg_publication.c of the reference (see NOTICE): which relations a publication publishes. What
//! is worked out of the catalogs goes with their version, so nothing has to be told that a publication changed.

mod add;
mod functions;
mod identity;
mod lists;

use teseladb_rel_core::ids::pg_class::{
    RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELKIND_SEQUENCE, RELPERSISTENCE_PERMANENT,
};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult};

pub use add::{NewRelation, add_relation, add_schema, validate_columns};
pub use identity::{Actions, PublicationDesc, column_list, relation_desc};
pub use lists::{
    Parts, all_relations, all_schema_relations, all_tables_publications, excluded_publications,
    excluded_tables, has_schemas, has_tables, included_publications, included_relations, is_named,
    part_relations, schema_publications, schema_relations, schemas, topmost_ancestor,
};

use crate::forms::{Form, PgClass, PgPublication, PgPublicationRel};
use crate::lsyscache::get_publication_oid;
use crate::syscache::is_system_class;

/// `pubgencols` of a publication that does not publish the generated columns.
pub const GENERATED_NONE: u8 = b'n';
/// `pubgencols` of one that publishes those that are stored.
pub const GENERATED_STORED: u8 = b's';

/// The functions of SQL of the publications.
pub(crate) use functions::FUNCTIONS;

/// A publication by its identifier.
pub fn publication(s: &mut Session, oid: Oid) -> SqlResult<PgPublication> {
    let row = s.lookup(CacheId::Publicationoid, &[oid.into()])?;
    let row = row
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for publication {oid}")))?;
    PgPublication::of(&row)
}

/// A publication by its name.
pub fn publication_by_name(
    s: &mut Session,
    name: &str,
    missing_ok: bool,
) -> SqlResult<Option<PgPublication>> {
    let oid = get_publication_oid(s, name, missing_ok)?;
    if oid.is_valid() { publication(s, oid).map(Some) } else { Ok(None) }
}

/// What a publication says of a relation it names.
pub fn relation_row(
    s: &mut Session,
    relation: Oid,
    publication: Oid,
) -> SqlResult<Option<PgPublicationRel>> {
    let keys = [relation.into(), publication.into()];
    let row = s.lookup(CacheId::Publicationrelmap, &keys)?;
    row.map(|row| PgPublicationRel::of(&row)).transpose()
}

/// Whether a relation can be published: a table or a sequence that is kept and is not of the system nor one of those a new
/// cluster has.
pub fn is_publishable(class: &PgClass) -> bool {
    matches!(class.relkind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE | RELKIND_SEQUENCE)
        && !is_system_class(class)
        && class.relpersistence == RELPERSISTENCE_PERMANENT
        && class.oid >= Oid::FIRST_NORMAL
}
