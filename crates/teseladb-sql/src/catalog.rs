//! The tables a statement names over the catalogue of the cluster (025 FR-018, FR-019, contracts/schema-catalog.md).
//!
//! Each collection and each view of a database is the table `database.collection`; a name without a database uses
//! the session's. A statement that names a collection with no schema record proposes one, wrapped so that two
//! statements at once leave a single record: its identifier comes from the collection and from the version it
//! expects to find. A sampled schema is taken again when a statement names a column it lacks, once a minute at most
//! for each collection.

/// The least time between two samples of one collection, in milliseconds.
pub const RESAMPLE_INTERVAL_MS: u64 = 60_000;

/// A table: a collection or a view of a database.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableName {
    /// The database.
    pub database: String,
    /// The collection or the view.
    pub collection: String,
}

impl TableName {
    /// The table `database.collection`.
    pub fn new(database: impl Into<String>, collection: impl Into<String>) -> Self {
        Self { database: database.into(), collection: collection.into() }
    }

    /// The table a name of one or two parts stands for, with the session's database when it has one part. Names
    /// keep their case. A name of more parts is no table.
    pub fn resolve(parts: &[&str], session_database: &str) -> Option<Self> {
        match parts {
            [collection] => Some(Self::new(session_database, *collection)),
            [database, collection] => Some(Self::new(*database, *collection)),
            _ => None,
        }
    }

    /// The namespace of the table, `database.collection`.
    pub fn namespace(&self) -> String {
        format!("{}.{}", self.database, self.collection)
    }
}

/// The identifier of the proposal of a schema record: the same for every statement that expects to find the same
/// version of the same collection, so that the catalogue applies it once.
pub fn proposal_id(collection_id: &str, expected_version: u64) -> String {
    // The same on every node: a digest of the two, never a hasher seeded at random.
    let mut input = Vec::with_capacity(collection_id.len() + 9);
    input.extend_from_slice(collection_id.as_bytes());
    input.push(0);
    input.extend_from_slice(&expected_version.to_be_bytes());
    let digest = teseladb_hash::sha256(&input);
    let short: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("setSqlSchema-{short}")
}

/// Whether a statement that names a column a sampled schema lacks takes the sample again: when the schema was never
/// sampled or its sample is a minute old. Times are in milliseconds.
pub fn should_resample(sampled_at: Option<u64>, now: u64, missing_column: bool) -> bool {
    missing_column && sampled_at.is_none_or(|at| now.saturating_sub(at) >= RESAMPLE_INTERVAL_MS)
}
