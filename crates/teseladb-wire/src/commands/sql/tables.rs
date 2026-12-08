//! The tables of a statement of the `sql` command: who may read or list them (FR-024, FR-072), each table resolved
//! with its catalogue entry, its schema and where its rows come from, and the schema of a collection without a record
//! proposed from its validator or a sample of its documents (FR-019).

use super::*;
use crate::commands::kinds::kind_of;
use teseladb_meta::collection_types::CollectionKind;

/// Whether a user with `privileges` may read table `name` (`find`, FR-024); every table without authorization.
pub(super) fn may_find(privileges: Option<&[Privilege]>, name: &TableName) -> bool {
    let target = Target::collection(&name.database, &name.collection);
    privileges.is_none_or(|p| authz::allows(p, &target, ActionType::Find))
}

/// Whether a user with `privileges` can list collection `collection` of `database` (FR-024, FR-072): with
/// `listCollections` on the database or any privilege on the collection, as `listCollections` with
/// `authorizedCollections` shows it; every collection without authorization.
pub fn can_list(privileges: Option<&[Privilege]>, database: &str, collection: &str) -> bool {
    privileges.is_none_or(|p| {
        authz::allows(p, &Target::database(database), ActionType::ListCollections)
            || p.iter().any(|x| x.resource.covers(&Target::collection(database, collection)))
    })
}

/// What the command's user can list of the cluster's catalogue, for the tables of the introspection and `SHOW`: each
/// collection with the fields of its vector indexes as `VECTOR(n)`, as a statement's table has them (026 FR-050).
pub(super) fn visible_of<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    privileges: Option<&[Privilege]>,
) -> Result<Visible, CommandError> {
    let mut catalog = teseladb_meta::catalog::Catalog::default();
    let mut dimensions: BTreeMap<u32, Vec<(String, i32)>> = BTreeMap::new();
    for (namespace, entry) in ctx.backend.collections()? {
        if namespace.coll.starts_with("system.") {
            continue;
        }
        if let Some(schema) = ctx.backend.sql_schema(entry.id) {
            catalog.sql_schemas.insert(entry.id, schema);
        }
        if can_list(privileges, &namespace.db, &namespace.coll) {
            dimensions.insert(entry.id, vector_fields(ctx, entry.id)?.0);
        }
        catalog.collections.insert(namespace, entry);
    }
    let user = ctx.backend.authenticated_user().map(|u| u.user).unwrap_or_default();
    let of = |collection: u32| dimensions.get(&collection).cloned().unwrap_or_default();
    visible_with(&catalog, &user, ctx.db, |db, coll| can_list(privileges, db, coll), of)
        .map_err(|e| CommandError::new(BAD_VALUE, e.to_string()))
}

/// The table `name` of a statement: its catalogue entry, its kept schema or a sample of its documents, and where its
/// rows come from. With `snapshot`, the backend gives no reader of its own and the documents are read now.
pub(super) fn table_of_statement<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    name: TableName,
    sample: usize,
    concern: ReadConcern,
    snapshot: Option<&mut scan::Snapshot>,
) -> Result<SqlTable, CommandError> {
    let ns = Namespace { db: name.database.clone(), coll: name.collection.clone() };
    let Some(entry) = ctx.backend.collection(&ns)? else {
        // The planner's text for a table it does not find, so the statement's error is the same whichever step
        // finds the table missing.
        return Err(CommandError::new(
            NAMESPACE_NOT_FOUND,
            SqlError::Plan(format!("table '{}' not found", name.namespace())).to_string(),
        ));
    };
    // A collection with released windows is read like any other: the fragments over its ranges read the files the
    // statement's mark takes beside the local documents (FR-064), and the backend's own reads are the union the MQL
    // reads use.
    let schema = ctx.backend.sql_schema(entry.id);
    let kept = is_current(schema.as_ref());
    let (vectors, vector_indexes) = vector_fields(ctx, entry.id)?;
    // A view's rows are those of its pipeline over its source (F016), and a time series' are its measurements: both
    // are read here, at the statement's mark.
    let is_view = matches!(kind_of(&entry)?, CollectionKind::View { .. });
    if is_view || super::super::query::reads_measurements(&entry, ctx.cmd)? {
        pin_statement_mark(ctx.backend);
        let documents = match is_view {
            true => view_rows(ctx, &ns, None, concern)?.unwrap_or_default(),
            false => measurements(ctx, &entry, concern)?,
        };
        let sample: Vec<Vec<u8>> =
            if kept { Vec::new() } else { documents.iter().take(sample).cloned().collect() };
        let schema = if kept { schema } else { record_schema(ctx, &entry, schema, &sample)? };
        let data = TableData::Documents(documents);
        return Ok(SqlTable {
            name,
            collection: entry.id,
            schema,
            sample,
            vectors,
            vector_indexes,
            data,
        });
    }
    let (start, end) = super::super::query::documents_of(&entry);
    let sample: Vec<Vec<u8>> = match kept {
        true => Vec::new(),
        false => ctx
            .backend
            .scan(&start, &end, sample, concern)?
            .into_iter()
            .map(|(_, stored)| teseladb_keys::stored::strip(stored))
            .collect(),
    };
    let schema = if kept { schema } else { record_schema(ctx, &entry, schema, &sample)? };
    // The command's backend reads the collection's own span in each of its partitions (D-186): a span of one
    // partition given to it is the collection's again, and the snapshot held each document once per partition.
    if let Some(snapshot) = snapshot {
        snapshot.read_from(ctx.backend, &[(start.clone(), end.clone())], concern)?;
    }
    let spans = super::super::partition_spans(ctx.backend, &start, &end)
        .unwrap_or_else(|| vec![(start, end)]);
    let fields = ctx.backend.field_numbers(entry.id);
    let data = TableData::Spans { spans, fields };
    Ok(SqlTable { name, collection: entry.id, schema, sample, vectors, vector_indexes, data })
}

/// Every measurement of time series `entry`, unpacked, as BSON.
fn measurements<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    entry: &teseladb_meta::catalog::CollectionEntry,
    concern: ReadConcern,
) -> Result<Vec<Vec<u8>>, CommandError> {
    let mut documents = Vec::new();
    super::super::query::for_each_doc(
        ctx.backend,
        (entry, ctx.cmd),
        &Document::new(),
        None,
        None,
        concern,
        |_, bytes| {
            documents.push(bytes.to_vec());
            Ok(true)
        },
    )?;
    Ok(documents)
}

/// The vector fields of the `vectorSearch` indexes of collection `collection`: the path and the dimensions of each
/// (026 FR-050), the fields SQL reads as `VECTOR(n)`, and the searches the `READY` ones offer an order by a distance
/// (026 FR-053). A definition that is not BSON gives none.
fn vector_fields<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    collection: u32,
) -> Result<(Vec<(String, i32)>, Vec<VectorIndex>), CommandError> {
    use teseladb_meta::indexes::{SearchIndexKind, SearchIndexStatus};
    let mut dimensions = Vec::new();
    let mut searches = Vec::new();
    for index in ctx.backend.search_indexes(collection)? {
        if index.kind != SearchIndexKind::VectorSearch {
            continue;
        }
        // `READY` as `listSearchIndexes` shows it: the node serves the latest definition and its build did not fail.
        // The catalogue keeps the status a definition was given with, which the build does not change.
        let served = lock(ctx.shared).search.served_entry(&index);
        let ready = index.status == SearchIndexStatus::Ready
            || served.is_some_and(|s| s.version == index.version && s.failure.is_none());
        if let Ok(definition) = Document::from_stored(index.definition) {
            dimensions.extend(teseladb_sql::schema::index_vector_dimensions(&definition));
            if ready {
                searches
                    .extend(teseladb_sql::schema::index_vector_searches(&index.name, &definition));
            }
        }
    }
    Ok((dimensions, searches))
}

/// Fixes the statement's mark before the command reads the measurements of a time series (FR-023): the clock now,
/// exactly there, when the read concern gives none. The measurements are read here, before the statement runs; with
/// the mark fixed, they and the ranges of its other tables, which its fragments read later, are at the same mark (the
/// node takes the command's read mark as the statement's).
fn pin_statement_mark<B: Backend + ?Sized>(backend: &mut B) {
    if backend.read_mark().is_some() {
        return;
    }
    let at = backend.cluster_mark();
    backend.set_read_mark(Some(teseladb_txn::causal::ReadMark {
        at,
        learned: false,
        uncertain_to: None,
    }));
}

/// The schema of a collection that has no record (FR-019): that of its validator's `$jsonSchema`, or a sample of its
/// documents, proposed once as its record with a request every node makes the same; then the record the catalogue
/// applied, which may be another statement's. A backend that keeps none gives the one computed here.
pub(crate) fn record_schema<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    entry: &teseladb_meta::catalog::CollectionEntry,
    found: Option<SqlSchemaEntry>,
    sample: &[Vec<u8>],
) -> Result<Option<SqlSchemaEntry>, CommandError> {
    let bad = |e: teseladb_sql::schema::SchemaError| CommandError::new(BAD_VALUE, e.to_string());
    let computed = computed_schema(entry, sample, ctx.backend.wall_ms())?;
    let record = teseladb_sql::catalog::record_of(&computed).map_err(bad)?;
    let expected_version = found.as_ref().map_or(0, |e| e.version);
    let request = schema_request(entry.id, expected_version);
    ctx.backend.propose_sql_schema(entry.id, expected_version, Some(record.clone()), request)?;
    let applied = ctx.backend.sql_schema(entry.id).filter(|e| e.schema.is_some());
    Ok(applied.or(Some(SqlSchemaEntry { version: expected_version + 1, schema: Some(record) })))
}

/// The schema of collection `entry` from `sample`, a sample of its documents taken at `now`: the sampled one, or, with
/// a validator's `$jsonSchema`, the validator's types with `_id` and the fields it does not type from the sample (F015).
pub(crate) fn computed_schema(
    entry: &teseladb_meta::catalog::CollectionEntry,
    sample: &[Vec<u8>],
    now: u64,
) -> Result<teseladb_sql::schema::SqlSchema, CommandError> {
    let docs = sample
        .iter()
        .map(|bytes| Document::from_stored(bytes.clone()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            CommandError::new(BAD_VALUE, format!("a stored document is not BSON: {e:?}"))
        })?;
    let sampled = teseladb_sql::schema::SqlSchema { sampled_at: Some(now), ..sample_schema(&docs) };
    let validated = teseladb_sql::catalog::validator_with_sample(&entry.options, &sampled)
        .map_err(|e| CommandError::new(BAD_VALUE, e.to_string()))?;
    Ok(validated.unwrap_or(sampled))
}

/// Whether a kept schema record is read as it is: every one but a validator's without the mark of a sample, which was
/// taken before the validator's schema had `_id` and the fields it does not type from a sample (F015) and is computed
/// again.
pub(crate) fn is_current(entry: Option<&SqlSchemaEntry>) -> bool {
    entry.and_then(|e| e.schema.as_ref()).is_some_and(|record| {
        record.source != SqlSchemaSource::Validator || record.sampled_at.is_some()
    })
}

/// At most `n` documents of collection `entry` as BSON, the measurements of a time series unpacked and a view read
/// through its pipeline: what a schema is sampled from (FR-019).
pub(crate) fn sample_of<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    entry: &teseladb_meta::catalog::CollectionEntry,
    n: usize,
    concern: ReadConcern,
) -> Result<Vec<Vec<u8>>, CommandError> {
    if n == 0 {
        return Ok(Vec::new());
    }
    if matches!(super::super::kinds::kind_of(entry)?, CollectionKind::View { .. }) {
        let named = ctx.backend.collections()?.into_iter().find(|(_, e)| e.id == entry.id);
        let Some((ns, _)) = named else { return Ok(Vec::new()) };
        return Ok(view_rows(ctx, &ns, Some(n), concern)?.unwrap_or_default());
    }
    if super::super::query::reads_measurements(entry, ctx.cmd)? {
        let mut documents = Vec::new();
        super::super::query::for_each_doc(
            ctx.backend,
            (entry, ctx.cmd),
            &Document::new(),
            None,
            None,
            concern,
            |_, bytes| {
                documents.push(bytes.to_vec());
                Ok(documents.len() < n)
            },
        )?;
        return Ok(documents);
    }
    let (start, end) = super::super::query::documents_of(entry);
    Ok(ctx
        .backend
        .scan(&start, &end, n, concern)?
        .into_iter()
        .map(|(_, stored)| teseladb_keys::stored::strip(stored))
        .collect())
}

/// The documents view `ns` gives, as BSON, at most `limit` of them: its pipeline run over its source as `find` on it
/// runs it (F016). `None` when `ns` is no view.
fn view_rows<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    ns: &Namespace,
    limit: Option<usize>,
    concern: ReadConcern,
) -> Result<Option<Vec<Vec<u8>>>, CommandError> {
    if super::super::views::resolve(ctx.backend, ns)?.is_none() {
        return Ok(None);
    }
    let stages: Vec<Document> = limit
        .map(|n| Document::new().with("$limit", i64::try_from(n).unwrap_or(i64::MAX)))
        .into_iter()
        .collect();
    let docs = super::super::aggregate::read_through_node(
        ctx.backend,
        ctx.shared,
        ns,
        (&stages, None),
        concern,
    )?;
    let bytes = docs.iter().map(Document::to_bytes).collect::<Result<Vec<_>, _>>()?;
    Ok(Some(bytes))
}

/// The request of the proposal of a schema record for collection `collection` at `expected_version`
/// ([`teseladb_sql::catalog::proposal_id`]): the first eight bytes of its digest, the same on every node.
pub fn schema_request(collection: u32, expected_version: u64) -> u64 {
    let id = teseladb_sql::catalog::proposal_id(&collection.to_string(), expected_version);
    let digest = id.rsplit('-').next().unwrap_or_default();
    u64::from_str_radix(digest, 16).unwrap_or_default()
}
