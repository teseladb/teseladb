//! `create`, `drop`, `renameCollection`, `collMod`, `listDatabases`, `listCollections` and
//! `dropDatabase` over the catalog in Group 0 (FR-006, FR-027), with the answers of the reference
//! router 7.0 (measured): `drop` of a missing collection and a repeated `create` with the same
//! options succeed. Dropping a collection deletes its documents before Group 0 forgets its
//! identifier.

use std::collections::BTreeMap;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_meta::catalog::{CatalogCommand, CollectionEntry, DocumentLayout, Namespace};
use teseladb_meta::collection_types::CollectionKind;
use teseladb_mql::validation::{ValidationAction, ValidationLevel};
use teseladb_mql::{Expr, Filter, FilterUse, MatchContext, Pred};
use teseladb_range::read::ReadConcern;

use super::args::{self, missing};
use super::authz_collections::Generated;
use super::crud::Writer;
use super::mutation::{Bound, DocMutation, Image, Rules, from_mql};
use super::names::{self, full};
use super::query::{QueryCursor, documents_of, for_each_match, keep, target};
use super::{Backend, Ctx, index_spec, kinds, uuid, uuid_text};
use crate::error::{
    BAD_VALUE, COLLECTION_UUID_MISMATCH, CommandError, DATABASE_DIFFER_CASE, ILLEGAL_OPERATION,
    INTERNAL_ERROR, INVALID_NAMESPACE, NAMESPACE_EXISTS, NAMESPACE_NOT_FOUND,
};
use crate::types::wrong_type;
use teseladb_collation::ParsedCollation;

/// `create`.
pub const CREATE: &str = "create";
/// `drop`.
pub const DROP: &str = "drop";
/// `renameCollection`.
pub const RENAME_COLLECTION: &str = "renameCollection";
/// `renameCollection`'s `dropTarget`: a boolean, or the UUID the target must have.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DropTarget {
    No,
    Yes,
    Uuid([u8; 16]),
}

fn drop_target(cmd: &Document) -> Result<DropTarget, CommandError> {
    match cmd.get("dropTarget") {
        None | Some(Value::Boolean(false)) => Ok(DropTarget::No),
        Some(Value::Boolean(true)) => Ok(DropTarget::Yes),
        Some(Value::Binary { subtype, bytes }) => match <[u8; 16]>::try_from(bytes.as_slice()) {
            Ok(u) if *subtype == uuid::UUID_SUBTYPE => Ok(DropTarget::Uuid(u)),
            _ => Err(uuid::invalid_uuid()),
        },
        Some(v) => Err(crate::types::wrong_types(
            &format!("{RENAME_COLLECTION}.dropTarget"),
            v,
            &["bool", "binData"],
        )),
    }
}

/// `collMod`.
pub const COLL_MOD: &str = "collMod";
/// The option of `collMod` that changes an index.
const COLL_MOD_INDEX: &str = "index";
/// The option of `collMod` that only checks a conversion to `unique` (009 FR-007).
const DRY_RUN: &str = "dryRun";
/// `listDatabases`.
pub const LIST_DATABASES: &str = "listDatabases";
/// `listCollections`.
pub const LIST_COLLECTIONS: &str = "listCollections";
/// `dropDatabase`.
pub const DROP_DATABASE: &str = "dropDatabase";

/// The options `collMod` changes.
const MODIFIABLE: [&str; 9] = [
    "validator",
    "prepareConstraintValidationLevel",
    "validationLevel",
    "validationAction",
    "changeStreamPreAndPostImages",
    "expireAfterSeconds",
    "timeseries",
    "viewOn",
    "pipeline",
];

fn options_from(cmd: &Document) -> Document {
    let mut o = Document::new();
    for (k, v) in cmd.iter().skip(1).filter(|(k, _)| {
        !crate::generic::is_generic(k) && !k.starts_with('$') && *k != uuid::COLLECTION_UUID
    }) {
        o.push(k, v.clone());
    }
    o
}

pub(crate) fn options_of(c: &CollectionEntry) -> Result<Document, CommandError> {
    let mut options = stored_options(c)?;
    for hidden in HIDDEN_OPTIONS {
        options.remove(hidden);
    }
    Ok(options)
}

/// What the catalog keeps with a collection's options that is not one of them: `options_of`
/// leaves them out and a rewrite of the options (`collMod`) keeps them.
const HIDDEN_OPTIONS: [&str; 5] = [
    ID_INDEX_VERSION,
    super::sharding::SHARD_KEY,
    super::timeseries_range::EXTENDED_RANGE,
    ORDERED_IDS,
    PARTITIONS,
];

/// The option of a collection's entry that keeps its documents in `_id` order (D-153).
pub(crate) use teseladb_meta::catalog::{ORDERED_IDS, PARTITIONS};

/// Whether `ns` is a namespace of the server's own (`admin`, `config`, `local` or a `system.`
/// collection), which is not spread over partitions (D-186).
fn is_system_namespace(ns: &teseladb_meta::catalog::Namespace) -> bool {
    matches!(ns.db.as_str(), "admin" | "config" | "local") || ns.coll.starts_with("system.")
}

/// Whether `c` keeps its documents in `_id` order: a clustered collection (015 FR-009) or a
/// collection created with [`ORDERED_IDS`].
pub(crate) fn in_id_order(c: &CollectionEntry) -> Result<bool, CommandError> {
    Ok(match kinds::kind_of(c)? {
        CollectionKind::Clustered { .. } => true,
        // Spread over partitions, each partition keeps its documents in `_id` order (D-186).
        CollectionKind::Normal => {
            c.layout().map_err(|e| CommandError::new(INTERNAL_ERROR, e.0.to_owned()))?
                == DocumentLayout::IdOrder
                || c.partitions().is_ok_and(|p| p.count() > 1)
        }
        CollectionKind::Capped { .. }
        | CollectionKind::View { .. }
        | CollectionKind::TimeSeries(_) => false,
    })
}

/// The options as the catalog keeps them, with the version of the `_id` index when it is not
/// the default one.
fn stored_options(c: &CollectionEntry) -> Result<Document, CommandError> {
    Ok(Document::from(RawDoc::from_bytes(&c.options)?))
}

/// The version of the `_id` index that `create` was given in `idIndex.v` (what the reference
/// restore tool sends for a collection dumped with a version 1 index), kept with the options when
/// it is not the default one. It is not a collection option: `listCollections` shows it in
/// `idIndex`.
const ID_INDEX_VERSION: &str = "$_idIndexVersion";

/// Checks the validator options of `create` and `collMod` (`cmd`), with the messages of
/// the reference router 9.0.4 (measured).
/// Checks `changeStreamPreAndPostImages` of `create` or `collMod` (014 FR-008): an object with a
/// boolean `enabled` and nothing else (measured on the reference router 9.0.4).
fn check_images(o: &Document, cmd: &str) -> Result<(), CommandError> {
    const IMAGES: &str = "changeStreamPreAndPostImages";
    const ENABLED: &str = "enabled";
    let images = match o.get(IMAGES) {
        None => return Ok(()),
        Some(Value::Document(d)) => d,
        Some(v) => return Err(wrong_type(&format!("{cmd}.{IMAGES}"), v, "object")),
    };
    if let Some((k, _)) = images.iter().find(|(k, _)| *k != ENABLED) {
        let msg = format!("BSON field '{cmd}.{IMAGES}.{k}' is an unknown field.");
        return Err(CommandError::new(crate::error::IDL_UNKNOWN_FIELD, msg));
    }
    match images.get(ENABLED) {
        Some(Value::Boolean(_)) => Ok(()),
        Some(v) => Err(wrong_type(&format!("{cmd}.{IMAGES}.{ENABLED}"), v, "bool")),
        None => Err(CommandError::new(
            crate::error::IDL_FAILED_TO_PARSE,
            format!("BSON field '{cmd}.{IMAGES}.{ENABLED}' is missing but a required field"),
        )),
    }
}

fn check_validation(o: &Document, cmd: &str) -> Result<(), CommandError> {
    check_images(o, cmd)?;
    let enumeration = |value: &str, field: &str| {
        let msg =
            format!("Enumeration value '{value}' for field '{cmd}.{field}' is not a valid value.");
        CommandError::new(BAD_VALUE, msg)
    };
    for field in ["validationLevel", "validationAction"] {
        let name = match o.get(field) {
            Some(Value::String(s)) => s.as_str(),
            Some(v) => return Err(wrong_type(&format!("{cmd}.{field}"), v, "string")),
            None => continue,
        };
        let known = match field {
            "validationLevel" => teseladb_mql::validation::ValidationLevel::parse(name).is_ok(),
            _ => teseladb_mql::validation::ValidationAction::parse(name).is_ok(),
        };
        if !known {
            return Err(enumeration(name, field));
        }
    }
    match o.get("validator") {
        Some(Value::Document(v)) => {
            let b = v.to_bytes()?;
            let raw = RawDoc::from_bytes(&b)?;
            Filter::parse(raw, FilterUse::Validator).map_err(from_mql)?;
            Ok(())
        }
        Some(v) => Err(wrong_type(&format!("{cmd}.validator"), v, "object")),
        None => Ok(()),
    }
}

/// The `collation` option of a collection.
const COLLATION: &str = "collation";

/// Whether collection `ns` has an index of `_id`: all but a `system.profile`, which a reference
/// replica set member 9.0.4 creates without one (measured 01-11-2026: no index in `listIndexes`,
/// `collStats` nor `listCollections`).
pub(crate) fn has_id_index(ns: &Namespace) -> bool {
    ns.coll != super::profile::SYSTEM_PROFILE
}

/// Whether collection `c` is clustered by `_id` (015 FR-009).
pub(crate) fn is_clustered(c: &CollectionEntry) -> Result<bool, CommandError> {
    Ok(matches!(kinds::kind_of(c)?, CollectionKind::Clustered { .. }))
}

/// The `_id` index of collection `c` as `listIndexes` lists it. A clustered collection's is its
/// clustered index: its version, key and name, `unique`, the collection's `expireAfterSeconds`
/// and collation, and `clustered` (measured on the reference router 9.0.4 on 05-11-2026).
pub(crate) fn listed_id_index(c: &CollectionEntry) -> Result<Document, CommandError> {
    let CollectionKind::Clustered { expire_after_seconds, .. } = kinds::kind_of(c)? else {
        return id_index(c);
    };
    let options = options_of(c)?;
    let Some(Value::Document(clustered)) = options.get(CLUSTERED_INDEX) else {
        return Err(CommandError::new(INTERNAL_ERROR, "a clustered collection without its index"));
    };
    let mut index = Document::new();
    for field in ["v", "key", "name"] {
        if let Some(v) = clustered.get(field) {
            index.push(field, v.clone());
        }
    }
    index.push("unique", true);
    // An `int` when it fits (measured: `expireAfterSeconds: 30`).
    if let Some(seconds) = expire_after_seconds {
        index.push(
            EXPIRE_AFTER_SECONDS,
            i32::try_from(seconds).map_or(Value::Int64(seconds), Value::Int32),
        );
    }
    if let Some(collation) = options.get(COLLATION) {
        index.push(COLLATION, collation.clone());
    }
    Ok(index.with("clustered", true))
}

/// The option of a clustered collection's index.
const CLUSTERED_INDEX: &str = "clusteredIndex";
/// The option of a clustered collection's expiry, and the field of a TTL index.
const EXPIRE_AFTER_SECONDS: &str = "expireAfterSeconds";

/// The `_id` index of collection `c`, with the collection's collation (`listCollections`'
/// `idIndex`, `listIndexes`).
pub(crate) fn id_index(c: &CollectionEntry) -> Result<Document, CommandError> {
    let version = match stored_options(c)?.get(ID_INDEX_VERSION) {
        Some(Value::Int32(v)) => *v,
        _ => index_spec::DEFAULT_VERSION,
    };
    let mut index = Document::new()
        .with("v", version)
        .with("key", Document::new().with("_id", 1))
        .with("name", "_id_");
    if let Some(collation) = options_of(c)?.get(COLLATION) {
        index.push(COLLATION, collation.clone());
    }
    Ok(index)
}

/// `create`.
pub fn create<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let ns = target(ctx)?;
    // A member of a replica set creates them again after a drop (the reference restore tool with
    // `--drop`); they stay generated and empty there.
    if super::config_db::generated(&ns) && super::config_db::as_member(ctx.backend)? {
        return Ok(Document::new().with("ok", 1.0));
    }
    names::check_creatable(&ns)?;
    let mut options = options_from(ctx.cmd);
    // The archive rule is a record of its own (025 FR-060), never one of the options: the
    // reference restore tool gives it back as `listCollections` showed it.
    let archive = match options.remove(super::coll_mod_kinds::ARCHIVE) {
        Some(given) => super::coll_mod_kinds::create_archive(ctx.backend, given)?,
        None => None,
    };
    // So is a declared SQL schema (025 FR-019), checked as `sqlSetSchema` checks it.
    let sql_schema = match options.remove(super::sql_schema::SQL_SCHEMA_OPTION) {
        Some(given) => super::sql_schema::create_schema(ctx, &given)?,
        None => None,
    };
    super::fle::check_create(&ns.coll, &mut options)?;
    let now_secs = i64::try_from(ctx.backend.wall_ms() / 1000).unwrap_or(i64::MAX);
    let asked = kinds::check(&ns, &options, now_secs)?;
    let given_collation = match options.get(COLLATION) {
        Some(Value::Document(c)) => Some(c.clone()),
        _ => None,
    };
    check_validation(&options, CREATE)?;
    check_constraint_action(&options)?;
    // An empty validator is no validator (measured on the reference router 9.0.4 on 05-11-2026).
    if matches!(options.get(VALIDATOR), Some(Value::Document(v)) if v.is_empty()) {
        options.remove(VALIDATOR);
    }
    let mut shown = options.clone();
    if let Some(c) = &options.get(COLLATION).and_then(|v| match v {
        Value::Document(d) => Some(d.clone()),
        _ => None,
    }) {
        let parsed = parse_collation_doc(c)?;
        // The collection keeps the complete collation, and none for `simple` (measured).
        match parsed {
            ParsedCollation::Simple => {
                options.remove(COLLATION);
                shown.remove(COLLATION);
            }
            ParsedCollation::Collation(_, spec) => {
                options.insert(COLLATION, spec.to_document());
                shown.insert(COLLATION, requested_collation(&spec.to_document(), c));
            }
        }
    }
    let mut version = index_spec::DEFAULT_VERSION;
    if let Some(index) = options.remove(ID_INDEX) {
        shown.remove(ID_INDEX);
        let Value::Document(spec) = &index else {
            return Err(wrong_type(&format!("{CREATE}.{ID_INDEX}"), &index, "object"));
        };
        version = index_spec::check_id_index(spec, options.get(COLLATION), |c| {
            Ok(match parse_collation_doc(c)? {
                ParsedCollation::Simple => None,
                ParsedCollation::Collation(_, s) => Some(Value::Document(s.to_document())),
            })
        })?;
    }
    let asked_collation = match (options.get(COLLATION), &given_collation) {
        (Some(Value::Document(c)), Some(given)) => Some(requested_collation(c, given)),
        _ => None,
    };
    let options = kinds::stored(&asked, &options);
    if asked != kinds::Asked::Normal {
        shown = options.clone();
    }
    if let Some(existing) = ctx.backend.collection(&ns)? {
        let have = options_of(&existing)?;
        if let Some(answer) = kinds::existing(&ns, &have, &options, asked_collation.as_ref()) {
            return answer;
        }
        return same_options(&ns, &existing, &options, &shown);
    }
    let is_view = matches!(asked, kinds::Asked::View { .. });
    if is_view {
        kinds::check_view_definition(ctx.backend, &ns, &options)?;
    }
    let mut stored = options.clone();
    if version != index_spec::DEFAULT_VERSION {
        stored.push(ID_INDEX_VERSION, version);
    }
    // A new collection keeps its documents in `_id` order once every node reads it (D-153).
    if asked == kinds::Asked::Normal && ctx.backend.ordered_ids()? {
        stored.push(ORDERED_IDS, true);
    }
    // And spread over a partition per core of the node once every node reads them (D-186).
    let partitions = ctx.backend.new_partitions();
    if asked == kinds::Asked::Normal && partitions > 1 && !is_system_namespace(&ns) {
        stored.push(PARTITIONS, i64::from(partitions));
    }
    let bytes = stored.to_bytes()?;
    // The rule is checked against what is about to be created, before it is (025 lane R47).
    if let Some(rule) = &archive {
        let kind = teseladb_meta::collection_types::CollectionKind::of(&bytes)
            .map_err(|e| CommandError::new(crate::error::INTERNAL_ERROR, e.0.to_owned()))?;
        super::coll_mod_kinds::check_create_rule(&kind, rule)?;
    }
    let uuid = super::new_uuid(ctx.backend);
    let cmd = CatalogCommand::Create { ns: ns.clone(), uuid, options: bytes, if_absent: true };
    let created = write_adding_database(ctx.backend, &ns.db, cmd)?;
    if is_view {
        kinds::ensure_system_views(ctx.backend, &ns.db)?;
    }
    match created {
        // Another `create` won the race with other options.
        Some(c) if c.uuid != uuid => same_options(&ns, &c, &options, &shown),
        Some(c) => {
            // A time series with a meta field starts with its index (measured on 9.0.4).
            if let Some(index) =
                super::timeseries::spec_of(&c)?.as_ref().and_then(super::timeseries::default_index)
            {
                super::indexes::create_internal(ctx, &ns, &c, &index)?;
            }
            if let Some(rule) = &archive {
                let cmd = super::coll_mod_kinds::archive_rule(ctx.backend, &c, rule, false)?;
                ctx.backend.catalog_write(cmd)?;
            }
            if let Some(record) = sql_schema {
                super::sql_schema::declare_created(ctx.backend, c.id, record)?;
            }
            Ok(Document::new().with("ok", 1.0))
        }
        None => Ok(Document::new().with("ok", 1.0)),
    }
}

/// The options of schema validation.
const VALIDATOR: &str = "validator";
const VALIDATION_LEVEL: &str = "validationLevel";
const VALIDATION_ACTION: &str = "validationAction";
const PREPARE_CONSTRAINT: &str = "prepareConstraintValidationLevel";
const VALIDATION_FIELDS: [&str; 4] =
    [VALIDATOR, VALIDATION_LEVEL, VALIDATION_ACTION, PREPARE_CONSTRAINT];

/// The words before a `collMod` error of its validation options.
const SET_VALIDATION: &str = "Failed to set validation options";

/// `constraint` refuses the action `warn` (measured on the reference router 9.0.4).
fn check_constraint_action(options: &Document) -> Result<(), CommandError> {
    let constraint = options.get(VALIDATION_LEVEL) == Some(&Value::from(CONSTRAINT));
    if constraint
        && options.get(VALIDATION_ACTION) == Some(&Value::from(ValidationAction::Warn.name()))
    {
        return Err(CommandError::new(
            BAD_VALUE,
            "Validation action of 'warn' is not allowed when Validation level is 'constraint'",
        ));
    }
    Ok(())
}

/// The validation level that keeps every document of the collection valid (9.0).
const CONSTRAINT: &str = "constraint";

/// A `collMod` to `validationLevel: "constraint"` as the reference router 9.0.4 checks it
/// (measured): first every document against the validator, then that the level was `strict`.
fn check_constraint<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    c: &CollectionEntry,
    options: &Document,
    changes: &Document,
) -> Result<(), CommandError> {
    let validator = changes.get(VALIDATOR).or_else(|| options.get(VALIDATOR));
    if let Some(Value::Document(v)) =
        validator.filter(|v| !matches!(v, Value::Document(d) if d.is_empty()))
    {
        let nor = Document::new().with("$nor", vec![Value::Document(v.clone())]);
        let mut first = None;
        for_each_match(backend, documents_of(c), &nor, None, ReadConcern::Local, |_, d| {
            first = RawDoc::from_bytes(d).ok().and_then(|d| d.get("_id")).map(Value::from);
            Ok(false)
        })?;
        if let Some(id) = first {
            let msg = format!(
                "Cannot upgrade validationLevel to 'constraint': the collection contains documents that do not satisfy the validator. First offending document _id: {} Run db.{}.find({{\"$nor\": [{}]}}) to find non-compliant documents.",
                super::display(&id),
                ns.coll,
                super::display(&Value::Document(v.clone()))
            );
            return Err(CommandError::new(crate::error::CONSTRAINT_UPGRADE, msg));
        }
    }
    let strict =
        options.get(VALIDATION_LEVEL) == Some(&Value::from(ValidationLevel::Strict.name()));
    if !strict {
        return Err(CommandError::new(
            BAD_VALUE,
            "Failed to set validation options :: caused by :: validationLevel can only be changed to 'constraint' from 'strict'",
        ));
    }
    let prepared = options.get(PREPARE_CONSTRAINT).and_then(crate::types::truthy) == Some(true);
    if !prepared {
        return Err(CommandError::new(
            BAD_VALUE,
            "Failed to set validation options :: caused by :: Cannot upgrade validationLevel to 'constraint' without first setting prepareConstraintValidationLevel to true",
        ));
    }
    Ok(())
}

/// `idIndex` of `create`.
const ID_INDEX: &str = "idIndex";
/// A collation document read as the reference server reads it.
fn parse_collation_doc(c: &Document) -> Result<ParsedCollation, CommandError> {
    let b = c.to_bytes()?;
    let raw = RawDoc::from_bytes(&b)?;
    teseladb_collation::parse_collation(raw)
        .map_err(|e| CommandError::new(crate::error::code(e.code).unwrap_or(BAD_VALUE), e.message))
}

/// A collation as the error of a repeated `create` shows the request: complete, without its
/// `version`, and with `backwards` only if the client gave it (measured on the reference router
/// 9.0.4).
fn requested_collation(full: &Document, given: &Document) -> Document {
    let mut shown = full.clone();
    shown.remove("version");
    shown.remove("backwards");
    // The collation parser has already refused a `backwards` that is not a boolean.
    if let Some(Value::Boolean(b)) = given.get("backwards") {
        shown.push("backwards", *b);
    }
    shown
}

fn same_options(
    ns: &Namespace,
    c: &CollectionEntry,
    asked: &Document,
    asked_shown: &Document,
) -> Result<Document, CommandError> {
    let have = options_of(c)?;
    if &have == asked {
        return Ok(Document::new().with("ok", 1.0));
    }
    let shown = kinds::shown_existing(&have, asked, &uuid_text(&c.uuid));
    let mut asked_text = String::from("{");
    for (i, (k, v)) in asked_shown.iter().enumerate() {
        let sep = if i == 0 { " " } else { ", " };
        asked_text.push_str(&format!("{sep}{k}: {}", super::display(v)));
    }
    // An empty request is `{}` (measured on the reference router 9.0.4).
    asked_text.push_str(if asked_shown.is_empty() { "}" } else { " }" });
    let msg = format!(
        "namespace '{}' already exists, but with different options: {shown}, requested: {asked_text}",
        full(ns)
    );
    Err(CommandError::new(NAMESPACE_EXISTS, msg))
}

/// Passes a purge makes over one number of a dropped collection before it gives up on the
/// documents its deletes leave.
const PURGE_PASSES: usize = 3;

/// The node log line of a purge that found documents of its dropped collection after a pass.
pub const PURGE_LEFT: &str = "a dropped collection kept documents after its purge";

/// Deletes the documents of `span`, number `number` of a dropped collection, in passes of one read
/// of each key; after a pass that deleted something, a read of the span from its first key finds
/// nothing (007 FR-042). What it finds goes to the node's log, with the versions a read of those
/// keys gives, and the next pass deletes it again; past [`PURGE_PASSES`] the drop fails naming the
/// number, instead of answering with documents no read reaches any more.
fn purge_number<B: Backend + ?Sized>(
    backend: &mut B,
    (w, rules): (&mut Writer, &Rules),
    number: u32,
    span: &(Vec<u8>, Vec<u8>),
) -> Result<(), CommandError> {
    for pass in 1..=PURGE_PASSES {
        if !delete_pass(backend, (w, rules), span)? {
            return Ok(());
        }
        let left =
            backend.scan(&span.0, &span.1, super::crud::MODIFY_CHUNK_KEYS, ReadConcern::Local)?;
        if left.is_empty() {
            return Ok(());
        }
        note_left(backend, number, pass, &left);
    }
    let msg = format!(
        "documents of collection number {number} stayed after {PURGE_PASSES} passes of the purge of its drop"
    );
    Err(CommandError::new(crate::error::INTERNAL_ERROR, msg))
}

/// One pass of the purge over `span`: each part read after the last key of the one before and
/// deleted; whether it read a document.
fn delete_pass<B: Backend + ?Sized>(
    backend: &mut B,
    (w, rules): (&mut Writer, &Rules),
    (start, end): &(Vec<u8>, Vec<u8>),
) -> Result<bool, CommandError> {
    let (mut from, mut read) = (start.clone(), false);
    loop {
        let rows = backend.scan(&from, end, super::crud::MODIFY_CHUNK_KEYS, ReadConcern::Local)?;
        let Some((last, _)) = rows.last() else { return Ok(read) };
        read = true;
        from = last.iter().copied().chain([0]).collect();
        let keys: Vec<Vec<u8>> = rows.into_iter().map(|(k, _)| k).collect();
        let mutation = DocMutation::Delete {
            filter: Document::new(),
            multi: true,
            image: Image::None,
            rules: rules.clone(),
        };
        // A delete the range refused answers with its error, as the command's: the pass does not
        // go on past documents it left.
        let written = w.write(backend, &Bound { mutation, keys }, 0)?;
        if let Some(refused) = written.errors.into_iter().next() {
            return Err(refused.error);
        }
    }
}

/// Writes to the node's log the documents `left` that pass `pass` of a purge of number `number`
/// left, with their versions as a read of their keys gives them now.
fn note_left<B: Backend + ?Sized>(
    backend: &mut B,
    number: u32,
    pass: usize,
    left: &[(Vec<u8>, Vec<u8>)],
) {
    let keys: Vec<Vec<u8>> = left.iter().map(|(k, _)| k.clone()).collect();
    let hex: Vec<String> =
        keys.iter().map(|k| k.iter().map(|b| format!("{b:02x}")).collect()).collect();
    let versions = match backend.read_versions(&keys) {
        Ok((ts, found)) => {
            let found: Vec<_> =
                found.iter().map(|v| v.as_ref().map(|(t, b)| (*t, b.len()))).collect();
            format!("at {ts:?}: {found:?}")
        }
        Err(e) => e.errmsg,
    };
    let attr = Document::new()
        .with("number", i64::from(number))
        .with("pass", i64::try_from(pass).unwrap_or(i64::MAX))
        .with("keys", format!("{hex:?}"))
        .with("versions", versions);
    backend.log_warning(0, PURGE_LEFT, &attr);
}

/// Deletes the documents of dropped collection `c`, then tells Group 0 (`Purged`).
pub fn purge<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    c: &CollectionEntry,
) -> Result<(), CommandError> {
    super::indexes::drop_all(backend, ns, c)?;
    let mut w = Writer::internal();
    let rules = Rules { ns: full(ns), unlogged: true, ..Rules::default() };
    // The documents under every number of the collection (D-186): it is no longer in the
    // catalog that spreads a read over its partitions. One pass, each part read after the last
    // key of the one before: every node applied the drop before it answered (007 FR-001), so no
    // write adds a document behind the pass. Read again from the first key after each part, a
    // document the deletes did not remove was read and deleted again without end (in the Rust
    // driver's runs, the same three documents about ten times a second for 189 s). A read from
    // the first key after the pass checks that nothing was left ([`purge_number`]).
    for number in super::crud::partitions_of(c)?.numbers() {
        let span = documents_of(&CollectionEntry { id: number, ..c.clone() });
        purge_number(backend, (&mut w, &rules), number, &span)?;
    }
    super::capped::purge(backend, ns, c)?;
    backend.catalog_write(CatalogCommand::Purged { id: c.id })?;
    Ok(())
}

/// `drop`.
pub fn drop<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let ns = target(ctx)?;
    if super::oplog::is_oplog(&ns) {
        return Err(super::oplog::drop_refused());
    }
    // A member of a replica set drops them; they stay generated and empty there.
    if super::config_db::generated(&ns) && super::config_db::as_member(ctx.backend)? {
        return Ok(Document::new().with("ok", 1.0));
    }
    names::check_droppable(&ns)?;
    if let Some(u) = uuid::expected(ctx.cmd, DROP)? {
        uuid::check(ctx.backend, &ns, u)?;
    }
    let member = super::config_db::as_member(ctx.backend)?;
    let Some(c) = ctx.backend.collection(&ns)? else {
        // Measured on the reference router 9.0.4: the database has no entry either. A member says
        // nothing more (measured on a replica set of 9.0.4, 03-11-2026).
        if !member && !has_database(ctx.backend, &ns.db)? {
            return Ok(Document::new().with("info", "database does not exist").with("ok", 1.0));
        }
        return Ok(Document::new().with("ok", 1.0));
    };
    super::write_block::ddl(ctx.backend, &ns.db)?;
    // A member gives the indexes a collection had and its namespace; a view only the namespace
    // (measured on a replica set of 9.0.4, 03-11-2026); the reference router neither.
    let mut reply = Document::new();
    if member {
        if !matches!(kinds::kind_of(&c)?, CollectionKind::View { .. }) {
            reply.push("nIndexesWas", super::indexes::count(ctx.backend, &c)?);
        }
        reply.push("ns", names::full(&ns));
    }
    ctx.backend.catalog_write(CatalogCommand::Drop { ns: ns.clone() })?;
    purge(ctx.backend, &ns, &c)?;
    // `system.views` holds the views of its database: they go with it (measured on 9.0.4).
    if ns.coll == kinds::SYSTEM_VIEWS {
        for view in kinds::views_of(ctx.backend, &ns.db)? {
            ctx.backend.catalog_write(CatalogCommand::Drop { ns: view })?;
        }
    }
    Ok(reply.with("ok", 1.0))
}

/// Prefix of the bucket namespaces of the reference server's time series before 9.0.
const BUCKETS_PREFIX: &str = "system.buckets.";

/// `renameCollection` (on `admin`).
pub fn rename<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let from_text = match ctx.first() {
        Value::String(s) => s.clone(),
        v => return Err(wrong_type("renameCollection.renameCollection", v, "string")),
    };
    if ctx.db != super::admin::ADMIN_DB {
        return Err(CommandError::new(
            crate::error::UNAUTHORIZED,
            "renameCollection may only be run against the admin database.",
        ));
    }
    let to_text = args::string(ctx.cmd, RENAME_COLLECTION, "to")?
        .ok_or_else(|| missing(RENAME_COLLECTION, "to"))?
        .to_owned();
    let drop_target = drop_target(ctx.cmd)?;
    let invalid = |t: &str| {
        CommandError::new(INVALID_NAMESPACE, format!("Invalid namespace specified '{t}'"))
    };
    let from = names::parse_full(&from_text).ok_or_else(|| invalid(&from_text))?;
    let to = names::parse_full(&to_text).ok_or_else(|| invalid(&to_text))?;
    names::check(&from)?;
    names::check(&to)?;
    if from.db == CONFIG_DB || to.db == CONFIG_DB {
        let msg = "Can't rename a collection in the config database";
        return Err(CommandError::new(ILLEGAL_OPERATION, msg));
    }
    // Into a `system.` namespace a rename fails as an illegal operation (measured on a reference
    // replica set member 9.0.4, 02-11-2026), whether the source exists or not.
    if to.coll.starts_with(BUCKETS_PREFIX) {
        let msg = format!(
            "Cannot rename non timeseries buckets collection '{from_text}' to a timeseries buckets namespace '{to_text}'."
        );
        return Err(CommandError::new(ILLEGAL_OPERATION, msg));
    }
    names::check_writable(&to).map_err(|e| match to.coll.starts_with("system.") {
        true => CommandError::new(
            ILLEGAL_OPERATION,
            format!("error with target namespace: {}", e.errmsg),
        ),
        false => e,
    })?;
    if from == to {
        return Err(CommandError::new(ILLEGAL_OPERATION, "Can't rename a collection to itself"));
    }
    if let Some(u) = uuid::expected(ctx.cmd, RENAME_COLLECTION)? {
        uuid::check(ctx.backend, &from, u)?;
    }
    let Some(source) = ctx.backend.collection(&from)? else {
        let msg = format!("Collection {from_text} doesn't exist.");
        return Err(missing_namespace(ctx.backend, &from, msg)?);
    };
    let target_coll = ctx.backend.collection(&to)?;
    if let DropTarget::Uuid(u) = drop_target
        && target_coll.as_ref().is_none_or(|t| t.uuid != u)
    {
        return Err(CommandError::new(
            COLLECTION_UUID_MISMATCH,
            "Collection UUID does not match that specified",
        ));
    }
    let drop_target = drop_target != DropTarget::No;
    if target_coll.is_some() && !drop_target {
        return Err(CommandError::new(
            NAMESPACE_EXISTS,
            format!("Target collection {to_text} exists but dropTarget is not set"),
        ));
    }
    super::write_block::ddl(ctx.backend, &from.db)?;
    let uuid = super::new_uuid(ctx.backend);
    let rename = CatalogCommand::Rename { from, to: to.clone(), drop_target, uuid };
    write_adding_database(ctx.backend, &to.db, rename)?;
    if let Some(t) = target_coll.filter(|t| t.id != source.id) {
        purge(ctx.backend, &to, &t)?;
    }
    Ok(Document::new().with("ok", 1.0))
}

/// `collMod`.
pub fn coll_mod<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let ns = target(ctx)?;
    let expected_uuid = uuid::expected(ctx.cmd, COLL_MOD)?;
    let mut changes = options_from(ctx.cmd);
    super::coll_mod_kinds::check_combined(&changes)?;
    // `index` changes one index (009 FR-007); the other options change the collection.
    let index_change = changes.remove(COLL_MOD_INDEX);
    let dry_run =
        super::index_mod::dry_run(changes.remove(DRY_RUN).as_ref(), index_change.is_some())?;
    let capped = super::coll_mod_kinds::capped_limits(&mut changes)?;
    let archive = changes.remove(super::coll_mod_kinds::ARCHIVE);
    for (k, _) in changes.iter() {
        if !MODIFIABLE.contains(&k) {
            return Err(CommandError::new(
                crate::error::IDL_UNKNOWN_FIELD,
                format!("BSON field 'collMod.{k}' is an unknown field."),
            ));
        }
    }
    check_validation(&changes, COLL_MOD)?;
    if let Some(u) = expected_uuid {
        uuid::check(ctx.backend, &ns, u)?;
    }
    let Some(c) = ctx.backend.collection(&ns)? else {
        let msg = format!("namespace does not exist: {}", full(&ns));
        return Err(missing_namespace(ctx.backend, &ns, msg)?);
    };
    // The archive rule is a record of its own (025 FR-060), not one of the options.
    if let Some(asked) = archive {
        let others = !changes.is_empty() || index_change.is_some() || capped.is_some();
        let cmd = super::coll_mod_kinds::archive_rule(ctx.backend, &c, &asked, others)?;
        super::write_block::ddl(ctx.backend, &ns.db)?;
        ctx.backend.catalog_write(cmd)?;
        return Ok(Document::new().with("ok", 1.0));
    }
    let special =
        super::coll_mod_kinds::definition(ctx.backend, &ns, &c, &changes, index_change.is_some())?;
    if let Some(options) = special {
        let bytes = options.to_bytes()?;
        if bytes != c.options {
            super::write_block::ddl(ctx.backend, &ns.db)?;
            let description = changes.to_bytes()?;
            ctx.backend.catalog_write(CatalogCommand::Modify {
                ns,
                options: bytes,
                description,
            })?;
        }
        return Ok(Document::new().with("ok", 1.0));
    }
    let index_reply = match &index_change {
        Some(change) => {
            let how = super::index_mod::Modify { dry_run, collection_changes: !changes.is_empty() };
            super::index_mod::modify_index(ctx.backend, &ns, &c, change, how)?
        }
        None => Document::new(),
    };
    if index_change.is_some() && changes.is_empty() {
        return Ok(index_reply.with("ok", 1.0));
    }
    let mut options = options_of(&c)?;
    if let Some(limits) = capped {
        super::coll_mod_kinds::resize(&c, &mut options, limits)?;
    }
    let constraint_now = options.get(VALIDATION_LEVEL) == Some(&Value::from(CONSTRAINT));
    if constraint_now && changes.get(VALIDATOR).is_some() {
        return Err(CommandError::new(
            BAD_VALUE,
            "Failed to set validation options :: caused by :: Validator cannot be changed when Validation level is 'constraint'",
        ));
    }
    let upgrade = changes.get(VALIDATION_LEVEL) == Some(&Value::from(CONSTRAINT));
    if upgrade && !constraint_now {
        check_constraint(ctx.backend, &ns, &c, &options, &changes)?;
    }
    for (k, v) in changes.iter().filter(|(k, _)| *k != kinds::EXPIRE) {
        options.insert(k, v.clone());
    }
    if let Some(v) = changes.get(kinds::EXPIRE) {
        let now_secs = i64::try_from(ctx.backend.wall_ms() / 1000).unwrap_or(i64::MAX);
        options = super::coll_mod_kinds::expiry(&c, options, v, now_secs)?;
    }
    check_constraint_action(&options).map_err(|e| {
        CommandError::new(BAD_VALUE, format!("{SET_VALIDATION} :: caused by :: {}", e.errmsg))
    })?;
    // A change of validation writes both its level and its action, and drops an empty
    // validator (measured on the reference router 9.0.4).
    if VALIDATION_FIELDS.iter().any(|f| changes.get(f).is_some()) {
        if matches!(options.get(VALIDATOR), Some(Value::Document(v)) if v.is_empty()) {
            options.remove(VALIDATOR);
        }
        for (field, default) in [
            (VALIDATION_LEVEL, ValidationLevel::Strict.name()),
            (VALIDATION_ACTION, ValidationAction::Error.name()),
        ] {
            let value = options.remove(field).unwrap_or_else(|| Value::from(default));
            options.push(field, value);
        }
    }
    // The preparation of `constraint` is kept while true and ends with the upgrade.
    let prepared = options.get(PREPARE_CONSTRAINT).and_then(crate::types::truthy) == Some(true);
    options.remove(PREPARE_CONSTRAINT);
    if prepared && !upgrade {
        options.push(PREPARE_CONSTRAINT, true);
    }
    let stored = stored_options(&c)?;
    for hidden in HIDDEN_OPTIONS {
        if let Some(v) = stored.get(hidden) {
            options.push(hidden, v.clone());
        }
    }
    let bytes = options.to_bytes()?;
    super::write_block::ddl(ctx.backend, &ns.db)?;
    let description = changes.to_bytes()?;
    ctx.backend.catalog_write(CatalogCommand::Modify { ns, options: bytes, description })?;
    Ok(index_reply.with("ok", 1.0))
}

/// Whether `doc` matches the command's `filter`, if it has one.
pub(crate) fn passes(filter: Option<&Document>, doc: &Document) -> Result<bool, CommandError> {
    let Some(f) = filter else { return Ok(true) };
    let fb = f.to_bytes_with(crate::msg::command_limits())?;
    let db = doc.to_bytes()?;
    let raw = RawDoc::from_bytes_with(&fb, crate::msg::command_limits())?;
    let filter = Filter::parse(raw, FilterUse::Query).map_err(from_mql)?;
    let ctx = MatchContext { collation: None, ext: &super::engines::NodeExtensions, vars: None };
    filter.matches(RawDoc::from_bytes(&db)?, &ctx).map_err(from_mql)
}

/// Bytes of a storage block: a collection's size is counted in whole blocks.
pub const BLOCK_BYTES: u64 = 4096;

/// Databases the reference router always lists.
const ALWAYS_LISTED: [&str; 2] = [super::admin::ADMIN_DB, CONFIG_DB];

/// The `sizeOnDisk` of a collection storing `stored` bytes of keys and documents: whole blocks,
/// at least one, and one block for its `_id` index (an empty collection takes 8192 bytes in
/// the reference storage engine, measured on 9.0.4).
pub fn collection_size(stored: u64) -> u64 {
    stored.div_ceil(BLOCK_BYTES).max(1) * BLOCK_BYTES + BLOCK_BYTES
}

/// Whether the catalog has database `db`, with or without collections (D-077).
pub(crate) fn has_database<B: Backend + ?Sized>(
    backend: &mut B,
    db: &str,
) -> Result<bool, CommandError> {
    Ok(backend.databases()?.iter().any(|d| d == db))
}

/// The error of a command on a collection that does not exist: `msg`, or, when its database is
/// not in the catalog either, the one the reference router 9.0.4 gives (measured), which is the
/// router's: no shard gets the command (`dropIndexes` answers it as any error, measured on
/// 04-11-2026).
pub(crate) fn missing_namespace<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    msg: String,
) -> Result<CommandError, CommandError> {
    if has_database(backend, &ns.db)? {
        return Ok(CommandError::new(NAMESPACE_NOT_FOUND, msg));
    }
    let msg = format!("database {} not found", ns.db);
    Ok(CommandError::new(NAMESPACE_NOT_FOUND, msg).parsed())
}

/// Runs `cmd`, which may add database `db` to the catalog. When Group 0 refuses it because
/// another database differs from `db` only in case, the error names both, as the reference server's
/// 13297; if that database is gone by then, Group 0's refusal goes as it is. Either way it is the
/// router's error: the reference router 9.0.4 refuses the database before any shard
/// (`createIndexes` gives it without `raw`, measured on 04-11-2026).
pub(crate) fn write_adding_database<B: Backend + ?Sized>(
    backend: &mut B,
    db: &str,
    cmd: CatalogCommand,
) -> Result<Option<CollectionEntry>, CommandError> {
    super::write_block::ddl(backend, db)?;
    let refused = match backend.catalog_write(cmd) {
        Err(e) if e.code == DATABASE_DIFFER_CASE => e.parsed(),
        other => return other,
    };
    let have = backend.databases()?.into_iter().find(|d| d != db && d.eq_ignore_ascii_case(db));
    Err(have.map_or(refused, |have| {
        let msg = format!(
            "Database {db} could not be created :: caused by :: can't have 2 databases that \
             just differ on case  have: {have} want to add: {db}"
        );
        CommandError::new(DATABASE_DIFFER_CASE, msg).parsed()
    }))
}

/// Records database `db` before a write to it runs, as the reference router creates its entry in
/// `config.databases` for any write, also one that writes nothing (D-077, measured on 9.0.4).
pub(crate) fn ensure_database<B: Backend + ?Sized>(
    backend: &mut B,
    db: &str,
) -> Result<(), CommandError> {
    if has_database(backend, db)? {
        return Ok(());
    }
    write_adding_database(backend, db, CatalogCommand::CreateDatabase { db: db.to_owned() })
        .map(|_| ())
}

/// Whether the reference router lists a database without collections under `filter` (measured on
/// 9.0.4): with no filter, or with one that parses to a single predicate on `name` that is neither
/// a negation (`$ne`, `$nin`, `$not`) nor a conjunction (`$and`, two operators). The predicate
/// still has to match the entry.
fn lists_empty(filter: Option<&Document>) -> Result<bool, CommandError> {
    let Some(f) = filter else { return Ok(true) };
    let bytes = f.to_bytes_with(crate::msg::command_limits())?;
    let raw = RawDoc::from_bytes_with(&bytes, crate::msg::command_limits())?;
    let parsed = Filter::parse(raw, FilterUse::Query).map_err(from_mql)?;
    Ok(matches!(
        parsed.expr(),
        Expr::Field { path, pred } if path == "name" && !matches!(pred, Pred::And(_) | Pred::Not(_))
    ))
}

/// `listDatabases` (on `admin`): `admin` and `config` always, and each database of the catalog
/// with the size of its collections in blocks of stored bytes, not of compressed files; with
/// `nameOnly` the sizes are not read. A database without collections (D-077) shows
/// `sizeOnDisk: 0` and `empty: true`, as the reference router shows a database of
/// `config.databases` that no shard reports.
pub fn list_databases<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let name_only = args::safe_bool(
        ctx.cmd,
        LIST_DATABASES,
        "nameOnly",
        &crate::types::LIST_DATABASES_SAFE_BOOL_TYPES,
    )?
    .unwrap_or(false);
    let filter = args::doc(ctx.cmd, LIST_DATABASES, "filter")?.cloned();
    // After its fields are read (measured).
    if ctx.db != super::admin::ADMIN_DB {
        return Err(CommandError::new(
            crate::error::UNAUTHORIZED,
            "listDatabases may only be run against the admin database.",
        ));
    }
    let mut sizes: BTreeMap<String, Option<u64>> =
        ALWAYS_LISTED.iter().map(|db| ((*db).to_owned(), Some(0))).collect();
    if lists_empty(filter.as_ref())? {
        for db in ctx.backend.databases()? {
            sizes.entry(db).or_insert(None);
        }
    }
    for (ns, c) in ctx.backend.collections()? {
        let size = if name_only {
            0
        } else {
            let (start, end) = documents_of(&c);
            collection_size(ctx.backend.stored_bytes(&start, &end)?)
        };
        let sum = sizes.entry(ns.db).or_insert(None).get_or_insert(0);
        *sum += size;
    }
    let only = super::authorize::database_filter(ctx.backend, ctx.cmd);
    sizes.retain(|db, _| super::authorize::database_shown(only.as_deref(), db));
    // With sizes the reference router lists in name order; with `nameOnly`, `admin` and `config`
    // and then `config.databases` in the order its entries were added (measured on 9.0.4).
    let mut order: Vec<String> = Vec::new();
    if name_only {
        let added = ctx.backend.databases()?;
        for db in ALWAYS_LISTED.iter().map(|d| (*d).to_owned()).chain(added) {
            if sizes.contains_key(&db) && !order.contains(&db) {
                order.push(db);
            }
        }
    } else {
        order.extend(sizes.keys().cloned());
    }
    let mut out = Vec::new();
    let mut total = 0u64;
    for db in order {
        let size = sizes.get(&db).copied().flatten();
        let on_config = ALWAYS_LISTED.contains(&db.as_str());
        let entry = if name_only {
            Document::new().with("name", db)
        } else if let Some(size) = size {
            // `admin` and `config` hold internal collections even when the catalog has none.
            let size = size.max(collection_size(0));
            Document::new()
                .with("name", db)
                .with("sizeOnDisk", i64::try_from(size).unwrap_or(i64::MAX))
                .with("empty", false)
        } else {
            Document::new().with("name", db).with("sizeOnDisk", 0i64).with("empty", true)
        };
        if passes(filter.as_ref(), &entry)? {
            // `totalSize` counts only what the filter lets through (measured).
            let mut entry = entry;
            if let (false, Some(size)) = (name_only, size) {
                let size = size.max(collection_size(0));
                total += size;
                // Where its data is, after the filter (measured): `admin` and `config` on the
                // config server, the others on the node (D-102).
                let shard = match on_config {
                    true => super::admin::CONFIG_SHARD.to_owned(),
                    false => super::shard_name(ctx.backend.node()),
                };
                let at = i64::try_from(size).unwrap_or(i64::MAX);
                entry.push("shards", Document::new().with(shard.as_str(), at));
            }
            out.push(Value::Document(entry));
        }
    }
    let mut reply = Document::new().with("databases", out);
    if !name_only {
        reply.push("totalSize", i64::try_from(total).unwrap_or(i64::MAX));
        reply.push("totalSizeMb", i64::try_from(total >> 20).unwrap_or(i64::MAX));
    }
    reply.push("ok", 1.0);
    Ok(reply)
}

/// `listCollections`.
pub fn list_collections<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
) -> Result<Document, CommandError> {
    let name_only = args::bool_field(ctx.cmd, LIST_COLLECTIONS, "nameOnly")?.unwrap_or(false);
    let filter = args::doc(ctx.cmd, LIST_COLLECTIONS, "filter")?.cloned();
    let batch = match args::doc(ctx.cmd, LIST_COLLECTIONS, "cursor")? {
        Some(c) => args::int(c, "cursor", "batchSize")?.map(|n| usize::try_from(n).unwrap_or(0)),
        None => None,
    };
    let db = ctx.db.to_owned();
    let only = super::authorize::collection_filter(ctx.backend, &db, ctx.cmd);
    let mut docs = Vec::new();
    // The reference router lists `config` from its config server, which does not hold the record of
    // sessions; a member of a replica set holds it (006 FR-038).
    let hide_sessions =
        db == super::config_db::CONFIG_DB && !super::config_db::as_member(ctx.backend)?;
    for (ns, c) in ctx.backend.collections()?.into_iter().filter(|(ns, _)| ns.db == db) {
        if !super::authorize::collection_shown(only.as_deref(), &db, &ns.coll)
            || (hide_sessions && super::sharding::is_sessions_record(&ns))
        {
            continue;
        }
        let kind = kinds::kind_of(&c)?;
        let mut d = Document::new().with("name", ns.coll.as_str()).with("type", kind.type_name());
        if !name_only {
            let mut options = options_of(&c)?;
            if let Some(a) = super::coll_mod_kinds::archive_doc(ctx.backend, c.id) {
                options.push(super::coll_mod_kinds::ARCHIVE, a);
            }
            if let Some(s) = super::sql_schema::listed_schema(ctx.backend, c.id) {
                options.push(super::sql_schema::SQL_SCHEMA_OPTION, s);
            }
            d.push("options", options);
            let uuid = Value::Binary { subtype: 4, bytes: c.uuid.to_vec() };
            // A view has no UUID, and only normal and capped collections an `_id` index
            // (measured on the reference router 9.0.4).
            match kind {
                CollectionKind::View { .. } => {
                    d.push("info", Document::new().with("readOnly", true))
                }
                _ => d.push("info", Document::new().with("readOnly", false).with("uuid", uuid)),
            }
            if matches!(kind, CollectionKind::Normal | CollectionKind::Capped { .. })
                && has_id_index(&ns)
            {
                d.push("idIndex", id_index(&c)?);
            }
        }
        if passes(filter.as_ref(), &d)? {
            docs.push(d);
        }
    }
    // The users, roles and versions of `admin`, generated from Group 0 (013 FR-030).
    if db == super::admin::ADMIN_DB {
        for g in Generated::ALL {
            if !g.exists(ctx.backend)?
                || !super::authorize::collection_shown(only.as_deref(), &db, g.name())
            {
                continue;
            }
            let mut d = Document::new().with("name", g.name()).with("type", "collection");
            if !name_only {
                let uuid = Value::Binary { subtype: 4, bytes: g.uuid().to_vec() };
                d.push("options", Document::new());
                d.push("info", Document::new().with("readOnly", false).with("uuid", uuid));
                d.push("idIndex", g.indexes().remove(0));
            }
            if passes(filter.as_ref(), &d)? {
                docs.push(d);
            }
        }
    }
    // The collections of `config` that show the cluster, generated from Group 0 (007 FR-017).
    if db == super::config_db::CONFIG_DB {
        let member = super::config_db::as_member(ctx.backend)?;
        for name in super::config_db::LISTED {
            if member && super::config_db::NOT_ON_A_MEMBER.contains(&name) {
                continue;
            }
            let shown = super::authorize::collection_shown(only.as_deref(), &db, name);
            let d = super::config_db::listed(name, name_only);
            if shown && passes(filter.as_ref(), &d)? {
                docs.push(d);
            }
        }
    }
    // `local.oplog.rs`, `startup_log` and `system.replset` (018 FR-009, FR-010).
    if db == super::local_db::LOCAL_DB {
        for d in super::local_db::listed(ctx.backend, name_only)? {
            let name = match d.get("name") {
                Some(Value::String(n)) => n.clone(),
                _ => String::new(),
            };
            let shown = super::authorize::collection_shown(only.as_deref(), &db, &name);
            if shown && passes(filter.as_ref(), &d)? {
                docs.push(d);
            }
        }
    }
    let ns_text = format!("{db}.$cmd.listCollections");
    let mut state = QueryCursor::buffered(docs);
    let (first, short) = state.batch(ctx.backend, batch.or(Some(usize::MAX)))?;
    let id = keep(ctx, &ns_text, state, short, false)?;
    // `listCollections` writes the cursor's fields in this order (measured on the reference router
    // 9.0).
    let docs: Vec<Value> = first.into_iter().map(Value::Document).collect();
    let cursor = Document::new().with("id", id).with("ns", ns_text).with("firstBatch", docs);
    Ok(Document::new().with("cursor", cursor).with("ok", 1.0))
}

/// The cluster's own database.
const CONFIG_DB: &str = "config";

/// `listIndexes`.
pub const LIST_INDEXES: &str = "listIndexes";

/// `listIndexes`: the `_id` index, then the secondary indexes that are ready (009).
pub fn list_indexes<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let ns = match ctx.first() {
        Value::String(s) => {
            let ns = names::ns(ctx.db, s);
            names::check(&ns)?;
            ns
        }
        v => {
            let msg = format!("Collection name has invalid type {}", crate::types::type_name(v));
            return Err(CommandError::new(crate::error::INVALID_NAMESPACE, msg));
        }
    };
    let batch = match args::doc(ctx.cmd, LIST_INDEXES, "cursor")? {
        Some(c) => args::int(c, "cursor", "batchSize")?.map(|n| usize::try_from(n).unwrap_or(0)),
        None => None,
    };
    let build_info =
        args::bool_field(ctx.cmd, LIST_INDEXES, "includeIndexBuildInfo")?.unwrap_or(false);
    let ns_text = full(&ns);
    if let Some(g) = Generated::of(&ns) {
        let mut state = QueryCursor::buffered(g.indexes());
        let (first, short) = state.batch(ctx.backend, batch.or(Some(usize::MAX)))?;
        let id = keep(ctx, &ns_text, state, short, false)?;
        let docs: Vec<Value> = first.into_iter().map(Value::Document).collect();
        let cursor = Document::new().with("id", id).with("ns", ns_text).with("firstBatch", docs);
        return Ok(Document::new().with("cursor", cursor).with("ok", 1.0));
    }
    let Some(c) = ctx.backend.collection(&ns)? else {
        let msg = format!("ns does not exist: {ns_text}");
        return Err(missing_namespace(ctx.backend, &ns, msg)?);
    };
    kinds::not_a_view(&ns, &c)?;
    let raw = matches!(ctx.cmd.get("rawData"), Some(Value::Boolean(true)));
    let specs = match super::timeseries::spec_of(&c)? {
        // A time series has no `_id_` index; without `rawData` its indexes name the
        // measurements' fields (015 FR-008).
        Some(ts) => super::indexes::listed(ctx.backend, &c)?
            .into_iter()
            .filter_map(|s| if raw { Some(s) } else { super::timeseries::user_index(&ts, &s) })
            .collect(),
        None => {
            let mut specs = match has_id_index(&ns) {
                true => vec![listed_id_index(&c)?],
                false => Vec::new(),
            };
            specs.extend(super::indexes::listed(ctx.backend, &c)?);
            specs
        }
    };
    let entries = specs
        .into_iter()
        .map(|index| if build_info { Document::new().with("spec", index) } else { index })
        .collect();
    let mut state = QueryCursor::buffered(entries);
    let (first, short) = state.batch(ctx.backend, batch.or(Some(usize::MAX)))?;
    let id = keep(ctx, &ns_text, state, short, false)?;
    // The cursor's fields in this order (measured on the reference router 9.0.4).
    let docs: Vec<Value> = first.into_iter().map(Value::Document).collect();
    let cursor = Document::new().with("id", id).with("ns", ns_text).with("firstBatch", docs);
    Ok(Document::new().with("cursor", cursor).with("ok", 1.0))
}

/// `dropDatabase`.
pub fn drop_database<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let db = ctx.db.to_owned();
    names::check(&names::ns(&db, "x"))?;
    names::check_db_droppable(&db)?;
    let doomed: Vec<(Namespace, CollectionEntry)> =
        ctx.backend.collections()?.into_iter().filter(|(ns, _)| ns.db == db).collect();
    // A database without collections is still in the catalog until it is dropped (D-077).
    if !doomed.is_empty() || has_database(ctx.backend, &db)? {
        if !doomed.is_empty() {
            super::write_block::ddl(ctx.backend, &db)?;
        }
        ctx.backend.catalog_write(CatalogCommand::DropDatabase { db: db.clone() })?;
        for (ns, c) in &doomed {
            purge(ctx.backend, ns, c)?;
        }
    }
    // `config.databases` forgets it, primary included (018 FR-005).
    super::primaries::forget(ctx.backend, &db)?;
    Ok(Document::new().with("ok", 1.0))
}
