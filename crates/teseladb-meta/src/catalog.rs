//! The catalog in Group 0 (006 FR-027, 007 data model §1 and contract `catalog.md`): the
//! collections of each database with their identifier (`u32`, never reused), their UUID in the
//! reference server and their options as the BSON document the client gave. The proposer generates the
//! UUID, so applying stays deterministic. A dropped collection's identifier waits in
//! [`Catalog::dropped`] until its documents are deleted (`Purged`). A database stays in
//! [`Catalog::databases`] from its first collection until `dropDatabase`, also with no collection
//! left, as `config.databases` of a reference router (D-077). Each collection may have a dictionary
//! of field names (003 FR-022), by its identifier, which a rename keeps and a drop removes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use teseladb_keys::fields::FieldNumbers;

use teseladb_hlc::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder};

use crate::archive::{ArchiveRule, ArchiveState, ManifestEntry};
pub use crate::sql_schema::{SqlSchemaEntry, SqlSchemaRecord, SqlSchemaSource};

/// A collection's namespace.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Namespace {
    /// Database.
    pub db: String,
    /// Collection.
    pub coll: String,
}

/// A collection of the catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollectionEntry {
    /// Identifier, never reused.
    pub id: u32,
    /// The reference server's UUID.
    pub uuid: [u8; 16],
    /// Options (`validator`, `validationLevel`, `collation`, …) as a BSON document.
    pub options: Vec<u8>,
    /// Group 0 index of its creation.
    pub created_index: u64,
    /// Its tenant, which its keys carry (007 FR-025): the one of its qualified database name
    /// (`crate::tenants::split_db`). An answer that travels without it, such as a forwarded
    /// change's, gives the default one, and whoever knows the namespace sets it.
    pub tenant: u32,
}

/// The option of a collection's entry that keeps its documents in `_id` order without hash
/// bucket (003 FR-012, D-153): set when it is created while every node reads that layout. It is
/// not a collection option: `listCollections` does not show it and `collMod` carries it over.
pub const ORDERED_IDS: &str = "$orderedIds";

/// The option of a collection's entry that spreads it over partitions (003 FR-012, D-186): their
/// number, from 1 to [`teseladb_keys::partition::MAX_PARTITIONS`]. The catalog gives the
/// collection that many consecutive collection numbers. Not a collection option either.
pub const PARTITIONS: &str = "$partitions";

/// How a collection without shard key, capping or clustering keys its documents (003 FR-012).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentLayout {
    /// `01 · tenant · collection · 0 · bucket · enc(_id)`: a collection created before D-153, or
    /// while some node did not read the `_id` order.
    Buckets,
    /// `01 · tenant · collection · 0 · enc(_id)`, in `_id` order (D-153).
    IdOrder,
}

impl CollectionEntry {
    /// Its collection numbers (003 FR-012, D-186): those of the partitions it was created with,
    /// or its one number.
    pub fn partitions(
        &self,
    ) -> Result<teseladb_keys::partition::Partitions, crate::collection_types::KindError> {
        use teseladb_keys::partition::{MAX_PARTITIONS, Partitions};
        const BAD: crate::collection_types::KindError =
            crate::collection_types::KindError("a partition count outside 1 to 64");
        let options = teseladb_bson::RawDoc::from_bytes(&self.options)
            .map_err(|_| crate::collection_types::KindError("options that are not BSON"))?;
        let count = match options.get(PARTITIONS) {
            None => return Ok(Partitions::single(self.id)),
            Some(teseladb_bson::RawValue::Int32(n)) => i64::from(n),
            Some(teseladb_bson::RawValue::Int64(n)) => n,
            Some(_) => return Err(BAD),
        };
        let count = u8::try_from(count).ok().filter(|n| (1..=MAX_PARTITIONS).contains(n));
        count.map(|n| Partitions::new(self.id, n)).ok_or(BAD)
    }

    /// The layout of its documents, from [`ORDERED_IDS`] in its options; without it, the hash
    /// bucket the collection was created with.
    pub fn layout(&self) -> Result<DocumentLayout, crate::collection_types::KindError> {
        let options = teseladb_bson::RawDoc::from_bytes(&self.options)
            .map_err(|_| crate::collection_types::KindError("options that are not BSON"))?;
        Ok(match options.get(ORDERED_IDS) {
            Some(teseladb_bson::RawValue::Boolean(true)) => DocumentLayout::IdOrder,
            _ => DocumentLayout::Buckets,
        })
    }
}

/// Why a catalog command did not change anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogError {
    /// The namespace already has a collection.
    NamespaceExists,
    /// The namespace has no collection.
    NamespaceNotFound,
    /// The collection already has an index with that name (007, kind 41).
    IndexExists,
    /// No such index (007, kind 41).
    IndexNotFound,
    /// The command adds a database whose name differs only in case from one of the catalog
    /// (13297 `DatabaseDifferCase` in the reference server).
    DatabaseDifferCase,
    /// An archive rule with another field while the manifest has entries (025 FR-061, 72).
    ArchiveHasEntries,
    /// A manifest entry for a collection without archive rule: the job raced with its removal,
    /// and the object stays as garbage (025 FR-061).
    ArchiveWithoutRule,
    /// `purge` of a manifest with released entries: a release cannot be undone (025, 72).
    ArchiveReleased,
}

/// A catalog command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogCommand {
    /// Creates a collection; with `if_absent` (an implicit creation) an existing one is the
    /// result instead of an error.
    Create {
        /// Namespace.
        ns: Namespace,
        /// Its UUID.
        uuid: [u8; 16],
        /// Options.
        options: Vec<u8>,
        /// Implicit creation.
        if_absent: bool,
    },
    /// Drops a collection.
    Drop {
        /// Namespace.
        ns: Namespace,
    },
    /// Renames a collection; to another database it gets `uuid`.
    Rename {
        /// Source.
        from: Namespace,
        /// Target.
        to: Namespace,
        /// Drop an existing target.
        drop_target: bool,
        /// UUID for a move to another database.
        uuid: [u8; 16],
    },
    /// Replaces a collection's options.
    Modify {
        /// Namespace.
        ns: Namespace,
        /// New options.
        options: Vec<u8>,
        /// What `collMod` asked for, as a BSON document (empty: not known), for the `modify`
        /// event of change streams (014 FR-014).
        description: Vec<u8>,
    },
    /// Drops every collection of a database.
    DropDatabase {
        /// Database.
        db: String,
    },
    /// Records a database without creating a collection: a write to a database that has none
    /// (the reference router creates its entry in `config.databases`, D-077).
    CreateDatabase {
        /// Database.
        db: String,
    },
    /// The documents of dropped collection `id` are deleted.
    Purged {
        /// Collection identifier.
        id: u32,
    },
    /// Gives numbers to field names in the dictionary of a collection (003 FR-022): a
    /// collection without one gets it with identifier `dictionary`; one that has it keeps its own.
    AddFieldNames {
        /// Collection identifier.
        collection: u32,
        /// The identifier of the dictionary, if the collection has none yet.
        dictionary: u32,
        /// The names, in the order they get their numbers.
        names: Vec<Vec<u8>>,
    },
    /// Sets or takes away a collection's archive rule (025 FR-061); its field stays while the
    /// manifest has entries.
    SetArchiveRule {
        /// Collection identifier.
        collection: u32,
        /// The rule; none takes it away and keeps the manifest.
        rule: Option<ArchiveRule>,
        /// With no rule, also delete the objects (`purge`): the manifest moves to the dropped
        /// ones, refused while an entry was written to be released.
        purge: bool,
    },
    /// Adds an object to a collection's manifest, with the next identifier and the entry's mark.
    ArchiveManifestAdd {
        /// Collection identifier.
        collection: u32,
        /// The entry.
        entry: Box<ManifestEntry>,
    },
    /// Removes an entry from a collection's manifest, or from a dropped collection's once its
    /// object is deleted.
    ArchiveManifestRemove {
        /// Collection identifier.
        collection: u32,
        /// The entry's identifier.
        id: u64,
    },
    /// Sets or takes away a collection's SQL schema (025 FR-019): changes nothing unless the
    /// collection's schema is at `expected_version`, so that two statements that compute it at
    /// once leave one record.
    SetSqlSchema {
        /// Collection identifier.
        collection: u32,
        /// The version its proposer found (0: no record).
        expected_version: u64,
        /// The schema; none takes it away.
        schema: Option<SqlSchemaRecord>,
    },
}

impl CatalogCommand {
    /// Whether the command is one of the archive's (025), which Group 0 takes from its snapshot
    /// format 23.
    pub fn is_archive(&self) -> bool {
        matches!(
            self,
            CatalogCommand::SetArchiveRule { .. }
                | CatalogCommand::ArchiveManifestAdd { .. }
                | CatalogCommand::ArchiveManifestRemove { .. }
        )
    }
}

const CREATE: u8 = 0;
const DROP: u8 = 1;
const RENAME: u8 = 2;
const MODIFY: u8 = 3;
const DROP_DATABASE: u8 = 4;
const PURGED: u8 = 5;
const CREATE_DATABASE: u8 = 6;
const ADD_FIELD_NAMES: u8 = 7;
const SET_ARCHIVE_RULE: u8 = 8;
const ARCHIVE_MANIFEST_ADD: u8 = 9;
const ARCHIVE_MANIFEST_REMOVE: u8 = 10;
const SET_SQL_SCHEMA: u8 = 11;

pub(crate) fn put_ns(e: &mut Encoder, ns: &Namespace) {
    e.str(&ns.db).str(&ns.coll);
}

pub(crate) fn get_ns(d: &mut Decoder<'_>) -> Result<Namespace, DecodeError> {
    Ok(Namespace { db: d.str()?.to_owned(), coll: d.str()?.to_owned() })
}

pub(crate) fn get_uuid(d: &mut Decoder<'_>) -> Result<[u8; 16], DecodeError> {
    let mut u = [0u8; 16];
    u.copy_from_slice(d.raw(16)?);
    Ok(u)
}

impl CatalogCommand {
    /// Writes the command after its Group 0 kind.
    pub fn encode(&self, e: &mut Encoder) {
        match self {
            CatalogCommand::Create { ns, uuid, options, if_absent } => {
                e.u8(CREATE);
                put_ns(e, ns);
                e.raw(uuid).bytes(options).bool(*if_absent);
            }
            CatalogCommand::Drop { ns } => {
                e.u8(DROP);
                put_ns(e, ns);
            }
            CatalogCommand::Rename { from, to, drop_target, uuid } => {
                e.u8(RENAME);
                put_ns(e, from);
                put_ns(e, to);
                e.bool(*drop_target).raw(uuid);
            }
            CatalogCommand::Modify { ns, options, description } => {
                e.u8(MODIFY);
                put_ns(e, ns);
                e.bytes(options).bytes(description);
            }
            CatalogCommand::DropDatabase { db } => {
                e.u8(DROP_DATABASE).str(db);
            }
            CatalogCommand::Purged { id } => {
                e.u8(PURGED).u32(*id);
            }
            CatalogCommand::CreateDatabase { db } => {
                e.u8(CREATE_DATABASE).str(db);
            }
            CatalogCommand::AddFieldNames { collection, dictionary, names } => {
                e.u8(ADD_FIELD_NAMES).u32(*collection).u32(*dictionary).var(names.len() as u64);
                for n in names {
                    e.bytes(n);
                }
            }
            CatalogCommand::SetArchiveRule { collection, rule, purge } => {
                e.u8(SET_ARCHIVE_RULE).u32(*collection);
                crate::archive::put_rule(e, rule.as_ref());
                e.bool(*purge);
            }
            CatalogCommand::ArchiveManifestAdd { collection, entry } => {
                e.u8(ARCHIVE_MANIFEST_ADD).u32(*collection);
                crate::archive::put_entry(e, entry);
            }
            CatalogCommand::ArchiveManifestRemove { collection, id } => {
                e.u8(ARCHIVE_MANIFEST_REMOVE).u32(*collection).u64(*id);
            }
            CatalogCommand::SetSqlSchema { collection, expected_version, schema } => {
                e.u8(SET_SQL_SCHEMA).u32(*collection).u64(*expected_version);
                crate::sql_schema::put_record(e, schema.as_ref());
            }
        }
    }

    /// Reads what [`CatalogCommand::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<CatalogCommand, DecodeError> {
        let at = d.position();
        Ok(match d.u8()? {
            CREATE => CatalogCommand::Create {
                ns: get_ns(d)?,
                uuid: get_uuid(d)?,
                options: d.bytes()?.to_vec(),
                if_absent: d.bool()?,
            },
            DROP => CatalogCommand::Drop { ns: get_ns(d)? },
            RENAME => CatalogCommand::Rename {
                from: get_ns(d)?,
                to: get_ns(d)?,
                drop_target: d.bool()?,
                uuid: get_uuid(d)?,
            },
            MODIFY => CatalogCommand::Modify {
                ns: get_ns(d)?,
                options: d.bytes()?.to_vec(),
                // An entry written before the description has none.
                description: match d.remaining() {
                    0 => Vec::new(),
                    _ => d.bytes()?.to_vec(),
                },
            },
            DROP_DATABASE => CatalogCommand::DropDatabase { db: d.str()?.to_owned() },
            PURGED => CatalogCommand::Purged { id: d.u32()? },
            CREATE_DATABASE => CatalogCommand::CreateDatabase { db: d.str()?.to_owned() },
            ADD_FIELD_NAMES => {
                let (collection, dictionary) = (d.u32()?, d.u32()?);
                let mut names = Vec::new();
                for _ in 0..d.var()? {
                    names.push(d.bytes()?.to_vec());
                }
                CatalogCommand::AddFieldNames { collection, dictionary, names }
            }
            SET_ARCHIVE_RULE => CatalogCommand::SetArchiveRule {
                collection: d.u32()?,
                rule: crate::archive::get_rule(d)?,
                purge: d.bool()?,
            },
            ARCHIVE_MANIFEST_ADD => CatalogCommand::ArchiveManifestAdd {
                collection: d.u32()?,
                entry: Box::new(crate::archive::get_entry(d)?),
            },
            ARCHIVE_MANIFEST_REMOVE => {
                CatalogCommand::ArchiveManifestRemove { collection: d.u32()?, id: d.u64()? }
            }
            SET_SQL_SCHEMA => CatalogCommand::SetSqlSchema {
                collection: d.u32()?,
                expected_version: d.u64()?,
                schema: crate::sql_schema::get_record(d)?,
            },
            _ => return Err(DecodeError::InvalidValue { offset: at }),
        })
    }
}

/// What applying a catalog command gives.
pub type CatalogResult = Result<Option<CollectionEntry>, CatalogError>;

/// The catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    /// Collections by namespace.
    pub collections: BTreeMap<Namespace, CollectionEntry>,
    /// Last collection identifier given.
    pub last_collection: u32,
    /// Dropped collections whose documents are still to delete.
    pub dropped: BTreeSet<u32>,
    /// Databases that got a collection or a write and were not dropped since, with the Group 0
    /// index that added them (D-077).
    pub dbs: BTreeMap<String, u64>,
    /// The mark of the entry that added each database of [`Catalog::dbs`]: a `snapshot` read at
    /// an earlier `atClusterTime` is `MigrationConflict` (008 FR-012, measured on 9.0.4).
    pub db_marks: BTreeMap<String, Hlc>,
    /// The dictionary of field names of each collection that has one, by its identifier (003
    /// FR-022).
    pub fields: BTreeMap<u32, Arc<FieldNumbers>>,
    /// The archive rule and manifest of each collection that has one, by its identifier (025
    /// FR-061).
    pub archive: BTreeMap<u32, ArchiveState>,
    /// The manifests of dropped collections whose objects are still to delete (025 FR-068).
    pub archive_dropped: BTreeMap<u32, ArchiveState>,
    /// The SQL schema of each collection that has a record, by its identifier (025 FR-019).
    pub sql_schemas: BTreeMap<u32, SqlSchemaEntry>,
}

impl Catalog {
    /// The collection of `ns`.
    pub fn get(&self, ns: &Namespace) -> Option<&CollectionEntry> {
        self.collections.get(ns)
    }

    /// The databases, in order: those that got a collection and were not dropped since, with or
    /// without collections now (D-077).
    pub fn databases(&self) -> Vec<String> {
        self.dbs.keys().cloned().collect()
    }

    /// The databases in the order they were added, as the reference router reads
    /// `config.databases`.
    pub fn databases_by_creation(&self) -> Vec<String> {
        let mut v: Vec<(&String, &u64)> = self.dbs.iter().collect();
        v.sort_by_key(|(_, at)| **at);
        v.into_iter().map(|(db, _)| db.clone()).collect()
    }

    fn add_db(&mut self, db: &str, (index, mark): (u64, Option<Hlc>)) {
        if !self.dbs.contains_key(db) {
            self.dbs.insert(db.to_owned(), index);
            if let Some(m) = mark {
                self.db_marks.insert(db.to_owned(), m);
            }
        }
    }

    /// The collections of database `db`, in name order.
    pub fn in_db(&self, db: &str) -> Vec<(&Namespace, &CollectionEntry)> {
        self.collections.iter().filter(|(n, _)| n.db == db).collect()
    }

    /// Whether adding database `db` clashes with another that differs only in ASCII case, as
    /// the reference server compares them.
    fn differs_in_case(&self, db: &str) -> bool {
        !self.dbs.contains_key(db) && self.dbs.keys().any(|d| d.eq_ignore_ascii_case(db))
    }

    fn drop_ns(&mut self, ns: &Namespace) -> Option<CollectionEntry> {
        let c = self.collections.remove(ns)?;
        self.dropped.insert(c.id);
        self.fields.remove(&c.id);
        self.sql_schemas.remove(&c.id);
        if let Some(gone) = self.archive.remove(&c.id).and_then(ArchiveState::into_dropped) {
            self.archive_dropped.insert(c.id, gone);
        }
        Some(c)
    }

    /// The SQL schema of collection `id` and its version (025 FR-019).
    pub fn sql_schema(&self, id: u32) -> Option<&SqlSchemaEntry> {
        self.sql_schemas.get(&id)
    }

    /// `SetSqlSchema` of a collection that exists.
    fn set_sql_schema(
        &mut self,
        id: u32,
        expected_version: u64,
        schema: Option<&SqlSchemaRecord>,
    ) -> CatalogResult {
        if !self.collections.values().any(|c| c.id == id) {
            return Err(CatalogError::NamespaceNotFound);
        }
        let entry =
            self.sql_schemas.entry(id).or_insert(SqlSchemaEntry { version: 0, schema: None });
        entry.set(expected_version, schema);
        if entry.version == 0 {
            self.sql_schemas.remove(&id);
        }
        Ok(None)
    }

    /// Writes the SQL schemas (Group 0's snapshot from its format 24, a backup's catalog).
    pub fn encode_sql_schemas(&self, e: &mut Encoder) {
        crate::sql_schema::encode_map(e, &self.sql_schemas);
    }

    /// Reads what [`Catalog::encode_sql_schemas`] wrote.
    pub fn decode_sql_schemas(&mut self, d: &mut Decoder<'_>) -> Result<(), DecodeError> {
        self.sql_schemas = crate::sql_schema::decode_map(d)?;
        Ok(())
    }

    /// The archive rule and manifest of collection `id` (025 FR-061).
    pub fn archive_of(&self, id: u32) -> Option<&ArchiveState> {
        self.archive.get(&id)
    }

    /// The bytes of the archive objects of tenant `tenant`'s collections, dropped ones included
    /// until their objects are deleted: they count in its `storageBytes` (025 FR-079).
    pub fn archive_bytes(&self, tenant: u32) -> u64 {
        self.archive
            .values()
            .chain(self.archive_dropped.values())
            .filter(|s| s.tenant == tenant)
            .map(ArchiveState::bytes)
            .sum()
    }

    /// `SetArchiveRule`: the field stays while the manifest has entries; `purge` moves the
    /// manifest to the dropped ones, whose objects are deleted, unless an entry was released.
    fn set_archive_rule(
        &mut self,
        id: u32,
        rule: Option<&ArchiveRule>,
        purge: bool,
    ) -> CatalogResult {
        let tenant = self
            .collections
            .values()
            .find(|c| c.id == id)
            .ok_or(CatalogError::NamespaceNotFound)?
            .tenant;
        let Some(rule) = rule else {
            if purge && self.archive.get(&id).is_some_and(ArchiveState::has_released) {
                return Err(CatalogError::ArchiveReleased);
            }
            let Some(s) = self.archive.get_mut(&id) else { return Ok(None) };
            s.rule = None;
            if purge || s.entries.is_empty() {
                let gone = self.archive.remove(&id).and_then(ArchiveState::into_dropped);
                if let Some(gone) = gone {
                    let pending = self
                        .archive_dropped
                        .entry(id)
                        .or_insert(ArchiveState { tenant, ..ArchiveState::default() });
                    pending.entries.extend(gone.entries);
                }
            }
            return Ok(None);
        };
        // A purged manifest whose objects are still to delete keeps its entries' identifiers: a
        // new rule's entries go on after them, so removing one of those never removes a new one.
        let after = self.archive_dropped.get(&id).and_then(|d| d.entries.keys().max().copied());
        let state = self.archive.entry(id).or_insert_with(|| ArchiveState {
            next_entry: after.unwrap_or(0),
            ..ArchiveState::default()
        });
        if !state.entries.is_empty() && state.field != rule.field {
            return Err(CatalogError::ArchiveHasEntries);
        }
        state.field.clone_from(&rule.field);
        state.rule = Some(rule.clone());
        state.tenant = tenant;
        Ok(None)
    }

    /// `ArchiveManifestAdd`: the entry takes the next identifier and the mark it applies at.
    fn add_archive_entry(&mut self, id: u32, entry: &ManifestEntry, mark: Hlc) -> CatalogResult {
        if !self.collections.values().any(|c| c.id == id) {
            return Err(CatalogError::NamespaceNotFound);
        }
        let state = self.archive.get_mut(&id).filter(|s| s.rule.is_some());
        let state = state.ok_or(CatalogError::ArchiveWithoutRule)?;
        state.next_entry += 1;
        let entry = ManifestEntry { id: state.next_entry, applied_at: mark, ..entry.clone() };
        state.entries.insert(entry.id, entry);
        Ok(None)
    }

    /// `ArchiveManifestRemove`, of a live collection or of a dropped one; a dropped collection's
    /// state goes with its last entry, and a live one's without rule too.
    fn remove_archive_entry(&mut self, id: u32, entry: u64) {
        for (map, keep_rule) in [(&mut self.archive, true), (&mut self.archive_dropped, false)] {
            let Some(s) = map.get_mut(&id) else { continue };
            s.entries.remove(&entry);
            if s.entries.is_empty() && !(keep_rule && s.rule.is_some()) {
                map.remove(&id);
            }
        }
    }

    /// The archive of a restored catalog: every object belongs to the original cluster.
    pub fn mark_archive_foreign(&mut self) {
        for s in self.archive.values_mut() {
            for e in s.entries.values_mut() {
                e.foreign = true;
            }
        }
        // The original cluster deletes the objects of its dropped collections.
        self.archive_dropped.clear();
    }

    /// Whether the catalog keeps any archive state (a backup with it needs format 23).
    pub fn has_archive(&self) -> bool {
        !self.archive.is_empty() || !self.archive_dropped.is_empty()
    }

    /// Writes the archive maps (Group 0's snapshot from its format 23, a backup's catalog).
    pub fn encode_archive(&self, e: &mut Encoder) {
        crate::archive::encode_maps(e, &self.archive, &self.archive_dropped);
    }

    /// Reads what [`Catalog::encode_archive`] wrote.
    pub fn decode_archive(&mut self, d: &mut Decoder<'_>) -> Result<(), DecodeError> {
        (self.archive, self.archive_dropped) = crate::archive::decode_maps(d)?;
        Ok(())
    }

    /// Writes when each dropped or purged manifest got its objects (Group 0's snapshot from its
    /// format 27): `ArchiveState::dropped_at_ms` by collection.
    pub fn encode_dropped_at(&self, e: &mut Encoder) {
        e.var(self.archive_dropped.len() as u64);
        for (id, s) in &self.archive_dropped {
            e.u32(*id).u64(s.dropped_at_ms);
        }
    }

    /// Reads what [`Catalog::encode_dropped_at`] wrote; a manifest it does not name keeps 0.
    pub fn decode_dropped_at(&mut self, d: &mut Decoder<'_>) -> Result<(), DecodeError> {
        for _ in 0..d.var()? {
            let (id, at) = (d.u32()?, d.u64()?);
            if let Some(s) = self.archive_dropped.get_mut(&id) {
                s.dropped_at_ms = at;
            }
        }
        Ok(())
    }

    /// Applies `cmd` at Group 0 index `index`: the collection created or found, if any.
    pub fn apply(&mut self, index: u64, cmd: &CatalogCommand) -> CatalogResult {
        self.apply_at(index, None, cmd)
    }

    /// [`Catalog::apply`] of the entry with HLC mark `mark`, which a database it adds keeps. A
    /// dropped or purged manifest that gets objects from the entry (a drop, a purge) takes the
    /// mark's physical time as its `dropped_at_ms`, the same on every replica.
    pub fn apply_at(
        &mut self,
        index: u64,
        mark: Option<Hlc>,
        cmd: &CatalogCommand,
    ) -> CatalogResult {
        let before: BTreeMap<u32, usize> =
            self.archive_dropped.iter().map(|(id, s)| (*id, s.entries.len())).collect();
        let r = self.apply_entry(index, mark, cmd);
        let at = mark.map_or(0, |m| m.physical);
        for (id, s) in &mut self.archive_dropped {
            if before.get(id).is_none_or(|n| s.entries.len() > *n) {
                s.dropped_at_ms = at;
            }
        }
        r
    }

    fn apply_entry(
        &mut self,
        index: u64,
        mark: Option<Hlc>,
        cmd: &CatalogCommand,
    ) -> CatalogResult {
        match cmd {
            CatalogCommand::Create { ns, uuid, options, if_absent } => {
                if let Some(c) = self.collections.get(ns) {
                    return if *if_absent {
                        Ok(Some(c.clone()))
                    } else {
                        Err(CatalogError::NamespaceExists)
                    };
                }
                if self.differs_in_case(&ns.db) {
                    return Err(CatalogError::DatabaseDifferCase);
                }
                let mut c = CollectionEntry {
                    id: self.last_collection + 1,
                    uuid: *uuid,
                    options: options.clone(),
                    created_index: index,
                    tenant: crate::tenants::split_db(&ns.db).0,
                };
                // A collection spread over partitions takes one number for each (D-186).
                let count = c.partitions().map_or(1, |p| u32::from(p.count()));
                self.last_collection += count;
                c.id = self.last_collection + 1 - count;
                self.collections.insert(ns.clone(), c.clone());
                self.add_db(&ns.db, (index, mark));
                Ok(Some(c))
            }
            CatalogCommand::Drop { ns } => {
                self.drop_ns(ns).map(|_| None).ok_or(CatalogError::NamespaceNotFound)
            }
            CatalogCommand::Rename { from, to, drop_target, uuid } => {
                if !self.collections.contains_key(from) {
                    return Err(CatalogError::NamespaceNotFound);
                }
                if self.differs_in_case(&to.db) {
                    return Err(CatalogError::DatabaseDifferCase);
                }
                if self.collections.contains_key(to) {
                    if !drop_target {
                        return Err(CatalogError::NamespaceExists);
                    }
                    self.drop_ns(to);
                }
                let mut c = self.collections.remove(from).ok_or(CatalogError::NamespaceNotFound)?;
                if from.db != to.db {
                    c.uuid = *uuid;
                }
                self.collections.insert(to.clone(), c);
                self.add_db(&to.db, (index, mark));
                Ok(None)
            }
            CatalogCommand::Modify { ns, options, .. } => match self.collections.get_mut(ns) {
                Some(c) => {
                    let changed = crate::sql_schema::validators_differ(&c.options, options);
                    c.options = options.clone();
                    let id = c.id;
                    if let Some(entry) = self.sql_schemas.get_mut(&id).filter(|_| changed) {
                        entry.validator_changed();
                    }
                    Ok(None)
                }
                None => Err(CatalogError::NamespaceNotFound),
            },
            CatalogCommand::DropDatabase { db } => {
                let names: Vec<Namespace> =
                    self.collections.keys().filter(|n| &n.db == db).cloned().collect();
                for n in names {
                    self.drop_ns(&n);
                }
                self.dbs.remove(db);
                self.db_marks.remove(db);
                Ok(None)
            }
            CatalogCommand::Purged { id } => {
                self.dropped.remove(id);
                Ok(None)
            }
            CatalogCommand::CreateDatabase { db } => {
                if self.differs_in_case(db) {
                    return Err(CatalogError::DatabaseDifferCase);
                }
                self.add_db(db, (index, mark));
                Ok(None)
            }
            CatalogCommand::AddFieldNames { collection, dictionary, names } => {
                self.add_field_names(*collection, *dictionary, names);
                Ok(None)
            }
            CatalogCommand::SetArchiveRule { collection, rule, purge } => {
                self.set_archive_rule(*collection, rule.as_ref(), *purge)
            }
            CatalogCommand::ArchiveManifestAdd { collection, entry } => {
                self.add_archive_entry(*collection, entry, mark.unwrap_or_default())
            }
            CatalogCommand::ArchiveManifestRemove { collection, id } => {
                self.remove_archive_entry(*collection, *id);
                Ok(None)
            }
            CatalogCommand::SetSqlSchema { collection, expected_version, schema } => {
                self.set_sql_schema(*collection, *expected_version, schema.as_ref())
            }
        }
    }

    /// The collection that collection number `number` belongs to: its own, or one of its
    /// partitions' (D-186).
    pub fn by_number(&self, number: u32) -> Option<(&Namespace, &CollectionEntry)> {
        self.collections.iter().find(|(_, c)| {
            c.id == number || (c.id < number && c.partitions().is_ok_and(|p| p.contains(number)))
        })
    }

    /// The dictionary of field names of collection `id` (003 FR-022).
    pub fn fields_of(&self, id: u32) -> Option<&Arc<FieldNumbers>> {
        self.fields.get(&id)
    }

    /// `AddFieldNames`: a collection that no longer exists does not change.
    fn add_field_names(&mut self, id: u32, dictionary: u32, names: &[Vec<u8>]) {
        if !self.collections.values().any(|c| c.id == id) {
            return;
        }
        let d = self.fields.entry(id).or_insert_with(|| Arc::new(FieldNumbers::new(dictionary)));
        let d = Arc::make_mut(d);
        for n in names {
            d.add(n);
        }
    }

    /// Writes the dictionaries of field names (Group 0's snapshot from its format 22).
    pub fn encode_fields(&self, e: &mut Encoder) {
        e.var(self.fields.len() as u64);
        for (id, d) in &self.fields {
            let names = d.by_number();
            e.u32(*id).u32(d.dictionary()).var(names.len() as u64);
            for (n, _) in names {
                e.bytes(n);
            }
        }
    }

    /// Reads what [`Catalog::encode_fields`] wrote.
    pub fn decode_fields(&mut self, d: &mut Decoder<'_>) -> Result<(), DecodeError> {
        for _ in 0..d.var()? {
            let (id, dictionary) = (d.u32()?, d.u32()?);
            let mut names = Vec::new();
            for _ in 0..d.var()? {
                names.push(d.bytes()?);
            }
            self.fields.insert(id, Arc::new(FieldNumbers::from_names(dictionary, names)));
        }
        Ok(())
    }

    /// Writes the catalog into Group 0's snapshot.
    pub fn encode(&self, e: &mut Encoder) {
        self.encode_with(e, true);
    }

    /// [`Catalog::encode`], with the databases' marks or without them (the snapshot format before
    /// they existed).
    pub fn encode_with(&self, e: &mut Encoder, marks: bool) {
        e.u32(self.last_collection).var(self.collections.len() as u64);
        for (ns, c) in &self.collections {
            put_ns(e, ns);
            e.u32(c.id).raw(&c.uuid).bytes(&c.options).u64(c.created_index);
        }
        e.var(self.dropped.len() as u64);
        for id in &self.dropped {
            e.u32(*id);
        }
        e.var(self.dbs.len() as u64);
        for (db, at) in &self.dbs {
            e.str(db).u64(*at);
        }
        if marks {
            e.var(self.db_marks.len() as u64);
            for (db, m) in &self.db_marks {
                e.str(db).u64(m.physical).u32(m.logical);
            }
        }
    }

    /// Reads what [`Catalog::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<Catalog, DecodeError> {
        Catalog::decode_with(d, true)
    }

    /// Reads what [`Catalog::encode_with`] wrote; without marks, no database has one.
    pub fn decode_with(d: &mut Decoder<'_>, marks: bool) -> Result<Catalog, DecodeError> {
        let mut c = Catalog { last_collection: d.u32()?, ..Catalog::default() };
        for _ in 0..d.var()? {
            let ns = get_ns(d)?;
            let entry = CollectionEntry {
                id: d.u32()?,
                uuid: get_uuid(d)?,
                options: d.bytes()?.to_vec(),
                created_index: d.u64()?,
                tenant: crate::tenants::split_db(&ns.db).0,
            };
            c.collections.insert(ns, entry);
        }
        for _ in 0..d.var()? {
            c.dropped.insert(d.u32()?);
        }
        for _ in 0..d.var()? {
            let db = d.str()?.to_owned();
            c.dbs.insert(db, d.u64()?);
        }
        if !marks {
            return Ok(c);
        }
        for _ in 0..d.var()? {
            let db = d.str()?.to_owned();
            let mark = Hlc { physical: d.u64()?, logical: d.u32()? };
            c.db_marks.insert(db, mark);
        }
        Ok(c)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_database_keeps_the_mark_that_added_it() {
        let mut c = Catalog::default();
        let ns = Namespace { db: "d".into(), coll: "c".into() };
        let create = |ns: Namespace, uuid| CatalogCommand::Create {
            ns,
            uuid,
            options: vec![],
            if_absent: false,
        };
        c.apply_at(1, Some(Hlc { physical: 7, logical: 2 }), &create(ns.clone(), [1; 16])).unwrap();
        let other = Namespace { coll: "e".into(), ..ns.clone() };
        c.apply_at(2, Some(Hlc { physical: 9, logical: 0 }), &create(other, [2; 16])).unwrap();
        // A command applied without a mark adds none.
        let unmarked = Namespace { db: "u".into(), coll: "c".into() };
        c.apply(3, &create(unmarked, [3; 16])).unwrap();
        assert!(!c.db_marks.contains_key("u"));
        assert_eq!(c.db_marks.get("d"), Some(&Hlc { physical: 7, logical: 2 }));
        let mut e = Encoder::new();
        c.encode(&mut e);
        let bytes = e.finish();
        let back = Catalog::decode(&mut Decoder::new(&bytes)).unwrap();
        assert_eq!(back.db_marks, c.db_marks);
        c.apply(4, &CatalogCommand::DropDatabase { db: "d".into() }).unwrap();
        assert!(c.db_marks.is_empty());
    }
}
