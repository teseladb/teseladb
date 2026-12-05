//! The introspection of the BI tools (025 FR-024, FR-072, FR-079, contracts/bi-wire.md, "Introspección").
//!
//! `information_schema` and the protocol's catalogue are read-only tables computed from the cluster's catalogue
//! with what the user can list: a database of TeselaDB is a schema whose tables are its collections and views; the
//! databases are only those of the user's tenant; the list of roles has only the user; the settings are only the
//! session's variables. The tables are made for each statement that names them and registered in its catalogue
//! (`pg_catalog` is also found without its schema, as the protocol's tools write it).

mod functions;
mod information_schema;
mod pg_catalog;
pub mod pg_types;
pub mod syntax;
pub mod table;
pub mod values;

use std::rc::Rc;

pub use functions::{SessionFacts, functions};
use teseladb_bson::{Document, Value, extjson};
use teseladb_columns::array::RecordBatch;
use teseladb_columns::datatypes::{Schema, SchemaRef};
use teseladb_meta::catalog::Catalog;

use crate::catalog::{Lookup, StatementCatalog, TableName, look_up};
use crate::schema::{SchemaError, Source, SqlSchema};
use crate::vars::Vars;

/// The schema of the protocol's catalogue.
pub const PG_CATALOG: &str = "pg_catalog";

/// The schema of the standard's catalogue.
pub const INFORMATION_SCHEMA: &str = "information_schema";

/// What a relation of a database is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelationKind {
    /// A collection.
    Table,
    /// A view, with its definition: the collection it is on and its pipeline.
    View {
        /// Its definition as text.
        definition: String,
    },
}

/// A collection or a view the user can list.
#[derive(Debug, Clone)]
pub struct Relation {
    /// Its name.
    pub name: String,
    /// What it is.
    pub kind: RelationKind,
    /// Its table's schema (`_id` first, `_doc` last).
    pub schema: SchemaRef,
}

/// A database the user can list, with its relations.
#[derive(Debug, Clone)]
pub struct VisibleDatabase {
    /// Its name.
    pub name: String,
    /// Its collections and views, by name.
    pub relations: Vec<Relation>,
}

/// What a session's user can list.
#[derive(Debug, Clone)]
pub struct Visible {
    /// The user.
    pub user: String,
    /// The database the connection is on, as the protocol names it.
    pub current_database: String,
    /// The databases, by name.
    pub databases: Vec<VisibleDatabase>,
}

/// What `user` can list of `catalog`: the collections and views for which `can_list(database, collection)` holds,
/// which the node answers with the user's privileges and tenant. A collection without a schema record shows the
/// schema of its validator, or only `_id` and `_doc`.
pub fn visible(
    catalog: &Catalog,
    user: &str,
    current_database: &str,
    can_list: impl Fn(&str, &str) -> bool,
) -> Result<Visible, SchemaError> {
    visible_with(catalog, user, current_database, can_list, |_| Vec::new())
}

/// [`visible`], with the fields of each collection's vector indexes as `VECTOR(n)`: `vector_dimensions(collection)`
/// gives the path and the `numDimensions` of each `vector` field of the indexes of the collection of that identifier
/// ([`crate::schema::index_vector_dimensions`]), as a statement's table has them (026 FR-050).
pub fn visible_with(
    catalog: &Catalog,
    user: &str,
    current_database: &str,
    can_list: impl Fn(&str, &str) -> bool,
    vector_dimensions: impl Fn(u32) -> Vec<(String, i32)>,
) -> Result<Visible, SchemaError> {
    let mut databases: Vec<VisibleDatabase> = Vec::new();
    for (namespace, entry) in &catalog.collections {
        if !can_list(&namespace.db, &namespace.coll) {
            continue;
        }
        let name = TableName::new(namespace.db.as_str(), namespace.coll.as_str());
        let schema = match look_up(catalog, &name)? {
            Lookup::Found { schema, .. } | Lookup::Missing { validator: Some(schema), .. } => {
                schema
            }
            Lookup::Missing { validator: None, .. } | Lookup::NotFound => {
                SqlSchema::new(Vec::new(), Source::Sampled)
            }
        }
        .with_vector_dimensions(&vector_dimensions(entry.id));
        let relation = Relation {
            name: namespace.coll.clone(),
            kind: kind_of(&entry.options),
            schema: Rc::new(schema.table_schema()),
        };
        match databases.last_mut() {
            Some(database) if database.name == namespace.db => database.relations.push(relation),
            _ => databases
                .push(VisibleDatabase { name: namespace.db.clone(), relations: vec![relation] }),
        }
    }
    Ok(Visible { user: user.to_owned(), current_database: current_database.to_owned(), databases })
}

/// A view by its options (`viewOn` and `pipeline`), else a collection.
fn kind_of(options: &[u8]) -> RelationKind {
    let Ok(options) = Document::from_stored(options.to_vec()) else {
        return RelationKind::Table;
    };
    let Some(Value::String(on)) = options.get("viewOn") else {
        return RelationKind::Table;
    };
    let pipeline = options.get("pipeline").cloned().unwrap_or(Value::Array(Vec::new()));
    let doc = Document::new().with("viewOn", on.as_str()).with("pipeline", pipeline);
    // A view's options were stored as a document, so they write again: the empty definition is for a document over
    // the size of one, which the catalogue could not hold in the first place.
    let definition = doc
        .to_bytes()
        .ok()
        .and_then(|bytes| teseladb_bson::RawDoc::from_bytes(&bytes).ok().map(extjson::to_relaxed))
        .unwrap_or_default();
    RelationKind::View { definition }
}

/// A table of the introspection, with its rows.
#[derive(Debug, Clone)]
pub struct CatalogTable {
    /// Its name: the schema of the catalogue it is in and the table.
    pub name: TableName,
    /// Its rows.
    pub rows: RecordBatch,
}

/// Every table of the introspection for `visible` and the session's `vars`.
pub fn catalog_tables(visible: &Visible, vars: &Vars) -> Vec<CatalogTable> {
    let mut tables = information_schema::tables(visible);
    tables.extend(pg_catalog::tables(visible, vars));
    tables
}

/// Whether `schema` is one of the introspection's.
pub fn is_catalog_schema(schema: &str) -> bool {
    schema == PG_CATALOG || schema == INFORMATION_SCHEMA
}

/// `catalog` with the tables of the introspection, which the node reads from their rows, and its functions.
pub fn register(
    catalog: StatementCatalog,
    tables: &[CatalogTable],
    functions: Vec<Rc<teseladb_sqlplan::expr::ScalarUDF>>,
) -> StatementCatalog {
    let catalog = tables.iter().fold(catalog, |catalog, table| {
        catalog.with_table(table.name.clone(), &table.rows.schema())
    });
    functions.into_iter().fold(catalog, StatementCatalog::with_function)
}

/// The schema of a table made of `rows`.
pub fn schema_of(rows: &RecordBatch) -> Schema {
    rows.schema().as_ref().clone()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn options_that_are_not_bson_or_name_no_view_are_a_collection() {
        assert_eq!(kind_of(&[1, 2, 3]), RelationKind::Table);
        let capped = Document::new().with("capped", true).to_bytes().unwrap();
        assert_eq!(kind_of(&capped), RelationKind::Table);
        let view = Document::new().with("viewOn", "orders").to_bytes().unwrap();
        let RelationKind::View { definition } = kind_of(&view) else {
            panic!("a view expected");
        };
        assert!(definition.contains("\"viewOn\""), "{definition}");
        assert!(definition.contains("\"pipeline\""), "{definition}");
    }
}
