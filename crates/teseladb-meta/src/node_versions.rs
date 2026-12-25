//! What each node records of the versions it runs (007 FR-027): a Group 0 setting per node, under
//! [`PREFIX`], with the snapshot format of Group 0 it reads and writes in [`FORMAT`]. Group 0
//! writes its snapshot in the lowest format a node that is not removed records, and refuses the
//! entries of a newer format until every such node records it, so that a node of the version
//! before keeps applying the log and reading the snapshots during an upgrade.

use teseladb_bson::{RawDoc, RawValue};
use teseladb_types::NodeId;

use crate::catalog::{Catalog, CatalogCommand};
use crate::command::{Group0Command, NodeState, RestoredSecurity};
use crate::embedding_models::{ListedModel, ModelKey};
use crate::group0::{
    Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ARCHIVE,
    SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS, SNAPSHOT_VERSION_WITHOUT_DB_MARKS,
    SNAPSHOT_VERSION_WITHOUT_DROPPED_AT, SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS,
    SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS, SNAPSHOT_VERSION_WITHOUT_NODE_VOTING,
    SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES, SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS,
};
use crate::tenants::TenantLimits;

/// Prefix of the Group 0 settings with each node's versions.
pub const PREFIX: &[u8] = b"nodeVersions.";
/// The field of a node's setting with the snapshot format it runs.
pub const FORMAT: &str = "format";

/// The setting of node `node`.
pub fn key(node: NodeId) -> Vec<u8> {
    [PREFIX, node.0.to_string().as_bytes()].concat()
}

/// The field of a node's setting that says it has `--archive-url` (025 FR-060).
pub const ARCHIVE: &str = "archive";

/// Whether every node that is not removed recorded that it has `--archive-url` (025 FR-060): any
/// replica may have to read an archived file. A node that recorded nothing has none.
pub fn all_archive(sm: &Group0Sm) -> bool {
    let mut nodes = sm.nodes.values().filter(|n| n.state != NodeState::Removed).peekable();
    nodes.peek().is_some()
        && nodes.all(|n| {
            sm.settings
                .get(&key(n.id))
                .and_then(|v| RawDoc::from_bytes(v).ok()?.get(ARCHIVE))
                .is_some_and(|v| matches!(v, RawValue::Boolean(true)))
        })
}

/// The field of a node's setting that says it encrypts at rest (025 FR-066, decision of
/// 30-11-2026).
pub const ENCRYPTS: &str = "encrypts";
/// The field of a node's setting that says it runs with the cluster's PKI (not `--insecure`).
pub const PKI: &str = "pki";

/// Whether some node that is not removed encrypts at rest while some node has no PKI: the
/// cluster could not share the archive key its objects would be sealed with, so an archive rule
/// is refused on every node (decision of 30-11-2026). A node that recorded nothing encrypts
/// nothing and has no PKI.
pub fn archive_keys_unshared(sm: &Group0Sm) -> bool {
    let flag = |n: &crate::group0::NodeInfo, field: &str| {
        sm.settings
            .get(&key(n.id))
            .and_then(|v| RawDoc::from_bytes(v).ok()?.get(field))
            .is_some_and(|v| matches!(v, RawValue::Boolean(true)))
    };
    let live: Vec<_> = sm.nodes.values().filter(|n| n.state != NodeState::Removed).collect();
    live.iter().any(|n| flag(n, ENCRYPTS)) && live.iter().any(|n| !flag(n, PKI))
}

/// Whether some node that is not removed encrypts at rest: the cluster's archive objects are then
/// all sealed with its archive keys, by every node (decision of 30-11-2026).
pub fn any_encrypts(sm: &Group0Sm) -> bool {
    sm.nodes.values().filter(|n| n.state != NodeState::Removed).any(|n| {
        sm.settings
            .get(&key(n.id))
            .and_then(|v| RawDoc::from_bytes(v).ok()?.get(ENCRYPTS))
            .is_some_and(|v| matches!(v, RawValue::Boolean(true)))
    })
}

/// The snapshot format a node's setting `value` records.
pub fn format_of(value: &[u8]) -> Option<u8> {
    match RawDoc::from_bytes(value).ok()?.get(FORMAT)? {
        RawValue::Int64(v) => u8::try_from(v).ok(),
        RawValue::Int32(v) => u8::try_from(v).ok(),
        _ => None,
    }
}

/// The format Group 0 writes its snapshot in: the lowest one recorded by a node that is not
/// removed, within the formats this binary writes; this binary's when no node is behind. A node
/// that recorded nothing yet runs this binary.
pub fn snapshot_format(sm: &Group0Sm) -> u8 {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)).and_then(|v| format_of(v)))
        .min()
        .unwrap_or(SNAPSHOT_VERSION)
        .clamp(SNAPSHOT_VERSION_WITHOUT_DB_MARKS, SNAPSHOT_VERSION)
}

/// Whether every node that is not removed reads snapshot format `format` and the entries that
/// came with it.
pub fn all_run(sm: &Group0Sm, format: u8) -> bool {
    snapshot_format(sm) >= format
}

/// Whether every node that is not removed reads the entry `cmd` leaves in Group 0's log. A node
/// of the version before an entry came does not decode it and stops applying Group 0 at it, so
/// whoever would propose the entry asks this first (007 FR-027): refusing it when it is applied
/// is too late for that node. The match names every command, so that a new one says here which
/// format brought it.
pub fn all_read(sm: &Group0Sm, cmd: &CatalogCommand) -> bool {
    match cmd {
        CatalogCommand::SetSqlSchema { .. } => all_run(sm, SNAPSHOT_VERSION_WITHOUT_NODE_VOTING),
        CatalogCommand::SetArchiveRule { .. }
        | CatalogCommand::ArchiveManifestAdd { .. }
        | CatalogCommand::ArchiveManifestRemove { .. } => {
            all_run(sm, SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS)
        }
        CatalogCommand::AddFieldNames { .. } => all_run(sm, SNAPSHOT_VERSION_WITHOUT_ARCHIVE),
        CatalogCommand::Create { .. }
        | CatalogCommand::Drop { .. }
        | CatalogCommand::Rename { .. }
        | CatalogCommand::Modify { .. }
        | CatalogCommand::DropDatabase { .. }
        | CatalogCommand::CreateDatabase { .. }
        | CatalogCommand::Purged { .. } => true,
    }
}

/// Whether every node that is not removed decodes the Group 0 entry `cmd` (025 FR-056, 007
/// FR-027): [`all_read`] for the catalog's commands, and the same rule for the other kinds a
/// format brought or whose bytes a format changed. Whoever proposes an entry asks this first: a
/// node of the version before stops applying Group 0 at an entry it does not decode, so the
/// state machine's own refusal, at apply time, is too late for that node.
pub fn all_read_entry(sm: &Group0Sm, cmd: &Group0Command) -> bool {
    match cmd {
        Group0Command::Catalog(c) => all_read(sm, c),
        // A search index that pins a model came with format 29 (026 FR-017).
        Group0Command::Indexes(c) if !c.pinned_models().is_empty() => {
            all_run(sm, SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS)
        }
        Group0Command::Idempotent { cmd, .. } => all_read_entry(sm, cmd),
        // Kind 34 came with format 25, kind 35 with format 26.
        Group0Command::SetNodeVoting { .. } => all_run(sm, SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS),
        Group0Command::ArchiveKey { .. } => all_run(sm, SNAPSHOT_VERSION_WITHOUT_DROPPED_AT),
        // Kind 36 came with format 28 (007 FR-040), kinds 57 to 60 with format 29 (026 FR-011, FR-062).
        Group0Command::SplitRangeTo { .. } => {
            all_run(sm, SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS)
        }
        Group0Command::RegisterEmbeddingModel(_)
        | Group0Command::SetEmbeddingModelState { .. }
        | Group0Command::SetNodeInference { .. }
        | Group0Command::SetEmbeddingProvider { .. } => {
            all_run(sm, SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS)
        }
        // The limits' last byte was a `bool`: the archive and SQL switches give it values a node
        // of the version before refuses.
        // The limits of the embeddings follow it with format 29 (026 FR-071).
        Group0Command::SetTenantLimits { limits, .. } if limits.limits_embedding() => {
            all_run(sm, SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS)
        }
        Group0Command::SetTenantLimits { limits, .. } if switched(limits) => {
            all_run(sm, SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS)
        }
        Group0Command::RestoreCatalog { catalog, security, .. } => {
            restore_format(catalog, security.as_deref()).is_none_or(|f| all_run(sm, f))
        }
        // Kind 62 came with format 30 (013 FR-005).
        Group0Command::EnrollNode { .. } => all_run(sm, SNAPSHOT_VERSION),
        _ => true,
    }
}

/// The built-in rows of the closed list that every node that is not removed announces with the same version and
/// SHA-256 (`SetNodeInference`, kind 60) and the catalog of models does not hold yet, in the order of the first
/// node's list: the built-in models Group 0's leader registers (026 FR-012). None while some node announced nothing.
#[must_use]
pub fn builtins_announced(sm: &Group0Sm) -> Vec<ListedModel> {
    let live: Vec<NodeId> =
        sm.nodes.values().filter(|n| n.state != NodeState::Removed).map(|n| n.id).collect();
    let models = &sm.embedding_models;
    let Some(first) = live.first().and_then(|n| models.nodes.get(n)) else { return Vec::new() };
    let everywhere = |row: &ListedModel| {
        live.iter().all(|n| models.nodes.get(n).is_some_and(|i| i.listed.contains(row)))
    };
    first
        .listed
        .iter()
        .filter(|row| row.builtin && everywhere(row))
        .filter(|row| {
            let key = ModelKey { name: row.name.clone(), version: row.version };
            models.get(&key).is_none()
        })
        .cloned()
        .collect()
}

/// Whether tenant limits `l` set a switch the formats before 23 do not write (025 FR-079).
fn switched(l: &TenantLimits) -> bool {
    l.archive_enabled || !l.sql_enabled
}

/// The format every node must read before a `RestoreCatalog` of `catalog` and `security` goes in
/// (007 FR-021, 025 FR-056): the sections its entry and the snapshot after it carry. `None` when
/// a node of any version reads it.
pub fn restore_format(catalog: &Catalog, security: Option<&RestoredSecurity>) -> Option<u8> {
    let tenants_switched = security.is_some_and(|s| {
        s.tenants
            .list()
            .iter()
            .any(|(id, _)| s.tenants.state(*id).is_some_and(|t| switched(&t.limits)))
    });
    let tenants_embedding = security.is_some_and(|s| {
        s.tenants
            .list()
            .iter()
            .any(|(id, _)| s.tenants.state(*id).is_some_and(|t| t.limits.limits_embedding()))
    });
    match (catalog.has_archive(), security) {
        // The models of the catalog of embedding models and the pins came with format 29 (026
        // FR-018), after the cluster parameters, and so did the embedding providers, after the models, and the limits
        // of the embeddings (FR-071).
        (_, Some(s)) if !s.models.is_empty() || !s.providers.is_empty() || tenants_embedding => {
            Some(SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS)
        }
        // The dictionaries of field names go after the archive keys (025 lane R30): only this
        // format's nodes decode a restore that carries them.
        // So do the cluster parameters, after them.
        (_, Some(s)) if !catalog.fields.is_empty() || !s.parameters.is_empty() => {
            Some(SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES)
        }
        (_, Some(s)) if !s.archive_keys.is_empty() => Some(SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES),
        _ if !catalog.sql_schemas.is_empty() => Some(SNAPSHOT_VERSION_WITHOUT_NODE_VOTING),
        (true, _) => Some(SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS),
        _ if tenants_switched => Some(SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS),
        (false, Some(_)) => Some(SNAPSHOT_VERSION_WITHOUT_ARCHIVE),
        (false, None) => None,
    }
}
