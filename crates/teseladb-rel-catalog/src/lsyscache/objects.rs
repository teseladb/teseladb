//! The other objects: casts, collations, constraints, databases, languages, schemas, ranges, transforms, publications
//! and subscriptions.

use teseladb_rel_core::ids::{
    pg_am, pg_collation, pg_constraint as con, pg_database, pg_language, pg_namespace,
    pg_publication, pg_range as rng, pg_subscription, pg_tablespace, pg_transform,
};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};

use super::{column, format_type_be, get_oid, need, quote_qualified_identifier};
use crate::forms::PgConstraint;
use crate::namespace;

/// A cast by its types.
pub fn get_cast_oid(s: &mut Session, from: Oid, to: Oid, missing_ok: bool) -> SqlResult<Oid> {
    let oid = get_oid(s, CacheId::Castsourcetarget, &[from.into(), to.into()])?;
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    let (from, to) = (format_type_be(s, from)?, format_type_be(s, to)?);
    let text = format!("cast from type {from} to type {to} does not exist");
    Err(SqlError::new(states::UNDEFINED_OBJECT, text))
}

macro_rules! names {
    ($($(#[$doc:meta])* $function:ident = $cache:ident, $column:path;)*) => {
        $($(#[$doc])*
        pub fn $function(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
            column(s, CacheId::$cache, oid, |r| r.str($column).map(|n| Some(n.to_owned())))
        })*
    };
}
names! {
    /// The name of an access method.
    get_am_name = Amoid, pg_am::AMNAME;
    /// The name of a collation.
    get_collation_name = Colloid, pg_collation::COLLNAME;
    /// The name of a constraint.
    get_constraint_name = Constroid, con::CONNAME;
    /// The name of a database.
    get_database_name = Databaseoid, pg_database::DATNAME;
    /// The name of a language.
    get_language_name = Langoid, pg_language::LANNAME;
    /// The name of a schema.
    get_namespace_name = Namespaceoid, pg_namespace::NSPNAME;
    /// The name of a publication.
    get_publication_name = Publicationoid, pg_publication::PUBNAME;
    /// The name of a subscription.
    get_subscription_name = Subscriptionoid, pg_subscription::SUBNAME;
    /// The name of a tablespace.
    get_tablespace_name = Tablespaceoid, pg_tablespace::SPCNAME;
}

/// Whether the texts a collation takes as equal have the same bytes.
pub fn get_collation_isdeterministic(s: &mut Session, collation: Oid) -> SqlResult<bool> {
    let row = s.lookup(CacheId::Colloid, &[collation.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for collation {collation}"))
    })?;
    row.bool(pg_collation::COLLISDETERMINISTIC)
}

/// Whether two collations take the same texts as equal.
pub fn collations_agree_on_equality(s: &mut Session, a: Oid, b: Oid) -> SqlResult<bool> {
    if !a.is_valid() || !b.is_valid() || a == b {
        return Ok(true);
    }
    Ok(get_collation_isdeterministic(s, a)? && get_collation_isdeterministic(s, b)?)
}

/// The index that keeps a constraint, if one does.
pub fn get_constraint_index(s: &mut Session, constraint: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Constroid, constraint, |r| {
        let kept = matches!(
            r.char(con::CONTYPE)?,
            con::CONSTRAINT_UNIQUE | con::CONSTRAINT_PRIMARY | con::CONSTRAINT_EXCLUSION
        );
        if kept { r.oid(con::CONINDID) } else { Ok(Oid::INVALID) }
    })
}

/// The kind of a constraint.
pub fn get_constraint_type(s: &mut Session, constraint: Oid) -> SqlResult<u8> {
    need::<PgConstraint>(s, CacheId::Constroid, constraint, "constraint").map(|c| c.contype)
}

/// The name of a schema, `pg_temp` for that of the temporary tables of the session.
pub fn get_namespace_name_or_temp(s: &mut Session, schema: Oid) -> SqlResult<Option<String>> {
    if namespace::is_temp_namespace(s, schema) {
        return Ok(Some("pg_temp".to_owned()));
    }
    get_namespace_name(s, schema)
}

/// A name with its schema, each between quotes if it needs them.
pub fn get_qualified_objname(s: &mut Session, schema: Oid, name: &str) -> SqlResult<String> {
    let schema = get_namespace_name_or_temp(s, schema)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for namespace {schema}")))?;
    Ok(quote_qualified_identifier(s, Some(&schema), name))
}

/// The type of the bounds of a range.
pub fn get_range_subtype(s: &mut Session, range: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Rangetype, range, |r| r.oid(rng::RNGSUBTYPE))
}

/// The collation of a range.
pub fn get_range_collation(s: &mut Session, range: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Rangetype, range, |r| r.oid(rng::RNGCOLLATION))
}

/// The multirange of a range.
pub fn get_range_multirange(s: &mut Session, range: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Rangetype, range, |r| r.oid(rng::RNGMULTITYPID))
}

/// The range of a multirange.
pub fn get_multirange_range(s: &mut Session, multirange: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Rangemultirange, multirange, |r| r.oid(rng::RNGTYPID))
}

fn transform(
    s: &mut Session,
    type_oid: Oid,
    language: Oid,
    types: &[Oid],
    column: i16,
) -> SqlResult<Oid> {
    if !types.contains(&type_oid) {
        return Ok(Oid::INVALID);
    }
    let row = s.lookup(CacheId::Trftypelang, &[type_oid.into(), language.into()])?;
    row.map_or(Ok(Oid::INVALID), |r| r.oid(column))
}

/// The function that takes a type to a language, if it is one of the types to transform.
pub fn get_transform_fromsql(
    s: &mut Session,
    type_oid: Oid,
    language: Oid,
    types: &[Oid],
) -> SqlResult<Oid> {
    transform(s, type_oid, language, types, pg_transform::TRFFROMSQL)
}

/// The function that brings a type back.
pub fn get_transform_tosql(
    s: &mut Session,
    type_oid: Oid,
    language: Oid,
    types: &[Oid],
) -> SqlResult<Oid> {
    transform(s, type_oid, language, types, pg_transform::TRFTOSQL)
}

/// A publication by its name.
pub fn get_publication_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let oid = get_oid(s, CacheId::Publicationname, &[name.into()])?;
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    Err(SqlError::new(states::UNDEFINED_OBJECT, format!("publication \"{name}\" does not exist")))
}

/// A subscription by its name, in the database of the session.
pub fn get_subscription_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let keys = [s.database.into(), name.into()];
    let oid = get_oid(s, CacheId::Subscriptionname, &keys)?;
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    Err(SqlError::new(states::UNDEFINED_OBJECT, format!("subscription \"{name}\" does not exist")))
}
