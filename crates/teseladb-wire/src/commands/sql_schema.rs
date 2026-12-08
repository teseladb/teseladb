//! `sqlSetSchema`, `sqlGetSchema` and `sqlGenerateSchema` (025 FR-019, FR-024, FR-038, `contracts/sql-command.md`):
//! the commands that declare, read and sample the SQL schema of a collection, with the names and the shape of those
//! of the original's SQL interface, the schema written as a `jsonSchema` with `bsonType`.
//!
//! Each checks its privilege itself before it resolves a name, as the `sql` command does: `collMod` to declare a
//! schema or to keep a generated one, `find` to read or generate one. Each namespace of `sqlGenerateSchema` takes a
//! place of the node's queue of statements while it is sampled.

use std::collections::BTreeMap;

use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Target};
use teseladb_bson::{Document, Value};
use teseladb_meta::catalog::{CollectionEntry, Namespace};
use teseladb_meta::sql_schema::{SqlSchemaRecord, SqlSchemaSource};
use teseladb_sql::catalog::{record_of, schema_of};
use teseladb_sql::infer::sample_schema;
use teseladb_sql::schema::{SchemaError, Source, SqlSchema};

use super::server_params::SqlParams;
use super::sql::{is_current, record_schema, sample_of, schema_request};
use super::{Backend, Ctx, args, lock};
use crate::error::{
    BAD_VALUE, COMMAND_NOT_FOUND, COMMAND_NOT_SUPPORTED, CommandError, INTERNAL_ERROR,
    NAMESPACE_NOT_FOUND, TYPE_MISMATCH, UNAUTHORIZED,
};

/// Declares the schema of a collection, or takes the declared one away.
pub const SQL_SET_SCHEMA: &str = "sqlSetSchema";
/// Reads the schema of a collection.
pub const SQL_GET_SCHEMA: &str = "sqlGetSchema";
/// Samples the schemas of namespaces, and keeps them with `setSchemas`.
pub const SQL_GENERATE_SCHEMA: &str = "sqlGenerateSchema";
/// The version of the shape of `schema` in the answers: that of the original's interface.
const SCHEMA_FORMAT_VERSION: i32 = 1;
/// The database `sqlGenerateSchema` runs on.
const ADMIN: &str = "admin";
/// The field of a namespace of `sqlGenerateSchema` with `setSchemas` whose schema declared with `sqlSetSchema` was
/// kept: the sample is answered, not recorded.
const DECLARED_KEPT: &str = "declaredSchemaKept";

/// The node's SQL parameters, once the commands may run: 59 with `sqlEnabled` off, 115 while a node of the cluster
/// does not read the records of the SQL (FR-056).
fn enabled<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    name: &str,
) -> Result<SqlParams, CommandError> {
    let params = lock(ctx.shared).params.sql;
    if !params.enabled {
        return Err(CommandError::new(COMMAND_NOT_FOUND, format!("no such command: '{name}'")));
    }
    if !ctx.backend.sql_frames() {
        return Err(CommandError::new(
            COMMAND_NOT_SUPPORTED,
            format!("{name} runs once every node of the cluster runs a version with the SQL"),
        ));
    }
    Ok(params)
}

/// 13 unless the command's user may do `action` on collection `collection` of `database`; a node that authorizes
/// refuses a connection without a user.
fn require<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    name: &str,
    (database, collection): (&str, &str),
    action: ActionType,
) -> Result<(), CommandError> {
    let Some(privileges) = ctx.backend.privileges() else { return Ok(()) };
    if ctx.backend.authenticated_user().is_none() {
        return Err(CommandError::new(
            UNAUTHORIZED,
            format!("command {name} requires authentication"),
        ));
    }
    if authz::allows(&privileges, &Target::collection(database, collection), action) {
        return Ok(());
    }
    Err(CommandError::new(
        UNAUTHORIZED,
        format!("not authorized on {database} to execute command {{ {name}: ... }}"),
    ))
}

/// The collection the command's first field names in its database, after `action` on it is checked: 26 when none.
fn named_collection<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    name: &str,
    action: ActionType,
) -> Result<CollectionEntry, CommandError> {
    let Value::String(collection) = ctx.first().clone() else {
        return Err(CommandError::new(
            TYPE_MISMATCH,
            format!("{name} takes the name of a collection"),
        ));
    };
    let database = ctx.db.to_owned();
    require(ctx, name, (database.as_str(), collection.as_str()), action)?;
    entry_of(ctx, &database, &collection)
}

/// Collection `collection` of `database`: 26 when it does not exist.
fn entry_of<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    database: &str,
    collection: &str,
) -> Result<CollectionEntry, CommandError> {
    let ns = Namespace { db: database.to_owned(), coll: collection.to_owned() };
    ctx.backend.collection(&ns)?.ok_or_else(|| {
        CommandError::new(
            NAMESPACE_NOT_FOUND,
            format!("namespace {database}.{collection} not found"),
        )
    })
}

fn bad(e: &SchemaError) -> CommandError {
    CommandError::new(BAD_VALUE, e.to_string())
}

/// `{ version: 1, jsonSchema }` of a record.
fn schema_document(record: &SqlSchemaRecord) -> Result<Document, CommandError> {
    let json_schema = Document::from_stored(record.json_schema.clone()).map_err(|e| {
        CommandError::new(INTERNAL_ERROR, format!("a schema record is not BSON: {e:?}"))
    })?;
    Ok(Document::new().with("version", SCHEMA_FORMAT_VERSION).with("jsonSchema", json_schema))
}

/// `sqlSetSchema`: `schema` with its `jsonSchema` becomes the collection's declared schema, checked against the table
/// of types (an unknown `bsonType` answers `BadValue`); an empty `schema` takes the declared one away, and the
/// validator's or a sample's comes back.
///
/// # Errors
///
/// 13 without `collMod` on the collection, 26 when it does not exist, 2 for a schema outside the table of types.
pub fn sql_set_schema<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    enabled(ctx, SQL_SET_SCHEMA)?;
    let entry = named_collection(ctx, SQL_SET_SCHEMA, ActionType::CollMod)?;
    let record = match ctx.cmd.get("schema") {
        Some(Value::Document(schema)) if schema.is_empty() => None,
        Some(Value::Document(schema)) => Some(declared_record(schema)?),
        Some(_) => return Err(CommandError::new(TYPE_MISMATCH, "schema must be an object")),
        None => return Err(CommandError::new(BAD_VALUE, "sqlSetSchema takes a schema")),
    };
    let expected_version = ctx.backend.sql_schema(entry.id).map_or(0, |e| e.version);
    // Each declaration is its own change: a request of its own, not that of the statements' proposals.
    let request = ctx.backend.random();
    ctx.backend.propose_sql_schema(entry.id, expected_version, record, request)?;
    Ok(Document::new().with("ok", 1.0))
}

/// The option of `create`, and of a collection's options in `listCollections`, with its declared schema
/// `{ version: 1, jsonSchema }` (decision of 30-11-2026): the reference dump tool keeps a collection's listed options
/// and the reference restore tool gives them to `create`, so a declared schema goes through a dump.
pub const SQL_SCHEMA_OPTION: &str = "sqlSchema";

/// What `listCollections` shows of collection `id`'s SQL schema: the declared one, as `sqlSetSchema` took it; none
/// for a schema of the validator or of a sample, which the restored collection computes again.
pub fn listed_schema<B: Backend + ?Sized>(backend: &mut B, id: u32) -> Option<Document> {
    let record = backend.sql_schema(id)?.schema?;
    if record.source != SqlSchemaSource::Declared {
        return None;
    }
    schema_document(&record).ok()
}

/// The declared schema `create`'s [`SQL_SCHEMA_OPTION`] `given` asks for, checked as `sqlSetSchema` checks it, before
/// the collection is created: `None` for `null` or an empty document, which declare nothing. The privilege
/// (`collMod`) is the command's rule's.
///
/// # Errors
///
/// What `sqlSetSchema` answers: 59 with `sqlEnabled` off, 115 while a node does not read the SQL's records, 14 for
/// another type and 2 for a schema outside the table of types.
pub fn create_schema<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    given: &Value,
) -> Result<Option<SqlSchemaRecord>, CommandError> {
    let schema = match given {
        Value::Null => return Ok(None),
        Value::Document(d) if d.is_empty() => return Ok(None),
        Value::Document(d) => d,
        _ => return Err(CommandError::new(TYPE_MISMATCH, "sqlSchema must be an object")),
    };
    enabled(ctx, SQL_SET_SCHEMA)?;
    declared_record(schema).map(Some)
}

/// Declares `record` as the schema of collection `id`, which `create` has just made: its first version.
///
/// # Errors
///
/// What proposing the record gives.
pub fn declare_created<B: Backend + ?Sized>(
    backend: &mut B,
    id: u32,
    record: SqlSchemaRecord,
) -> Result<(), CommandError> {
    let request = backend.random();
    let expected_version = backend.sql_schema(id).map_or(0, |e| e.version);
    backend.propose_sql_schema(id, expected_version, Some(record), request)
}

/// The record of a declared `schema`: `{ version: 1, jsonSchema }`.
fn declared_record(schema: &Document) -> Result<SqlSchemaRecord, CommandError> {
    let version_one = match schema.get("version") {
        None => true,
        Some(Value::Int32(v)) => *v == SCHEMA_FORMAT_VERSION,
        Some(Value::Int64(v)) => *v == i64::from(SCHEMA_FORMAT_VERSION),
        Some(Value::Double(v)) => *v == f64::from(SCHEMA_FORMAT_VERSION),
        Some(_) => false,
    };
    if !version_one {
        return Err(CommandError::new(BAD_VALUE, "schema.version must be 1"));
    }
    let Some(Value::Document(json_schema)) = schema.get("jsonSchema") else {
        return Err(CommandError::new(BAD_VALUE, "schema.jsonSchema must be an object"));
    };
    let declared =
        SqlSchema::from_json_schema(json_schema, Source::Declared).map_err(|e| bad(&e))?;
    record_of(&declared).map_err(|e| bad(&e))
}

/// `sqlGetSchema`: the collection's schema with where it came from. A collection without a record gets it as a
/// statement would: from its validator or a sample, proposed once (FR-019).
///
/// # Errors
///
/// 13 without `find` on the collection, 26 when it does not exist.
pub fn sql_get_schema<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let params = enabled(ctx, SQL_GET_SCHEMA)?;
    let entry = named_collection(ctx, SQL_GET_SCHEMA, ActionType::Find)?;
    let found = ctx.backend.sql_schema(entry.id);
    let kept = found.clone().filter(|e| is_current(Some(e)));
    let schema_entry = match kept {
        Some(kept) => kept,
        None => {
            // A validator's schema takes `_id` and the fields it does not type from a sample too (F015).
            let concern = args::read_concern(ctx.cmd, SQL_GET_SCHEMA)?;
            let n = usize::try_from(params.schema_sample_size).unwrap_or(usize::MAX);
            let sample = sample_of(ctx, &entry, n, concern)?;
            record_schema(ctx, &entry, found, &sample)?.ok_or_else(|| {
                CommandError::new(INTERNAL_ERROR, "the collection has no schema record")
            })?
        }
    };
    let record = schema_entry
        .schema
        .ok_or_else(|| CommandError::new(INTERNAL_ERROR, "the collection has no schema record"))?;
    let schema = schema_of(&record, schema_entry.version).map_err(|e| bad(&e))?;
    let description = match schema.source {
        Source::Declared => "declared with sqlSetSchema".to_owned(),
        Source::Validator => {
            "taken from the $jsonSchema of the collection's validator, with _id and the \
                              fields it gives no bsonType sampled from the collection's documents"
                .to_owned()
        }
        Source::Sampled => match schema.sampled_at {
            Some(at) => {
                format!("sampled from the collection's documents at {at} ms since the epoch")
            }
            None => "sampled from the collection's documents".to_owned(),
        },
    };
    Ok(Document::new()
        .with("ok", 1.0)
        .with("metadata", Document::new().with("description", description))
        .with("schema", schema_document(&record)?)
        .with("source", schema.source.name()))
}

/// The collections `sampleNamespaces` names, by database and name: `db.coll`, or `db.*` for every collection of
/// `db` but those of the system.
fn sampled_namespaces<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
) -> Result<BTreeMap<String, BTreeMap<String, CollectionEntry>>, CommandError> {
    let Some(Value::Array(patterns)) = ctx.cmd.get("sampleNamespaces").cloned() else {
        return Err(CommandError::new(
            TYPE_MISMATCH,
            "sampleNamespaces must be an array of namespaces",
        ));
    };
    let mut out: BTreeMap<String, BTreeMap<String, CollectionEntry>> = BTreeMap::new();
    let mut every: Option<Vec<(Namespace, CollectionEntry)>> = None;
    for pattern in patterns {
        let Value::String(pattern) = pattern else {
            return Err(CommandError::new(TYPE_MISMATCH, "a namespace must be a string"));
        };
        let Some((database, collection)) = pattern.split_once('.') else {
            return Err(CommandError::new(BAD_VALUE, format!("'{pattern}' is not a namespace")));
        };
        if collection == "*" {
            if every.is_none() {
                every = Some(ctx.backend.collections()?);
            }
            for (ns, entry) in every.iter().flatten() {
                if ns.db == database && !ns.coll.starts_with("system.") {
                    out.entry(ns.db.clone()).or_default().insert(ns.coll.clone(), entry.clone());
                }
            }
        } else {
            let entry = entry_of(ctx, database, collection)?;
            out.entry(database.to_owned()).or_default().insert(collection.to_owned(), entry);
        }
    }
    Ok(out)
}

/// `sqlGenerateSchema` on `admin`: the schema a sample of `sampleSize` documents (`sqlSchemaSampleSize` without it)
/// gives each namespace of `sampleNamespaces`, each sampled in a place of the node's queue of statements (FR-038);
/// with `setSchemas`, each kept as the collection's sampled schema, its version one more.
///
/// # Errors
///
/// 13 on another database or without the privilege on a namespace (`collMod` with `setSchemas`, `find` without), 26
/// for a named collection that does not exist.
pub fn sql_generate_schema<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
) -> Result<Document, CommandError> {
    let params = enabled(ctx, SQL_GENERATE_SCHEMA)?;
    if ctx.db != ADMIN {
        return Err(CommandError::new(
            UNAUTHORIZED,
            format!("{SQL_GENERATE_SCHEMA} may only be run against the admin database."),
        ));
    }
    let set = matches!(ctx.cmd.get("setSchemas"), Some(Value::Boolean(true)));
    let size = match ctx.cmd.get("sampleSize") {
        None => usize::try_from(params.schema_sample_size).unwrap_or(usize::MAX),
        Some(Value::Int32(n)) if *n > 0 => usize::try_from(*n).unwrap_or(usize::MAX),
        Some(Value::Int64(n)) if *n > 0 => usize::try_from(*n).unwrap_or(usize::MAX),
        Some(_) => {
            return Err(CommandError::new(BAD_VALUE, "sampleSize must be a positive integer"));
        }
    };
    let concern = args::read_concern(ctx.cmd, SQL_GENERATE_SCHEMA)?;
    let namespaces = sampled_namespaces(ctx)?;
    let action = if set { ActionType::CollMod } else { ActionType::Find };
    // Every namespace is authorized before any is read.
    for (database, collections) in &namespaces {
        for collection in collections.keys() {
            require(ctx, SQL_GENERATE_SCHEMA, (database.as_str(), collection.as_str()), action)?;
        }
    }
    let mut schemas = Vec::with_capacity(namespaces.len());
    for (database, collections) in namespaces {
        let mut generated = Vec::with_capacity(collections.len());
        for (collection, entry) in collections {
            let (record, declared_kept) = generate(ctx, &entry, (size, concern), set, &params)?;
            let mut namespace =
                Document::new().with("name", collection).with("schema", schema_document(&record)?);
            if declared_kept {
                namespace = namespace.with(DECLARED_KEPT, true);
            }
            generated.push(Value::Document(namespace));
        }
        schemas.push(Value::Document(
            Document::new().with("databaseName", database).with("namespaces", generated),
        ));
    }
    Ok(Document::new().with("ok", 1.0).with("schemas", schemas))
}

/// The sampled schema of `entry`, taken in a place of the queue, kept with `set` unless the collection has a schema
/// declared with `sqlSetSchema`, which a sample never replaces; and whether that declared schema was kept.
fn generate<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    entry: &CollectionEntry,
    (size, concern): (usize, teseladb_range::read::ReadConcern),
    set: bool,
    params: &SqlParams,
) -> Result<(SqlSchemaRecord, bool), CommandError> {
    let _place = ctx.backend.sql_place(params)?;
    let documents = sample_of(ctx, entry, size, concern)?
        .into_iter()
        .map(Document::from_stored)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            CommandError::new(BAD_VALUE, format!("a stored document is not BSON: {e:?}"))
        })?;
    let sampled =
        SqlSchema { sampled_at: Some(ctx.backend.wall_ms()), ..sample_schema(&documents) };
    let record = record_of(&sampled).map_err(|e| bad(&e))?;
    if !set {
        return Ok((record, false));
    }
    let found = ctx.backend.sql_schema(entry.id);
    let declared = found
        .as_ref()
        .and_then(|e| e.schema.as_ref())
        .is_some_and(|kept| kept.source == SqlSchemaSource::Declared);
    if declared {
        return Ok((record, true));
    }
    let expected_version = found.map_or(0, |e| e.version);
    let request = schema_request(entry.id, expected_version);
    ctx.backend.propose_sql_schema(entry.id, expected_version, Some(record.clone()), request)?;
    Ok((record, false))
}
