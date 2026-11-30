//! The SQL schema of each collection in the catalog (025 FR-019, data-model.md §3, contracts/schema-catalog.md).
//!
//! The catalog keeps, by collection identifier, the schema SQL reads the collection with: the `jsonSchema` it was
//! declared or computed as, where it came from, the mark of its sample and a version that goes up with every change.
//! The SQL layer turns the `jsonSchema` into columns; the catalog only keeps it. A record follows its collection
//! through a rename, because it hangs from the identifier, and goes with its drop.
//!
//! `SetSqlSchema` carries the version its proposer expects to find: two statements that compute a schema at once
//! propose the same version and the second changes nothing. A schema of an origin later in the order (declared,
//! validator, sampled) does not replace one of an earlier origin. A `collMod` that changes the validator takes away a
//! schema that came from the validator or from a sample, so the next statement computes it again.

use teseladb_bson::RawDoc;
use teseladb_types::{DecodeError, Decoder, Encoder};

/// Where a collection's SQL schema came from, in the order they are taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SqlSchemaSource {
    /// Declared with `sqlSetSchema`.
    Declared,
    /// The `$jsonSchema` of the collection's validator.
    Validator,
    /// A sample of the collection's documents.
    Sampled,
}

impl SqlSchemaSource {
    fn code(self) -> u8 {
        match self {
            Self::Declared => 0,
            Self::Validator => 1,
            Self::Sampled => 2,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Declared),
            1 => Some(Self::Validator),
            2 => Some(Self::Sampled),
            _ => None,
        }
    }
}

/// A collection's SQL schema as the catalog keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlSchemaRecord {
    /// Where it came from.
    pub source: SqlSchemaSource,
    /// The schema as a BSON `jsonSchema` document with `bsonType`.
    pub json_schema: Vec<u8>,
    /// The mark of the sample, in milliseconds, for a sampled schema.
    pub sampled_at: Option<u64>,
}

/// The SQL schema of a collection and its version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlSchemaEntry {
    /// Goes up with each change, also when the schema is taken away.
    pub version: u64,
    /// The schema; none when it was taken away and is to be computed again.
    pub schema: Option<SqlSchemaRecord>,
}

impl SqlSchemaEntry {
    /// Applies `SetSqlSchema`: changes nothing when the version is not the expected one or when the new schema comes
    /// from an origin later in the order than the one it would replace.
    pub(crate) fn set(&mut self, expected_version: u64, schema: Option<&SqlSchemaRecord>) {
        if self.version != expected_version {
            return;
        }
        let later =
            |new: &SqlSchemaRecord| self.schema.as_ref().is_some_and(|old| new.source > old.source);
        if schema.is_some_and(later) {
            return;
        }
        self.version += 1;
        self.schema = schema.cloned();
    }

    /// What a `collMod` does: a schema of the validator or of a sample is computed again when the validator
    /// changes.
    pub(crate) fn validator_changed(&mut self) {
        if self.schema.as_ref().is_some_and(|s| s.source != SqlSchemaSource::Declared) {
            self.version += 1;
            self.schema = None;
        }
    }
}

/// Whether two option documents of a collection have different validators.
pub(crate) fn validators_differ(old: &[u8], new: &[u8]) -> bool {
    fn validator(options: &[u8]) -> Option<Vec<u8>> {
        let doc = RawDoc::from_bytes(options).ok()?;
        doc.elements().find(|(key, _, _)| *key == "validator").map(|(_, _, bytes)| bytes.to_vec())
    }
    validator(old) != validator(new)
}

/// Writes a record, or its absence.
pub(crate) fn put_record(e: &mut Encoder, record: Option<&SqlSchemaRecord>) {
    let Some(r) = record else {
        e.bool(false);
        return;
    };
    e.bool(true).u8(r.source.code()).bytes(&r.json_schema).bool(r.sampled_at.is_some());
    if let Some(at) = r.sampled_at {
        e.u64(at);
    }
}

/// Reads what [`put_record`] wrote.
pub(crate) fn get_record(d: &mut Decoder<'_>) -> Result<Option<SqlSchemaRecord>, DecodeError> {
    if !d.bool()? {
        return Ok(None);
    }
    let at = d.position();
    let source =
        SqlSchemaSource::from_code(d.u8()?).ok_or(DecodeError::InvalidValue { offset: at })?;
    let json_schema = d.bytes()?.to_vec();
    let sampled_at = if d.bool()? { Some(d.u64()?) } else { None };
    Ok(Some(SqlSchemaRecord { source, json_schema, sampled_at }))
}

/// Writes the entries of every collection (Group 0's snapshot from its format 24, a backup's catalog).
pub(crate) fn encode_map(e: &mut Encoder, map: &std::collections::BTreeMap<u32, SqlSchemaEntry>) {
    e.var(map.len() as u64);
    for (id, entry) in map {
        e.u32(*id).u64(entry.version);
        put_record(e, entry.schema.as_ref());
    }
}

/// Reads what [`encode_map`] wrote.
pub(crate) fn decode_map(
    d: &mut Decoder<'_>,
) -> Result<std::collections::BTreeMap<u32, SqlSchemaEntry>, DecodeError> {
    let mut map = std::collections::BTreeMap::new();
    for _ in 0..d.var()? {
        let (id, version) = (d.u32()?, d.u64()?);
        map.insert(id, SqlSchemaEntry { version, schema: get_record(d)? });
    }
    Ok(map)
}
