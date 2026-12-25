//! Where the tables are in the keys of the cluster (039, D-265): what the orders of the administration that name a table, an
//! index or a partition ask of the catalogs. Nothing here moves a row: the ranges and the zones are of who asks.

mod bounds;
mod covered;

use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_relname_relid};
use teseladb_rel_catalog::namespace::{
    get_namespace_oid, is_any_temp_namespace, split_identifiers,
};
use teseladb_rel_core::ids::{pg_class, pg_database};
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_store::online::alone;

use crate::guc;

pub use bounds::{Shape, bound, key_of, shapes};
pub use covered::{Covered, covered};

/// Gives a session of the node with nothing begun.
pub type Open<'a> = &'a mut dyn FnMut() -> SqlResult<Session>;

/// A table, an index or a partition with its database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The database.
    pub database: Oid,
    /// The relation.
    pub relation: Oid,
    /// Its kind, as in `pg_class`.
    pub kind: u8,
    /// Its whole name, with the quotes it needs.
    pub name: String,
}

impl Place {
    /// Whether its rows are in others, its partitions.
    pub fn is_partitioned(&self) -> bool {
        is_partitioned(self.kind)
    }
}

fn is_partitioned(kind: u8) -> bool {
    matches!(kind, pg_class::RELKIND_PARTITIONED_TABLE | pg_class::RELKIND_PARTITIONED_INDEX)
}

fn is_index(kind: u8) -> bool {
    matches!(kind, pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX)
}

fn wrong(message: String) -> SqlError {
    SqlError::new(states::WRONG_OBJECT_TYPE, message)
}

/// The database of a name.
fn database_of(s: &mut Session, name: &str) -> SqlResult<Oid> {
    let filter = [(pg_database::DATNAME, name.into())];
    let rows = s.catalog().scan(s, pg_database::DATABASE_RELATION_ID, &filter)?;
    match rows.first() {
        Some(row) => row.oid(pg_database::OID),
        None => {
            let message = format!("database \"{name}\" does not exist");
            Err(SqlError::new(states::UNDEFINED_DATABASE, message))
        }
    }
}

/// The databases of the cluster.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn databases(open: Open<'_>) -> SqlResult<Vec<Oid>> {
    let mut s = inside(open, Oid::INVALID)?;
    alone(&mut s, |s| {
        let rows = s.catalog().scan(s, pg_database::DATABASE_RELATION_ID, &[])?;
        rows.iter().map(|row| row.oid(pg_database::OID)).collect()
    })
}

/// The version of the catalogs that a session reads: while it is the same, so are the keys of the tables.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn version(s: &mut Session) -> SqlResult<u64> {
    alone(s, |s| Ok(s.catalog().version(s)))
}

/// A session in a database.
///
/// # Errors
///
/// The settings of the cluster cannot be read.
pub fn inside(open: Open<'_>, database: Oid) -> SqlResult<Session> {
    let mut s = open()?;
    s.database = database;
    guc::start_cluster(&mut s)?;
    Ok(s)
}

/// The table, the index or the partition of a name written `database.schema.name`, with the quotes of SQL, and a session in
/// its database.
///
/// # Errors
///
/// The name is not of one, or the catalogs cannot be read.
pub fn find(open: Open<'_>, name: &str) -> SqlResult<(Session, Place)> {
    let parts = split_identifiers(name, '.').unwrap_or_default();
    let Ok([database, schema, relation]) = <[String; 3]>::try_from(parts) else {
        let message = format!("not the name of a table: {name} (it is database.schema.name)");
        return Err(SqlError::new(states::INVALID_NAME, message));
    };
    let mut first = inside(open, Oid::INVALID)?;
    let oid = alone(&mut first, |s| database_of(s, &database))?;
    let mut s = inside(open, oid)?;
    let place = alone(&mut s, |s| {
        let namespace = get_namespace_oid(s, &schema, false)?;
        let found = get_relname_relid(s, &relation, namespace)?;
        if !found.is_valid() {
            let message = format!("relation \"{schema}.{relation}\" does not exist");
            return Err(SqlError::new(states::UNDEFINED_TABLE, message));
        }
        let kind = s.relation(found)?.kind;
        let keeps = matches!(kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW);
        if !keeps && !is_index(kind) && !is_partitioned(kind) {
            return Err(wrong(format!("\"{schema}.{relation}\" is not a table or an index")));
        }
        let name = [&database, &schema, &relation].map(|n| quote_identifier(s, n)).join(".");
        Ok(Place { database: oid, relation: found, kind, name })
    })?;
    Ok((s, place))
}

/// The whole name of a relation of the database of the session; `None` when it is not there any more.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn name_of(s: &mut Session, relation: Oid) -> SqlResult<Option<String>> {
    alone(s, |s| full_name(s, relation))
}

fn full_name(s: &mut Session, relation: Oid) -> SqlResult<Option<String>> {
    use teseladb_rel_catalog::lsyscache::{get_class, get_database_name};
    let Some(class) = get_class(s, relation)? else { return Ok(None) };
    let database = s.database;
    let database = get_database_name(s, database)?.unwrap_or_default();
    let schema = get_namespace_name(s, class.relnamespace)?.unwrap_or_default();
    Ok(Some([&database, &schema, &class.relname].map(|n| quote_identifier(s, n)).join(".")))
}

/// Fails for what cannot have a zone: the catalogs, which every node reads; the tables of a session; and an index whose
/// entries are the rows of its table, which go with all the table has.
///
/// # Errors
///
/// It cannot, or the catalogs cannot be read.
pub fn check_zone(s: &mut Session, place: &Place) -> SqlResult<()> {
    let Place { relation, kind, name, .. } = place;
    if *relation < Oid::FIRST_NORMAL {
        return Err(wrong(format!("{name} is a catalog, which is in the whole cluster")));
    }
    alone(s, |s| {
        let rel = s.relation(*relation)?;
        if is_any_temp_namespace(s, rel.namespace)? {
            return Err(wrong(format!("{name} is a temporary table, which goes with its session")));
        }
        if is_index(*kind) && covered::has_the_rows(s, *relation)? {
            let message = "are the rows of its table: set the zone of the table";
            return Err(wrong(format!("the entries of {name} {message}")));
        }
        Ok(())
    })
}
