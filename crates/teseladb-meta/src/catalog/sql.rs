//! What the native SQL keeps in the catalog (025 FR-019, FR-061): each collection's schema record and its archive
//! (its rule and the manifest of its files), applied, measured and written with the rest of the catalog.

use super::*;

impl Catalog {
    /// The SQL schema of collection `id` and its version (025 FR-019).
    pub fn sql_schema(&self, id: u32) -> Option<&SqlSchemaEntry> {
        self.sql_schemas.get(&id)
    }

    /// `SetSqlSchema` of a collection that exists.
    pub(super) fn set_sql_schema(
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
    pub(super) fn set_archive_rule(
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
    pub(super) fn add_archive_entry(
        &mut self,
        id: u32,
        entry: &ManifestEntry,
        mark: Hlc,
    ) -> CatalogResult {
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
    pub(super) fn remove_archive_entry(&mut self, id: u32, entry: u64) {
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
}
