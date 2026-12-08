//! The search index commands (011 FR-008): `createSearchIndexes`, `listSearchIndexes`,
//! `updateSearchIndex` and `dropSearchIndex`, with the answers and errors of a 9.0.4 replica set
//! with the reference search server 1.70.6 (measured 01-11-2026). The indexes live in Group 0's
//! catalog under the collection; an index asked for on a view is kept under the collection the view
//! reads, as the reference server does. The definition's own rules are the search engine's; here
//! only what decides the command's answer is checked.

use teseladb_bson::{Document, RawValue, Value};
use teseladb_meta::catalog::{CollectionEntry, Namespace};
use teseladb_meta::indexes::{
    EmbeddingProgress, EmbeddingStatus, IndexCommand, SearchIndexEntry, SearchIndexKind,
    SearchIndexStatus, SearchModelPin,
};
use teseladb_plan::stages::{EMBEDDING, embedding_document};

use teseladb_search::definition::{
    Definition, DefinitionError, EmbedContext, FieldMapping, Mapping, VectorDefinition, VectorField,
};

/// A model of [`EmbedCatalog`], as a backend builds it from its catalog.
pub use teseladb_search::definition::CatalogModel;

use super::search_ops::{self, Served};
use super::{Backend, Ctx, Shared, args, lock, names, views};
use crate::error::{
    BAD_VALUE, COMMAND_FAILED, CommandError, INDEX_ALREADY_EXISTS, INDEX_NOT_FOUND, INTERNAL_ERROR,
    INVALID_NAMESPACE, INVALID_OPTIONS, NAMESPACE_NOT_FOUND, UNKNOWN_ERROR,
};

/// `createSearchIndexes`.
pub const CREATE_SEARCH_INDEXES: &str = "createSearchIndexes";
/// `listSearchIndexes`.
pub const LIST_SEARCH_INDEXES: &str = "listSearchIndexes";
/// `updateSearchIndex`.
pub const UPDATE_SEARCH_INDEX: &str = "updateSearchIndex";
/// `dropSearchIndex`.
pub const DROP_SEARCH_INDEX: &str = "dropSearchIndex";

/// The name of an index created without one.
const DEFAULT_NAME: &str = "default";
/// The type names of the definitions.
const SEARCH: &str = "search";
const VECTOR_SEARCH: &str = "vectorSearch";

const INDEXES: &str = "indexes";
const NAME: &str = "name";
const ID: &str = "id";
const TYPE: &str = "type";
const DEFINITION: &str = "definition";
/// How the reference search server names the command in its errors.
const USER_COMMAND: &str = "userCommand";
/// The error when both `name` and `id` are given.
const BOTH: &str = "Cannot set both 'name' and 'id'.";

/// The collection holding the search indexes of the namespace a command names, and that
/// namespace (a view's name stays what the client gave).
pub(super) struct Target {
    pub(super) ns: Namespace,
    pub(super) coll: CollectionEntry,
    /// The view the command names, when its stages are not empty.
    view: Option<IndexView>,
}

/// The embedding models a tenant sees and what else the automatic embedding fields of a
/// definition are checked against (026 FR-030): handed in by the backend as data, so that the
/// commands do no I/O while they check a definition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbedCatalog {
    /// The cluster's models and the tenant's provider's.
    pub models: Vec<CatalogModel>,
    /// Whether the tenant has a provider configured.
    pub provider_configured: bool,
    /// Whether the cluster has inference threads for the models of tier 2.
    pub inference_threads: bool,
    /// What an index of a model pins (026 FR-017): of a model of the cluster, its version and
    /// SHA-256 and its tokenizer's version as the catalog keeps them; of a model of the tenant's
    /// provider, its name ([`SearchModelPin::provider`]); each with the version of this node's
    /// chunker.
    pub pins: Vec<SearchModelPin>,
}

/// The key under which the catalog keeps, beside an index's definition, the view the index was
/// created on (a `$` key no definition may carry).
const VIEW_KEY: &str = "$view";

/// The view an index was created on: its name and its stages (the innermost view's first).
#[derive(Clone, Debug, PartialEq)]
pub struct IndexView {
    /// Name of the view.
    pub name: String,
    /// Its stages as BSON documents.
    pub stages: Vec<Vec<u8>>,
}

/// The reference server's error for a view stage the reference search server cannot index through.
const VIEW_STAGE_NOT_ALLOWED: crate::error::Code =
    crate::error::Code { code: 10_623_000, name: "Location10623000" };
/// The reference server's error for a view's `$match` with more than `$expr`.
const VIEW_MATCH_NOT_EXPR: crate::error::Code =
    crate::error::Code { code: 10_623_001, name: "Location10623001" };
const VIEW_INCOMPATIBLE: &str = teseladb_names::ERR_SEARCH_VIEW_INCOMPATIBLE;

/// Checks that a view's stages are ones a search index can follow (011 FR-021, measured on
/// 9.0.4: `$addFields`, `$set` and a `$match` with only `$expr`).
pub fn check_view_stages(stages: &[Vec<u8>]) -> Result<(), CommandError> {
    for bytes in stages {
        // A stored view's stage has one field (the view's creation checked it).
        for (name, spec) in teseladb_bson::RawDoc::from_bytes(bytes)?.iter().take(1) {
            match name {
                "$addFields" | "$set" => {}
                "$match" => {
                    let only_expr = matches!(spec, RawValue::Document(d)
                    if d.iter().count() == 1 && d.get("$expr").is_some());
                    if !only_expr {
                        let msg = format!("{VIEW_INCOMPATIBLE}$match stage can only contain $expr");
                        return Err(CommandError::new(VIEW_MATCH_NOT_EXPR, msg));
                    }
                }
                other => {
                    let msg = format!("{VIEW_INCOMPATIBLE}{other} is not allowed");
                    return Err(CommandError::new(VIEW_STAGE_NOT_ALLOWED, msg));
                }
            }
        }
    }
    Ok(())
}

/// The definition kept in the catalog: `definition` with this node's chunker version pinned in
/// each `chunking` that names none (026 FR-017) and the view it was created on.
fn stored_definition(
    definition: &Document,
    view: Option<&IndexView>,
) -> Result<Vec<u8>, CommandError> {
    let mut d = teseladb_search::definition::pin_chunker_version(definition);
    if let Some(v) = view {
        let stages = v
            .stages
            .iter()
            .map(|b| Ok(Value::Document(Document::from(teseladb_bson::RawDoc::from_bytes(b)?))))
            .collect::<Result<Vec<Value>, CommandError>>()?;
        let kept =
            Document::new().with("name", v.name.as_str()).with("stages", Value::Array(stages));
        d.push(VIEW_KEY, kept);
    }
    Ok(d.to_bytes()?)
}

/// The definition the catalog keeps for an index and the view it was created on.
pub fn split_definition(bytes: &[u8]) -> Result<(Document, Option<IndexView>), CommandError> {
    let mut d = Document::from(teseladb_bson::RawDoc::from_bytes(bytes)?);
    let view = match d.remove(VIEW_KEY) {
        Some(Value::Document(v)) => {
            let name = match v.get("name") {
                Some(Value::String(n)) => n.clone(),
                _ => String::new(),
            };
            let stages = match v.get("stages") {
                Some(Value::Array(a)) => a
                    .iter()
                    .filter_map(|x| match x {
                        Value::Document(st) => st.to_bytes().ok(),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Some(IndexView { name, stages })
        }
        _ => None,
    };
    Ok((d, view))
}

/// The collection the command's first field names, through its views.
pub(super) fn target<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Target, CommandError> {
    let named = match ctx.first() {
        Value::String(s) => names::ns(ctx.db, s),
        v => {
            let msg = format!("Collection name has invalid type {}", crate::types::type_name(v));
            return Err(CommandError::new(INVALID_NAMESPACE, msg));
        }
    };
    names::check(&named)?;
    let (ns, view) = match views::resolve(ctx.backend, &named)? {
        Some(view) if view.pipeline.is_empty() => (names::ns(&named.db, &view.collection), None),
        Some(view) => {
            check_view_stages(&view.pipeline)?;
            let kept = IndexView { name: named.coll.clone(), stages: view.pipeline };
            (names::ns(&named.db, &view.collection), Some(kept))
        }
        None => (named.clone(), None),
    };
    match ctx.backend.collection(&ns)? {
        Some(coll) => Ok(Target { ns, coll, view }),
        None => Err(CommandError::new(
            NAMESPACE_NOT_FOUND,
            format!(
                "Error retrieving collection UUID and view info :: caused by :: Collection '{}.{}' does not exist.",
                named.db, named.coll
            ),
        )),
    }
}

/// Refuses a field of the command other than `allowed` and the ones every command may carry.
pub(super) fn only(cmd: &Document, name: &str, allowed: &[&str]) -> Result<(), CommandError> {
    for (k, _) in cmd.iter().skip(1) {
        if !allowed.contains(&k) && !crate::generic::GENERIC_ARGUMENTS.contains(&k) {
            return Err(unknown_field(name, k));
        }
    }
    Ok(())
}

fn unknown_field(name: &str, k: &str) -> CommandError {
    CommandError::new(
        crate::error::IDL_UNKNOWN_FIELD,
        format!("BSON field '{name}.{k}' is an unknown field."),
    )
}

/// The index an `id` or a `name` picks, with the reference server's errors when both or neither are
/// given.
pub enum Pick {
    /// By name.
    Name(String),
    /// By identifier.
    Id([u8; 12]),
}

/// `id` and `name` of `fields` of command `cmd`; `id_path` names the `id` in its format error,
/// `both` is the error when both are given.
fn pick(
    fields: &Document,
    cmd: &str,
    id_path: &str,
    both: &str,
) -> Result<Option<Pick>, CommandError> {
    let name = args::string(fields, cmd, NAME)?;
    let id = match args::string(fields, cmd, ID)? {
        None => None,
        Some(s) => Some(parse_id(s).ok_or_else(|| bad_id(id_path))?),
    };
    match (name, id) {
        (Some(_), Some(_)) => Err(CommandError::new(INVALID_OPTIONS, both)),
        (Some(n), None) => Ok(Some(Pick::Name(n.to_owned()))),
        (None, Some(i)) => Ok(Some(Pick::Id(i))),
        (None, None) => Ok(None),
    }
}

fn bad_id(field: &str) -> CommandError {
    CommandError::new(UNKNOWN_ERROR, format!("\"{field}.id\" is invalid ObjectId format"))
}

/// The 12 bytes of an `ObjectId` written as 24 hexadecimal digits.
fn parse_id(text: &str) -> Option<[u8; 12]> {
    let digits = text.as_bytes();
    if digits.len() != 24 {
        return None;
    }
    let mut id = [0; 12];
    for (i, b) in id.iter_mut().enumerate() {
        let hex = std::str::from_utf8(&digits[2 * i..2 * i + 2]).ok()?;
        *b = u8::from_str_radix(hex, 16).ok()?;
    }
    Some(id)
}

/// The 24 hexadecimal digits of an `ObjectId`.
fn hex_id(id: &[u8; 12]) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

fn matches(entry: &SearchIndexEntry, which: &Pick) -> bool {
    match which {
        Pick::Name(n) => &entry.name == n,
        Pick::Id(i) => &entry.id == i,
    }
}

/// The reference server's error for an index `which` names that is not there.
pub(super) fn not_found(which: &Pick, ns: &Namespace) -> CommandError {
    let (what, value) = match which {
        Pick::Name(n) => ("name", n.clone()),
        Pick::Id(i) => ("id", hex_id(i)),
    };
    CommandError::new(
        INDEX_NOT_FOUND,
        format!("No index with {what} {value} exists in namespace {}.{}", ns.db, ns.coll),
    )
}

/// What a definition of the collection is checked against: the tenant's catalog and the paths
/// of the collection encrypted in use (017).
struct Checks {
    catalog: EmbedCatalog,
    encrypted_paths: Vec<String>,
}

impl Checks {
    /// The catalog `backend` hands in and the encrypted paths of `coll`.
    fn of<B: Backend + ?Sized>(
        backend: &mut B,
        coll: &CollectionEntry,
    ) -> Result<Checks, CommandError> {
        let encrypted_paths = match super::fle::config_of(coll)? {
            Some(config) => config.fields.into_iter().map(|f| f.path).collect(),
            None => Vec::new(),
        };
        let tenant = backend.tenant();
        Ok(Checks { catalog: backend.embed_catalog(tenant)?, encrypted_paths })
    }

    fn context(&self) -> EmbedContext<'_> {
        EmbedContext {
            models: &self.catalog.models,
            provider_configured: self.catalog.provider_configured,
            inference_threads: self.catalog.inference_threads,
            encrypted_paths: &self.encrypted_paths,
        }
    }

    /// The first problem of a definition of type `kind`, as the reference search server finds
    /// it, with its automatic embedding fields checked against the catalog (026 FR-030); without
    /// one, the models of the catalog the index pins (FR-017): one per distinct model its
    /// automatic embedding fields use, of the cluster or of the tenant's provider, in the order of
    /// the definition, none without such a field.
    fn definition(
        &self,
        kind: SearchIndexKind,
        def: &Document,
    ) -> Result<Vec<SearchModelPin>, DefinitionError> {
        let ctx = self.context();
        let models = match kind {
            SearchIndexKind::Search => {
                let mut models = Vec::new();
                mapped_models(&Definition::parse_with(def, &ctx)?.mappings, &mut models);
                models
            }
            SearchIndexKind::VectorSearch => VectorDefinition::parse_with(def, &ctx)?
                .fields
                .iter()
                .filter_map(|f| match f {
                    VectorField::AutoEmbed(a) => Some(a.catalog_name().to_owned()),
                    _ => None,
                })
                .collect(),
        };
        let mut pins: Vec<SearchModelPin> = Vec::new();
        for m in &models {
            let pin = self.catalog.pins.iter().find(|p| &p.name == m);
            if let Some(p) = pin.filter(|p| !pins.iter().any(|q| q.name == p.name)) {
                pins.push(p.clone());
            }
        }
        Ok(pins)
    }

    /// `def`, already checked, with the dimensions of its models pinned in the automatic
    /// embedding fields that name none (026 FR-017, `contracts/embed-index.md`): the catalog
    /// keeps the dimensions the field had when it was defined, which its segments and queries use.
    fn pinned(&self, kind: SearchIndexKind, def: &Document) -> Document {
        let vector_search = kind == SearchIndexKind::VectorSearch;
        teseladb_search::definition::pin_dimensions(def, vector_search, &self.context())
    }
}

/// The catalog names of the models of the automatic embedding fields of `mapping` and of the
/// documents inside it, in the order of the definition.
fn mapped_models(mapping: &Mapping, out: &mut Vec<String>) {
    for (_, types) in &mapping.fields {
        for t in types {
            match t {
                FieldMapping::AutoEmbed(a) => out.push(a.catalog_name().to_owned()),
                FieldMapping::Document(inner) | FieldMapping::EmbeddedDocuments(inner) => {
                    mapped_models(inner, out);
                }
                _ => {}
            }
        }
    }
}

/// The error of a wrong definition: a shape error is `UnknownError` with the path behind
/// `prefix` when creating; a model the catalog or the collection does not allow, and an extension's
/// option, are `BadValue` when creating and when updating (026 FR-030, `contracts/embed-index.md`); a model that needs a service this node lacks is
/// `BadValue` when creating; a missing analyzer and the other errors when updating are
/// `CommandFailed`.
fn definition_error(e: &DefinitionError, prefix: Option<&str>) -> CommandError {
    match (e, prefix) {
        (DefinitionError::Shape { .. }, Some(p)) => CommandError::new(UNKNOWN_ERROR, e.message(p)),
        (DefinitionError::Unsupported(_), Some(p)) => CommandError::new(BAD_VALUE, e.message(p)),
        (DefinitionError::Invalid(_) | DefinitionError::Extension { .. }, p) => {
            CommandError::new(BAD_VALUE, e.message(p.unwrap_or("")))
        }
        (_, p) => CommandError::new(COMMAND_FAILED, e.message(p.unwrap_or(""))),
    }
}

/// One index of `createSearchIndexes`, checked.
struct Wanted {
    name: String,
    kind: SearchIndexKind,
    definition: Document,
    /// The models of the catalog it pins.
    models: Vec<SearchModelPin>,
}

/// Reads index `i` of `createSearchIndexes`, its definition checked with `checks`.
fn wanted(i: usize, v: &Value, checks: &Checks) -> Result<Wanted, CommandError> {
    let path = format!("{CREATE_SEARCH_INDEXES}.{INDEXES}");
    let Value::Document(spec) = v else {
        return Err(crate::types::wrong_type(&path, v, "object"));
    };
    for (k, _) in spec.iter() {
        if ![NAME, TYPE, DEFINITION].contains(&k) {
            return Err(unknown_field(&path, k));
        }
    }
    let name = args::string(spec, &path, NAME)?.unwrap_or(DEFAULT_NAME).to_owned();
    let definition =
        args::doc(spec, &path, DEFINITION)?.ok_or_else(|| args::missing(&path, DEFINITION))?;
    let kind = match spec.get(TYPE) {
        None => SearchIndexKind::Search,
        Some(Value::String(t)) if t == SEARCH => SearchIndexKind::Search,
        Some(Value::String(t)) if t == VECTOR_SEARCH => SearchIndexKind::VectorSearch,
        Some(_) => {
            let msg = format!(
                "\"userCommand.{INDEXES}[{i}].{TYPE}\" must be one of [{SEARCH}, {VECTOR_SEARCH}]"
            );
            return Err(CommandError::new(UNKNOWN_ERROR, msg));
        }
    };
    let prefix = format!("{USER_COMMAND}.{INDEXES}[{i}].");
    let models =
        checks.definition(kind, definition).map_err(|e| definition_error(&e, Some(&prefix)))?;
    Ok(Wanted { name, kind, definition: checks.pinned(kind, definition), models })
}

/// The search indexes a tenant creates within its `maxSearchIndexes` (007 FR-036): 14031 and the
/// message of its quota past it.
fn check_search_quota<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    adding: usize,
) -> Result<(), CommandError> {
    let tenant = ctx.backend.tenant();
    let max = match ctx.backend.tenant_state(tenant) {
        Some(s) if tenant != 0 && s.limits.max_search_indexes > 0 && adding > 0 => {
            s.limits.max_search_indexes as usize
        }
        _ => return Ok(()),
    };
    let mut held = 0;
    for (_, c) in ctx.backend.collections()? {
        held += ctx.backend.search_indexes(c.id)?.len();
    }
    if held + adding > max {
        let name = ctx.backend.tenant_name(tenant).unwrap_or_else(|| tenant.to_string());
        let msg = format!("tenant {name} is over its search index quota: {held} of {max}");
        return Err(CommandError::new(crate::error::OUT_OF_DISK_SPACE, msg));
    }
    Ok(())
}

/// The error of a search index whose name another index with another definition has.
fn defined_otherwise(name: &str) -> CommandError {
    let msg = format!(
        "Index {name} already exists with a different definition. Drop it first if needed."
    );
    CommandError::new(INDEX_ALREADY_EXISTS, msg)
}

/// `createSearchIndexes`: every index is checked before any is created; one with the name and
/// definition of an existing index gives that index back.
pub fn create<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let t = target(ctx)?;
    only(ctx.cmd, CREATE_SEARCH_INDEXES, &[INDEXES])?;
    let given = args::array(ctx.cmd, CREATE_SEARCH_INDEXES, INDEXES)?
        .ok_or_else(|| args::missing(CREATE_SEARCH_INDEXES, INDEXES))?;
    let checks = Checks::of(ctx.backend, &t.coll)?;
    let all: Vec<Wanted> =
        given.iter().enumerate().map(|(i, v)| wanted(i, v, &checks)).collect::<Result<_, _>>()?;
    let existing = ctx.backend.search_indexes(t.coll.id)?;
    let mut created = Vec::new();
    let mut new = Vec::new();
    for w in all {
        let bytes = stored_definition(&w.definition, t.view.as_ref())?;
        // The definition as it would be stored: the same one with the chunker version pinned.
        let pinned = teseladb_search::definition::pin_chunker_version(&w.definition);
        let same =
            |e: &SearchIndexEntry| split_definition(&e.definition).is_ok_and(|(d, _)| d == pinned);
        match existing.iter().find(|e| e.name == w.name) {
            Some(e) if same(e) => created.push((e.id, w.name)),
            Some(_) => return Err(defined_otherwise(&w.name)),
            None => new.push((w, bytes, pinned)),
        }
    }
    check_search_quota(ctx, new.len())?;
    for (w, definition, pinned) in new {
        let id = super::new_object_id(ctx.backend, ctx.shared);
        let at_ms = i64::try_from(ctx.backend.now_ms()).unwrap_or(i64::MAX);
        let pins = w.models.clone();
        let cmd = IndexCommand::CreateSearch {
            id,
            at_ms,
            collection: t.coll.id,
            name: w.name.clone(),
            kind: w.kind,
            models: w.models,
            definition,
        };
        match ctx.backend.index_write(cmd) {
            // Another request created an index of that name first (F020): the same index is
            // given back, as when it was there before the command; another definition is refused.
            Err(e) if e.code == INDEX_ALREADY_EXISTS => {
                let now = ctx.backend.search_indexes(t.coll.id)?;
                let theirs = now.iter().find(|e| e.name == w.name);
                let same = |e: &SearchIndexEntry| {
                    split_definition(&e.definition).is_ok_and(|(d, _)| d == pinned)
                };
                match theirs {
                    Some(e) if same(e) => {
                        created.push((e.id, w.name));
                        continue;
                    }
                    _ => return Err(defined_otherwise(&w.name)),
                }
            }
            other => other?,
        }
        let create = (w.name.as_str(), teseladb_auth::audit_param::IndexChange::Create);
        audit_provider_index(ctx.backend, &t.ns, create, &pins)?;
        created.push((id, w.name));
    }
    build(ctx, &t.ns, &t.coll)?;
    let list: Vec<Value> = created
        .into_iter()
        .map(|(id, name)| Document::new().with(ID, hex_id(&id)).with(NAME, name).into())
        .collect();
    Ok(Document::new().with("indexesCreated", list).with("ok", 1.0))
}

/// The `embeddingIndexChange` lines of index `index` of `ns`, which embeds with the models `pins` (026 FR-078, 013
/// `contracts/audit-log.md`): one per model of the tenant's providers among them, with its provider; none for an
/// index whose texts stay in the cluster.
fn audit_provider_index<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    (index, operation): (&str, teseladb_auth::audit_param::IndexChange),
    pins: &[SearchModelPin],
) -> Result<(), CommandError> {
    let provided: Vec<&SearchModelPin> = pins.iter().filter(|p| p.is_provider()).collect();
    if provided.is_empty() {
        return Ok(());
    }
    let view = backend.embed_models()?;
    let tenant = backend.tenant();
    let ns = format!("{}.{}", ns.db, ns.coll);
    for pin in provided {
        let provider = view.providers.with_model(tenant, &pin.name).map(|c| c.name.clone());
        let param = teseladb_auth::audit_param::embedding_index_change(
            &ns,
            index,
            operation,
            &pin.name,
            provider.as_deref().unwrap_or_default(),
        );
        backend.audit_event(teseladb_auth::audit::AuditType::EmbeddingIndexChange, param);
    }
    Ok(())
}

/// Builds this node's segments of the search indexes of `coll` whose definition version it
/// does not serve yet, over the documents already written (FR-014), when the node has no
/// builder to do it outside the command. An index whose documents cannot be analyzed is
/// `FAILED`; its queries give the error.
fn build<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    ns: &Namespace,
    coll: &CollectionEntry,
) -> Result<(), CommandError> {
    if lock(ctx.shared).search.has_builder() {
        return Ok(());
    }
    for e in ctx.backend.search_indexes(coll.id)? {
        let served = lock(ctx.shared).search.served(&e.id).map(|s| s.version);
        if served != Some(e.version) {
            match search_ops::bring_up(ctx.backend, ctx.shared, ns, coll, &e) {
                Ok(()) => {}
                Err(err) if err.code == UNKNOWN_ERROR => {}
                Err(err) => return Err(err),
            }
        }
    }
    Ok(())
}

/// One pass of the node's builder (FR-014, T040): builds the segments of every search index
/// whose definition version this node neither serves nor failed to build, each over the
/// documents written up to the cluster's mark when its build starts. It gives how many it built; an
/// index that fails is left `FAILED` and the pass goes on. The indexes of a collection of which
/// this node holds no range with its data wait (026 FR-035, [`search_ops::holds_collection`]), and the node lets go of
/// what it kept of them once it no longer holds any ([`release_left`]).
///
/// A pass that stops at an index (its time out, a range without a leader) is taken up by the next one after that index
/// and goes round to it: an index whose catch-up takes a whole pass no longer leaves the ones after it without a turn
/// (F018).
pub fn build_pending<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
) -> Result<usize, CommandError> {
    let mut colls = Vec::new();
    let mut order = Vec::new();
    for (ns, coll) in backend.collections()? {
        let entries = backend.search_indexes(coll.id)?;
        release_left(backend, shared, &coll, &entries)?;
        order.extend(entries.into_iter().map(|e| (colls.len(), e)));
        colls.push((ns, coll));
    }
    let stopped = lock(shared).search.pass_stopped_at();
    let after =
        stopped.and_then(|id| order.iter().position(|(_, e)| e.id == id)).map_or(0, |i| i + 1);
    order.rotate_left(after);
    let mut held: Vec<Option<bool>> = vec![None; colls.len()];
    let mut built = 0;
    for (c, e) in order {
        let (ns, coll) = &colls[c];
        match build_one(backend, shared, (ns, coll), &e, &mut held[c]) {
            Ok(one) => built += one,
            Err(err) => {
                lock(shared).search.note_pass_stopped(Some(e.id));
                return Err(of_index(err, ns, &e));
            }
        }
    }
    lock(shared).search.note_pass_stopped(None);
    Ok(built)
}

/// The builder's turn of index `e` of `coll` (see [`build_pending`]): 1 when it built it. `held` keeps whether this
/// node holds a range of the collection with its data, asked once per pass.
fn build_one<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    (ns, coll): (&Namespace, &CollectionEntry),
    e: &SearchIndexEntry,
    held: &mut Option<bool>,
) -> Result<usize, CommandError> {
    if lock(shared).search.served_entry(e).is_some_and(|s| s.version == e.version) {
        // Built before a restart, or a report that failed: told again until Group 0 has it.
        replaced(backend, shared, coll, e)?;
        // An index that embeds keeps embedding the versions written after its build, also when no query reads it, so
        // that its lag goes down to nothing (026 FR-031, FR-045).
        if !e.models.is_empty()
            && *held.get_or_insert_with(|| search_ops::holds_collection(backend, coll))
        {
            match search_ops::bring_up(backend, shared, ns, coll, e) {
                Ok(()) => {}
                Err(err) if err.code == UNKNOWN_ERROR => {}
                Err(err) => return Err(err),
            }
        }
        return Ok(0);
    }
    if !*held.get_or_insert_with(|| search_ops::holds_collection(backend, coll)) {
        return Ok(0);
    }
    match search_ops::build_index(backend, shared, coll, e) {
        Ok(()) => {
            replaced(backend, shared, coll, e)?;
            Ok(1)
        }
        Err(err) if err.code == UNKNOWN_ERROR => Ok(0),
        Err(err) => Err(err),
    }
}

/// `err`, which stopped the builder's pass at index `e` of `ns`, naming the index: the node logs why a pass stops (the
/// lag of the indexes after it in the pass stays where it was meanwhile, F018).
fn of_index(err: CommandError, ns: &Namespace, e: &SearchIndexEntry) -> CommandError {
    let errmsg = format!("search index {} of {}.{}: {}", e.name, ns.db, ns.coll, err.errmsg);
    CommandError { errmsg, ..err }
}

/// After this node built a new definition of `e` over one it replaces, tells Group 0, with the nodes that serve the
/// index; once each of them told it, the index is `Ready` and the models only the definition before pinned are let go
/// (026 FR-033, `contracts/model-catalog.md`, «Modelo que fija un índice»). A first definition replaces nothing, one
/// already `Ready` needs no report, and this node tells each version once.
fn replaced<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    coll: &CollectionEntry,
    e: &SearchIndexEntry,
) -> Result<(), CommandError> {
    if e.version == 0
        || e.status == SearchIndexStatus::Ready
        || lock(shared).search.reported(&e.id, e.version)
    {
        return Ok(());
    }
    // A change that came during the build is not built yet: it is told when it is.
    let now = backend.search_indexes(coll.id)?.into_iter().find(|n| n.id == e.id);
    if now.is_none_or(|n| n.version != e.version) {
        return Ok(());
    }
    let (start, end) = super::query::documents_of(coll);
    let spans = super::partition_spans(backend, &start, &end).unwrap_or_else(|| vec![(start, end)]);
    let mut serving = std::collections::BTreeSet::new();
    for (start, end) in &spans {
        serving.extend(backend.data_nodes_in(start, end));
    }
    let built = IndexCommand::SearchBuilt {
        collection: coll.id,
        name: e.name.clone(),
        version: e.version,
        node: backend.node(),
        serving: serving.into_iter().collect(),
    };
    backend.index_write(built)?;
    lock(shared).search.note_reported(e.id, e.version);
    Ok(())
}

/// How long a node holds no range of a collection with its data before it lets go of what it keeps of the
/// collection's search indexes: a replica that takes a snapshot again holds no data for a moment.
pub const RELEASE_AFTER_MS: u64 = 2_000;

/// Lets go of what this node keeps of `entries`, the search indexes of `coll`, once it has held no range of the
/// collection with its data for [`RELEASE_AFTER_MS`] (011 FR-013, 026 FR-035): their segments in memory and their
/// files, the graph files with them ([`search_ops::SearchIndexes::release`]). The node keeps one file per index with
/// the segments of the whole collection, so a split, a merge or a range that leaves while another stays changes none.
fn release_left<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    coll: &CollectionEntry,
    entries: &[SearchIndexEntry],
) -> Result<(), CommandError> {
    let kept: Vec<[u8; 12]> = {
        let indexes = lock(shared);
        entries.iter().map(|e| e.id).filter(|id| indexes.search.keeps(id)).collect()
    };
    let held = kept.is_empty() || !search_ops::left_collection(backend, coll);
    let now = backend.now_ms();
    let mut indexes = lock(shared);
    if !indexes.search.unheld_for(coll.id, held, now, RELEASE_AFTER_MS) {
        return Ok(());
    }
    for id in kept {
        indexes.search.release(&id).map_err(|e| {
            CommandError::new(INTERNAL_ERROR, format!("cannot remove a search segment: {e}"))
        })?;
    }
    Ok(())
}

/// The status name `$listSearchIndexes` shows.
fn status_name(s: SearchIndexStatus) -> &'static str {
    match s {
        SearchIndexStatus::Pending => "PENDING",
        SearchIndexStatus::Building => "BUILDING",
        SearchIndexStatus::Ready => "READY",
        SearchIndexStatus::Failed => "FAILED",
        SearchIndexStatus::Stale => "STALE",
        SearchIndexStatus::Deleting => "DELETING",
    }
}

/// Whether queries can use the index: when ready, and while a new definition is built over one
/// that was (measured: `BUILDING` after an update is queryable).
fn queryable(e: &SearchIndexEntry) -> bool {
    match e.status {
        SearchIndexStatus::Ready | SearchIndexStatus::Stale => true,
        SearchIndexStatus::Building => e.version > 0,
        SearchIndexStatus::Pending | SearchIndexStatus::Failed | SearchIndexStatus::Deleting => {
            false
        }
    }
}

/// The document of an index that `listSearchIndexes` and `$listSearchIndexes` give, with what
/// node `host` serves of it: `READY` when it serves the latest definition, `BUILDING` (and still
/// queryable) while it serves an older one, and the catalog's status with no `statusDetail` when
/// it serves none.
///
/// An `autoEmbed` index adds its `embedding` document (026 FR-037, `contracts/embed-index.md`,
/// «Estados») when `embedding` gives it.
pub fn described(
    e: &SearchIndexEntry,
    host: u64,
    served: Option<&Served>,
    building: Option<&Served>,
    embedding: Option<&EmbeddingStatus>,
) -> Result<Document, CommandError> {
    // `createdAt` keeps whole seconds (measured).
    let created = e.defined_ms - e.defined_ms.rem_euclid(1000);
    let version = Document::new()
        .with("version", i32::try_from(e.version).unwrap_or(i32::MAX))
        .with("createdAt", Value::DateTime(created));
    let (status, queryable, detail) = match served {
        Some(s) => {
            let mut d = search_ops::status_detail(host, s);
            // A provider's error of the whole index that lasted the node's `--embed-provider-fail-after` (026 FR-069).
            let provider_failed = super::embed_health::of(&e.id).is_some_and(|h| h.failed);
            let status = match (&s.failure, s.version == e.version) {
                (Some(_), _) => "FAILED",
                (None, _) if provider_failed => "FAILED",
                (None, true) => "READY",
                (None, false) => "BUILDING",
            };
            let queryable = s.failure.is_none() && !provider_failed;
            d.insert("status", status);
            (status, queryable, vec![Value::Document(d)])
        }
        // Measured: while the first build runs, the index and its host are `BUILDING` and
        // cannot be queried (`scratchpad/lane3m/m32.js`).
        None => match building {
            Some(b) => {
                let d = search_ops::building_detail(host, b);
                ("BUILDING", false, vec![Value::Document(d)])
            }
            None => (status_name(e.status), queryable(e), Vec::new()),
        },
    };
    // Every index carries its type after its name, as the reference lists it.
    let kind = match e.kind {
        SearchIndexKind::Search => SEARCH,
        SearchIndexKind::VectorSearch => VECTOR_SEARCH,
    };
    let d = Document::new()
        .with(ID, hex_id(&e.id))
        .with(NAME, e.name.clone())
        .with(TYPE, kind)
        .with("status", status)
        .with("queryable", queryable)
        .with("latestDefinitionVersion", version)
        .with("latestDefinition", split_definition(&e.definition)?.0)
        .with("statusDetail", detail);
    Ok(match embedding {
        Some(s) => d.with(EMBEDDING, embedding_document(s)),
        None => d,
    })
}

/// What the node that serves index `id` reports of its embedding: the lag of its last update and
/// the documents its jobs left without a vector (026 FR-037, FR-045).
fn embedding_progress(shared: &Shared, id: &[u8; 12]) -> EmbeddingProgress {
    let indexes = lock(shared);
    let mut progress = match indexes.search.embedding_state(id) {
        Some(s) => EmbeddingProgress {
            lag_millis: s.lag_ms,
            lag_documents: s.lag_documents,
            failed_documents: s.tally.documents_failed,
            last_error: None,
        },
        None => EmbeddingProgress::default(),
    };
    // A provider's index: what its embedding leader on this node met (026 FR-069).
    if let Some(h) = super::embed_health::of(id) {
        progress.failed_documents = progress.failed_documents.saturating_add(h.documents_failed);
        progress.last_error = h.last_error;
    }
    progress
}

/// The indexes of `coll` that `id` or `name` of `filter` pick, described.
pub fn listed<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    coll: u32,
    which: Option<&Pick>,
) -> Result<Vec<Value>, CommandError> {
    let mut all = backend.search_indexes(coll)?;
    // In the order they were created (measured), which is their identifiers' order.
    all.sort_by_key(|e| e.id);
    let host = backend.node();
    let picked: Vec<&SearchIndexEntry> =
        all.iter().filter(|e| which.is_none_or(|w| matches(e, w))).collect();
    // The catalog of models, read only when an index listed pins one (026 FR-037).
    let models = match picked.iter().any(|e| !e.models.is_empty()) {
        true => Some(backend.embed_models()?.models),
        false => None,
    };
    picked
        .into_iter()
        .map(|e| {
            let (served, building) = {
                let mut indexes = lock(shared);
                (indexes.search.served_entry(e), indexes.search.building(&e.id))
            };
            let embedding = models
                .as_ref()
                .and_then(|m| e.embedding_status(m, embedding_progress(shared, &e.id)));
            described(e, host, served.as_ref(), building.as_ref(), embedding.as_ref())
                .map(Value::from)
        })
        .collect()
}

/// `listSearchIndexes`: the indexes in one batch.
pub fn list<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let t = target(ctx)?;
    only(ctx.cmd, LIST_SEARCH_INDEXES, &[ID, NAME])?;
    let which = pick(ctx.cmd, LIST_SEARCH_INDEXES, USER_COMMAND, BOTH)?;
    let batch = listed(ctx.backend, ctx.shared, t.coll.id, which.as_ref())?;
    let cursor = Document::new()
        .with("id", Value::Int64(0))
        .with("ns", format!("{}.{}", t.ns.db, t.ns.coll))
        .with("firstBatch", batch);
    Ok(Document::new().with("cursor", cursor).with("ok", 1.0))
}

/// The index of `t` that `which` picks.
fn find<B: Backend + ?Sized>(
    backend: &mut B,
    t: &Target,
    which: &Pick,
) -> Result<SearchIndexEntry, CommandError> {
    let all = backend.search_indexes(t.coll.id)?;
    all.into_iter().find(|e| matches(e, which)).ok_or_else(|| not_found(which, &t.ns))
}

/// `updateSearchIndex`: a new version of the definition, built while the old one serves.
pub fn update<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let t = target(ctx)?;
    only(ctx.cmd, UPDATE_SEARCH_INDEX, &[ID, NAME, DEFINITION])?;
    let definition = args::doc(ctx.cmd, UPDATE_SEARCH_INDEX, DEFINITION)?
        .ok_or_else(|| args::missing(UPDATE_SEARCH_INDEX, DEFINITION))?;
    let which = pick(ctx.cmd, UPDATE_SEARCH_INDEX, USER_COMMAND, BOTH)?
        .ok_or_else(|| CommandError::new(INVALID_OPTIONS, "Must set either 'name' or 'id'."))?;
    let e = find(ctx.backend, &t, &which)?;
    // A definition that needs a service this node does not have is taken, and the index keeps
    // serving its older version as `BUILDING` (measured, `scratchpad/lane3p/m74.js`).
    // The new set of models is pinned and the ones the old definition used and this one does not
    // are let go, in the same Group 0 entry (FR-017).
    let checks = Checks::of(ctx.backend, &t.coll)?;
    let models = match checks.definition(e.kind, definition) {
        Ok(models) => models,
        Err(DefinitionError::Unsupported(_)) => Vec::new(),
        Err(err) => return Err(definition_error(&err, None)),
    };
    let definition = checks.pinned(e.kind, definition);
    let at_ms = i64::try_from(ctx.backend.now_ms()).unwrap_or(i64::MAX);
    // The models before and after: an index that sent text out, or sends it now, leaves its line.
    let pins: Vec<SearchModelPin> = e.models.iter().chain(&models).cloned().collect();
    let name = e.name.clone();
    ctx.backend.index_write(IndexCommand::UpdateSearch {
        at_ms,
        collection: t.coll.id,
        definition: stored_definition(&definition, split_definition(&e.definition)?.1.as_ref())?,
        models,
        name: e.name,
    })?;
    let mut provided = pins;
    provided.sort_by(|a, b| a.name.cmp(&b.name));
    provided.dedup_by(|a, b| a.name == b.name);
    let update = (name.as_str(), teseladb_auth::audit_param::IndexChange::Update);
    audit_provider_index(ctx.backend, &t.ns, update, &provided)?;
    build(ctx, &t.ns, &t.coll)?;
    Ok(Document::new().with("ok", 1.0))
}

/// `dropSearchIndex`.
pub fn drop<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let t = target(ctx)?;
    only(ctx.cmd, DROP_SEARCH_INDEX, &[ID, NAME])?;
    let which = pick(ctx.cmd, DROP_SEARCH_INDEX, USER_COMMAND, BOTH)?.ok_or_else(|| {
        CommandError::new(UNKNOWN_ERROR, "\"userCommand\" one of [id, name] must be present")
    })?;
    let e = find(ctx.backend, &t, &which)?;
    let drop = (e.name.clone(), e.models.clone());
    ctx.backend.index_write(IndexCommand::DropSearch { collection: t.coll.id, name: e.name })?;
    let dropped = (drop.0.as_str(), teseladb_auth::audit_param::IndexChange::Drop);
    audit_provider_index(ctx.backend, &t.ns, dropped, &drop.1)?;
    lock(ctx.shared).search.forget(&e.id).map_err(|e| {
        CommandError::new(INTERNAL_ERROR, format!("cannot remove a search segment: {e}"))
    })?;
    Ok(Document::new().with("ok", 1.0))
}

/// The documents of the `$listSearchIndexes` stage on `ns` (its specification already checked
/// by the pipeline): none when the collection does not exist (measured).
pub fn stage<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    spec: &Document,
) -> Result<Vec<Document>, CommandError> {
    let stage = teseladb_exec::pipeline::LIST_SEARCH_INDEXES;
    let which = pick(spec, stage, &format!("{USER_COMMAND}.{stage}"), BOTH)?;
    let coll_ns = match views::resolve(backend, ns)? {
        Some(view) => names::ns(&ns.db, &view.collection),
        None => ns.clone(),
    };
    let Some(coll) = backend.collection(&coll_ns)? else { return Ok(Vec::new()) };
    listed(backend, shared, coll.id, which.as_ref())?
        .into_iter()
        .map(|v| match v {
            Value::Document(d) => Ok(d),
            _ => Err(CommandError::new(crate::error::INTERNAL_ERROR, "an index is a document")),
        })
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn ids_read_and_write_as_24_hex_digits() {
        let id = parse_id("6ae78b5a64236d09bf4d2903").expect("id");
        assert_eq!(hex_id(&id), "6ae78b5a64236d09bf4d2903");
        assert_eq!(parse_id("abc"), None);
        assert_eq!(parse_id("6ae78b5a64236d09bf4d29zz"), None);
    }

    /// While its first build runs, an index and its host are `BUILDING` and not queryable, with
    /// the definition being built (measured with the reference search server 1.70.6,
    /// `scratchpad/lane3m/m32.js`).
    #[test]
    fn an_index_being_built_lists_as_building() {
        let definition = Document::new().with("mappings", Document::new().with("dynamic", true));
        let e = SearchIndexEntry {
            id: [7; 12],
            collection: 1,
            name: "default".to_owned(),
            kind: SearchIndexKind::Search,
            definition: definition.to_bytes().expect("bytes"),
            status: SearchIndexStatus::Pending,
            version: 0,
            defined_ms: 1_793_559_095_123,
            models: Vec::new(),
        };
        let completed = Document::new().with(
            "mappings",
            Document::new().with("dynamic", true).with("fields", Document::new()),
        );
        let building = Served {
            version: 0,
            defined_ms: e.defined_ms,
            definition: completed.clone(),
            pins: Vec::new(),
            failure: None,
        };
        let d = described(&e, 1, None, Some(&building), None).expect("described");
        let version = Document::new()
            .with("version", 0)
            .with("createdAt", Value::DateTime(1_793_559_095_000));
        let main = Document::new()
            .with("status", "BUILDING")
            .with("queryable", false)
            .with("definitionVersion", version.clone())
            .with("definition", completed);
        let detail = Document::new()
            .with("hostname", "000000000000000000000001")
            .with("status", "BUILDING")
            .with("queryable", false)
            .with("mainIndex", main);
        let want = Document::new()
            .with("id", "070707070707070707070707")
            .with("name", "default")
            .with("type", SEARCH)
            .with("status", "BUILDING")
            .with("queryable", false)
            .with("latestDefinitionVersion", version)
            .with("latestDefinition", definition)
            .with("statusDetail", Value::Array(vec![Value::Document(detail)]));
        assert_eq!(d, want);
        // Every index carries its type, as the reference lists it: `vectorSearch` for a vector one.
        let vector = SearchIndexEntry { kind: SearchIndexKind::VectorSearch, ..e.clone() };
        let listed = described(&vector, 1, None, None, None).expect("described");
        assert_eq!(listed.get("type"), Some(&Value::from(VECTOR_SEARCH)));
        // Before the builder takes it, the catalog's `PENDING` with no `statusDetail`.
        let pending = described(&e, 1, None, None, None).expect("described");
        assert_eq!(pending.get("status"), Some(&Value::from("PENDING")));
        assert_eq!(pending.get("statusDetail"), Some(&Value::Array(Vec::new())));
    }
}
