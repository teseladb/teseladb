//! The objects whose name is unique in a schema, whatever their kind.

use teseladb_rel_core::ids::{
    pg_class, pg_collation, pg_conversion, pg_opclass, pg_operator, pg_opfamily, pg_proc, pg_type,
};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Node;

use super::{
    is_temp_namespace, lookup_explicit_namespace, name_list_to_string, path, qualified_name,
};
use crate::known::PG_CATALOG_NAMESPACE;
use crate::lsyscache::get_oid;
use crate::object::property;

/// The number of UTF-8, the only encoding of the databases, and its name.
const ENCODING: i32 = 6;
const ENCODING_NAME: &str = "UTF8";
/// The number of the collations that are for every encoding.
const ANY_ENCODING: i32 = -1;

/// The cache of the names of a catalog and the column of their schema.
fn named(catalog: Oid) -> SqlResult<(CacheId, i16)> {
    // The names of these are not enough to tell one from another.
    let own = match catalog {
        pg_proc::PROCEDURE_RELATION_ID => Some(CacheId::Procnameargsnsp),
        pg_operator::OPERATOR_RELATION_ID => Some(CacheId::Opernamensp),
        pg_collation::COLLATION_RELATION_ID => Some(CacheId::Collnameencnsp),
        pg_opclass::OPERATOR_CLASS_RELATION_ID => Some(CacheId::Claamnamensp),
        pg_opfamily::OPERATOR_FAMILY_RELATION_ID => Some(CacheId::Opfamilyamnamensp),
        _ => None,
    };
    property(catalog).and_then(|p| Some((own.or(p.name_cache)?, p.namespace_column()?))).ok_or_else(
        || SqlError::internal(format!("the catalog {catalog} has no names in a schema")),
    )
}

/// Whether the temporary schema is searched for the names of a catalog without being named.
fn searches_temp(catalog: Oid) -> bool {
    matches!(catalog, pg_class::RELATION_RELATION_ID | pg_type::TYPE_RELATION_ID)
}

/// Whether an object is what its name alone stands for. Fails when there is no such object.
pub fn is_visible(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<bool> {
    let name = property(catalog).map_or("object", |p| p.name);
    is_visible_or_missing(s, catalog, object)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for {name} {object}")))
}

/// The same, or `None` when there is no such object.
pub fn is_visible_or_missing(
    s: &mut Session,
    catalog: Oid,
    object: Oid,
) -> SqlResult<Option<bool>> {
    let (cache, schema_column) = named(catalog)?;
    let Some(row) = crate::syscache::object_row(s, catalog, object)? else { return Ok(None) };
    let own = row.oid(schema_column)?;
    let path = path::active(s)?;
    // Most are of the system, and its schema is always searched.
    if own != PG_CATALOG_NAMESPACE && !path.schemas.contains(&own) {
        return Ok(Some(false));
    }
    for schema in &path.schemas {
        if is_temp_namespace(s, *schema) && !searches_temp(catalog) {
            continue;
        }
        if catalog == pg_collation::COLLATION_RELATION_ID {
            let found = collation(s, row.str(pg_collation::COLLNAME)?, *schema)?;
            if found.is_valid() {
                return Ok(Some(found == object));
            }
            continue;
        }
        if *schema == own {
            return Ok(Some(true));
        }
        if s.lookup(cache, &keys(&row, cache, schema_column, *schema)?)?.is_some() {
            return Ok(Some(false));
        }
    }
    Ok(Some(false))
}

/// The keys of an object with the same name, and the same arguments if it has them, in another schema.
fn keys(row: &Row, cache: CacheId, schema_column: i16, schema: Oid) -> SqlResult<Vec<Datum>> {
    let (_, _, columns) = cache.info();
    let key = |c: &i16| if *c == schema_column { Ok(schema.into()) } else { row.need(*c).cloned() };
    columns.iter().map(key).collect()
}

fn collation(s: &mut Session, name: &str, schema: Oid) -> SqlResult<Oid> {
    for encoding in [ENCODING, ANY_ENCODING] {
        let keys = [name.into(), encoding.into(), schema.into()];
        let oid = get_oid(s, CacheId::Collnameencnsp, &keys)?;
        if oid.is_valid() {
            return Ok(oid);
        }
    }
    Ok(Oid::INVALID)
}

fn in_schema(
    s: &mut Session,
    catalog: Oid,
    before: &[Datum],
    name: &str,
    schema: Oid,
) -> SqlResult<Oid> {
    if catalog == pg_collation::COLLATION_RELATION_ID {
        return collation(s, name, schema);
    }
    let (cache, _) = named(catalog)?;
    let keys = [before, &[name.into(), schema.into()]].concat();
    get_oid(s, cache, &keys)
}

/// The first object of the path with a name, or the invalid identifier. `before` are the keys that go before the name: the
/// access method of a class or of a family.
pub fn find_in_path(s: &mut Session, catalog: Oid, before: &[Datum], name: &str) -> SqlResult<Oid> {
    for schema in &path::active(s)?.schemas {
        if is_temp_namespace(s, *schema) && !searches_temp(catalog) {
            continue;
        }
        let oid = in_schema(s, catalog, before, name, *schema)?;
        if oid.is_valid() {
            return Ok(oid);
        }
    }
    Ok(Oid::INVALID)
}

/// A collation, a conversion, a statistics object or an object of text search by its name.
pub fn by_name(s: &mut Session, catalog: Oid, names: &[Node], missing_ok: bool) -> SqlResult<Oid> {
    let name = qualified_name(s, names)?;
    let oid = match &name.schema {
        Some(schema) => {
            let schema = lookup_explicit_namespace(s, schema, missing_ok)?;
            if !schema.is_valid() {
                return Ok(Oid::INVALID);
            }
            in_schema(s, catalog, &[], &name.name, schema)?
        }
        None => find_in_path(s, catalog, &[], &name.name)?,
    };
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    let name = name_list_to_string(names);
    let text = if catalog == pg_collation::COLLATION_RELATION_ID {
        format!("collation \"{name}\" for encoding \"{ENCODING_NAME}\" does not exist")
    } else {
        let noun = match property(catalog).map_or("object", |p| p.name) {
            "extended statistics" => "statistics object",
            noun => noun,
        };
        format!("{noun} \"{name}\" does not exist")
    };
    Err(SqlError::new(states::UNDEFINED_OBJECT, text))
}

/// The function that goes from an encoding to another by default, of the first schema of the path that has one.
pub fn find_default_conversion(s: &mut Session, from: i32, to: i32) -> SqlResult<Oid> {
    for schema in &path::active(s)?.schemas {
        if is_temp_namespace(s, *schema) {
            continue;
        }
        let keys = [(*schema).into(), from.into(), to.into()];
        for row in s.catalog().list(s, CacheId::Condefault, &keys)? {
            if row.bool(pg_conversion::CONDEFAULT)? {
                return row.oid(pg_conversion::CONPROC);
            }
        }
    }
    Ok(Oid::INVALID)
}
