//! The cold tier in the catalog (025 FR-061, FR-068, contract `archive.md`): each collection's
//! archive rule and its manifest, the objects of the store the cluster wrote for it. A rule's
//! field stays fixed while the manifest has entries, an entry keeps the mark Group 0 applied it at
//! (a range's `Release` always comes after it), and a dropped collection's manifest waits in
//! [`crate::catalog::Catalog::archive_dropped`] until its objects are deleted.

use std::collections::BTreeMap;

use teseladb_hlc::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder};

/// A collection's archive rule (`collMod` `archive`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveRule {
    /// The date field the rule reads (a time series' `timeField`).
    pub field: String,
    /// How old a document's date is when it is archived.
    pub after_seconds: u64,
    /// Whether what is archived is released from local storage (D-196).
    pub release: bool,
}

/// An entry of the manifest: one object of the store (contract `archive.md`, «Manifiesto»).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManifestEntry {
    /// Its identifier in the collection's manifest, given when Group 0 applies it (0 in the
    /// proposal).
    pub id: u64,
    /// The object's name.
    pub object: String,
    /// The range that wrote it.
    pub range: u64,
    /// The span of keys it covers, `[start, end)`; an empty end is the range's open end.
    pub span: (Vec<u8>, Vec<u8>),
    /// The window of dates of the rule's field it covers, in milliseconds, `[low, high)`.
    pub window: (i64, i64),
    /// The committed mark its rows were read at.
    pub mark: Hlc,
    /// The mark Group 0 applied the entry at.
    pub applied_at: Hlc,
    /// Its rows.
    pub rows: u64,
    /// Its bytes in the store.
    pub bytes: u64,
    /// The checksum of its content.
    pub checksum: u64,
    /// The least value of the rule's field and of the columns with a zone map, as a BSON
    /// document.
    pub min: Vec<u8>,
    /// The greatest ones.
    pub max: Vec<u8>,
    /// The version of the table's schema it was written with.
    pub schema_version: u64,
    /// Whether it was written to be released (under a rule with `release`, after its `Freeze`):
    /// `purge` is refused while one exists, since a release cannot be undone.
    pub released: bool,
    /// Whether the object belongs to another cluster: a restored catalog reads the original's
    /// objects and never deletes them.
    pub foreign: bool,
}

/// What the catalog keeps of a collection's archive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveState {
    /// The rule, while it is set.
    pub rule: Option<ArchiveRule>,
    /// The field the entries were written for: the last rule's, also once it is taken away.
    pub field: String,
    /// The entries, by identifier.
    pub entries: BTreeMap<u64, ManifestEntry>,
    /// The identifier the next entry gets.
    pub next_entry: u64,
    /// The collection's tenant, whose storage the objects count in.
    pub tenant: u32,
    /// Of a dropped or purged manifest (a tombstone): the physical part, in ms since the epoch,
    /// of the mark of the entry that last sent objects to it; the objects wait for the cluster's
    /// backup retention from then (decision of 30-11-2026). 0: not known (a manifest dropped
    /// before Group 0's format 27, which the archive job counts from when it first sees it).
    /// Kept apart from the state's own encoding ([`crate::catalog::Catalog::encode_dropped_at`]).
    pub dropped_at_ms: u64,
}

impl ArchiveState {
    /// The objects of the manifest.
    pub fn files(&self) -> u64 {
        self.entries.len() as u64
    }

    /// The rows of its objects.
    pub fn rows(&self) -> u64 {
        self.entries.values().map(|e| e.rows).sum()
    }

    /// The bytes of its objects.
    pub fn bytes(&self) -> u64 {
        self.entries.values().map(|e| e.bytes).sum()
    }

    /// The entry of object `name`.
    pub fn entry_by_object(&self, name: &str) -> Option<&ManifestEntry> {
        self.entries.values().find(|e| e.object == name)
    }

    /// Whether an entry was written to be released.
    pub fn has_released(&self) -> bool {
        self.entries.values().any(|e| e.released)
    }

    /// The state a dropped collection leaves: its entries whose objects this cluster deletes,
    /// none if there is nothing to delete.
    pub(crate) fn into_dropped(mut self) -> Option<ArchiveState> {
        self.entries.retain(|_, e| !e.foreign);
        self.rule = None;
        (!self.entries.is_empty()).then_some(self)
    }

    fn encode(&self, e: &mut Encoder) {
        put_rule(e, self.rule.as_ref());
        e.str(&self.field).u64(self.next_entry).u32(self.tenant).var(self.entries.len() as u64);
        for m in self.entries.values() {
            put_entry(e, m);
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Result<ArchiveState, DecodeError> {
        let mut s = ArchiveState {
            rule: get_rule(d)?,
            field: d.str()?.to_owned(),
            next_entry: d.u64()?,
            tenant: d.u32()?,
            entries: BTreeMap::new(),
            dropped_at_ms: 0,
        };
        for _ in 0..d.var()? {
            let m = get_entry(d)?;
            s.entries.insert(m.id, m);
        }
        Ok(s)
    }
}

/// Reads what [`put_entry`] wrote.
pub(crate) fn get_entry(d: &mut Decoder<'_>) -> Result<ManifestEntry, DecodeError> {
    Ok(ManifestEntry {
        id: d.u64()?,
        object: d.str()?.to_owned(),
        range: d.u64()?,
        span: (d.bytes()?.to_vec(), d.bytes()?.to_vec()),
        window: (d.i64()?, d.i64()?),
        mark: get_hlc(d)?,
        applied_at: get_hlc(d)?,
        rows: d.u64()?,
        bytes: d.u64()?,
        checksum: d.u64()?,
        min: d.bytes()?.to_vec(),
        max: d.bytes()?.to_vec(),
        schema_version: d.u64()?,
        released: d.bool()?,
        foreign: d.bool()?,
    })
}

fn put_hlc(e: &mut Encoder, h: Hlc) {
    e.u64(h.physical).u32(h.logical);
}

fn get_hlc(d: &mut Decoder<'_>) -> Result<Hlc, DecodeError> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

/// Writes a rule or its absence into an entry.
pub(crate) fn put_rule(e: &mut Encoder, rule: Option<&ArchiveRule>) {
    e.bool(rule.is_some());
    if let Some(r) = rule {
        e.str(&r.field).u64(r.after_seconds).bool(r.release);
    }
}

/// Reads what [`put_rule`] wrote.
pub(crate) fn get_rule(d: &mut Decoder<'_>) -> Result<Option<ArchiveRule>, DecodeError> {
    Ok(match d.bool()? {
        true => Some(ArchiveRule {
            field: d.str()?.to_owned(),
            after_seconds: d.u64()?,
            release: d.bool()?,
        }),
        false => None,
    })
}

/// Writes an entry of the manifest into an entry of Group 0's log.
pub(crate) fn put_entry(e: &mut Encoder, m: &ManifestEntry) {
    e.u64(m.id).str(&m.object).u64(m.range).bytes(&m.span.0).bytes(&m.span.1);
    e.i64(m.window.0).i64(m.window.1);
    put_hlc(e, m.mark);
    put_hlc(e, m.applied_at);
    e.u64(m.rows).u64(m.bytes).u64(m.checksum).bytes(&m.min).bytes(&m.max);
    e.u64(m.schema_version).bool(m.released).bool(m.foreign);
}

/// Writes the archive maps of the catalog (Group 0's snapshot from its format 23, and a backup's
/// catalog).
pub(crate) fn encode_maps(
    e: &mut Encoder,
    live: &BTreeMap<u32, ArchiveState>,
    dropped: &BTreeMap<u32, ArchiveState>,
) {
    for map in [live, dropped] {
        e.var(map.len() as u64);
        for (id, s) in map {
            e.u32(*id);
            s.encode(e);
        }
    }
}

/// Reads what [`encode_maps`] wrote.
pub(crate) fn decode_maps(
    d: &mut Decoder<'_>,
) -> Result<(BTreeMap<u32, ArchiveState>, BTreeMap<u32, ArchiveState>), DecodeError> {
    let mut maps = [BTreeMap::new(), BTreeMap::new()];
    for map in &mut maps {
        for _ in 0..d.var()? {
            let id = d.u32()?;
            map.insert(id, ArchiveState::decode(d)?);
        }
    }
    let [live, dropped] = maps;
    Ok((live, dropped))
}
