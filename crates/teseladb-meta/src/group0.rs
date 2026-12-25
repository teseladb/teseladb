//! Group 0's state machine: the cluster's nodes, the ranges with their opaque bounds and replicas,
//! the cluster settings and the cluster time. Deterministic: every replica applies the same
//! entries to the same state and gets the same results.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use teseladb_multiraft::{ApplyCtx, ApplyError, RestoreError, StateMachine};
use teseladb_types::{DecodeError, Decoder, Encoder, GroupId, NodeId};

use crate::catalog::CatalogCommand;
use crate::catalog::{Catalog, CatalogError, CollectionEntry};
use crate::changelog::Changelog;
use crate::clustertime_keys::ClusterTimeKeys;
use crate::command::snapshot_codec::{
    get_addrs, get_bytes_array, get_node_list, get_state, put_addrs, put_node_list, state_code,
};
use crate::command::{Group0Command, NodeAddrs, NodeState};
use crate::ddl_log::{DdlChange, DdlLog};
use crate::descriptors::RangeIndex;
use crate::embedding_models::{
    EmbeddingModels, JoinGap, ModelError, ModelKey, NodeInference, StateChange,
};
use crate::enroll_tokens::{EnrollTokens, TokenError};
use crate::indexes::{IndexCommand, IndexEntry, Indexes, SearchIndexStatus};
use crate::meta2::{Meta1, Meta2Range};
use crate::request::Requests;
use crate::security::{Principal, Security, SecurityError};
use crate::tenants::Tenants;

/// Version of the snapshot format (20: when each range was last split or moved, 018 FR-017).
pub const SNAPSHOT_VERSION: u8 = 30;
/// The snapshot before the keys of the used enrollment tokens (25-12-2026, 013 FR-005), still read and written while some
/// node runs it: a token serves one request, and kind 62 is refused.
pub const SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS: u8 = 29;
/// The snapshot before the catalog of embedding models of 026 (04-12-2026, FR-011), still read and written while
/// some node runs it: the cluster has no model, and kinds 57 and 58 are refused.
pub const SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS: u8 = 28;
/// The snapshot before the target cores of splits (02-12-2026, 007 FR-040), still read and
/// written while some node runs it: no split names one, and `SplitRangeTo` (kind 36) is refused.
pub const SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES: u8 = 27;
/// The snapshot before the tombstones' times of 025 (30-11-2026, FR-068), still read and written
/// while some node runs it: a dropped manifest's `dropped_at_ms` is not known (0).
pub const SNAPSHOT_VERSION_WITHOUT_DROPPED_AT: u8 = 26;
/// The snapshot before the cluster's archive keys of 025 (30-11-2026, FR-066), still read and
/// written while some node runs it: the cluster has no archive key.
pub const SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS: u8 = 25;
/// The snapshot before the non-voting nodes of 025 (30-11-2026, FR-080), still read and written
/// while some node runs it: every node votes. No node records it while one is non-voting.
pub const SNAPSHOT_VERSION_WITHOUT_NODE_VOTING: u8 = 24;
/// The snapshot before the SQL schemas of 025 (30-11-2026, FR-019), still read and written while
/// some node runs it: no collection has a SQL schema record.
pub const SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS: u8 = 23;
/// The snapshot before the archive of 025 (30-11-2026: rules, manifests and the tenants' archive
/// switch), still read and written while some node runs it: no collection has an archive.
pub const SNAPSHOT_VERSION_WITHOUT_ARCHIVE: u8 = 22;
/// The snapshot before the dictionaries of field names (14-11-2026, 003 FR-022), still read and
/// written while some node runs it: no collection has one.
pub const SNAPSHOT_VERSION_WITHOUT_FIELD_NAMES: u8 = 21;
/// The snapshot before the limits, the access list and the suspension of each tenant (05-11-2026),
/// still read and written while some node runs it: its tenants have none (007 FR-030).
pub const SNAPSHOT_VERSION_WITHOUT_TENANT_STATE: u8 = 20;
/// The snapshot before the ranges' marks (03-11-2026), still read: every range as never moved.
pub const SNAPSHOT_VERSION_WITHOUT_RANGE_MARKS: u8 = 19;
/// The snapshot before the places of the indexes (02-11-2026), still read: each index at its
/// identifier.
pub const SNAPSHOT_VERSION_WITHOUT_INDEX_PLACES: u8 = 18;
/// The snapshot before the API keys (02-11-2026), still read: none.
pub const SNAPSHOT_VERSION_WITHOUT_API_KEYS: u8 = 17;
/// The snapshot before the catalog changes (01-11-2026), still read: none recorded.
pub const SNAPSHOT_VERSION_WITHOUT_DDL: u8 = 16;
/// The snapshot before tenants (01-11-2026), still read: no tenant but the default one.
pub const SNAPSHOT_VERSION_WITHOUT_TENANTS: u8 = 15;
/// The snapshot before `config.changelog` (01-11-2026), still read: no change recorded.
pub const SNAPSHOT_VERSION_WITHOUT_CHANGELOG: u8 = 14;
/// The previous version, still read: it has no `Meta1`.
pub const SNAPSHOT_VERSION_WITHOUT_META1: u8 = 13;
/// The previous version, still read: its users and roles are kept by database and name, in name
/// order, and the order becomes the insertion order when read.
pub const SNAPSHOT_VERSION_WITH_NAMED_SECURITY: u8 = 12;
/// The version before, still read: it has no core changes either.
pub const SNAPSHOT_VERSION_WITHOUT_RELOCATIONS: u8 = 11;
/// The version before, still read: its databases have no mark either.
pub const SNAPSHOT_VERSION_WITHOUT_DB_MARKS: u8 = 10;
/// Group of Group 0.
pub const GROUP0: GroupId = GroupId(0);

/// The first word of the refusal of a join by what the node lacks of the catalog of embedding models (026 FR-017): the
/// joining node stops at it, since asking again changes nothing.
pub const JOIN_REFUSED: &str = "EmbeddingModelsLacking";

/// The refusal of a join for `gaps` (026 FR-017), [`JOIN_REFUSED`] and what the node lacks; empty without gaps.
#[must_use]
pub fn join_refusal(gaps: &[JoinGap]) -> String {
    if gaps.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = gaps
        .iter()
        .map(|g| match g {
            JoinGap::Model(k) => format!("the built-in model {} version {}", k.name, k.version),
            JoinGap::Executor { name, operator_set: 0 } => format!("the executor {name}"),
            JoinGap::Executor { name, operator_set } => {
                format!("the executor {name} with operator set {operator_set}")
            }
            JoinGap::Tokenizer { tokenizer, version } => {
                format!("the tokenizer {tokenizer} version {version}")
            }
            JoinGap::Chunker(v) => format!("the chunker version {v}"),
            JoinGap::Memory { needed, free } => format!(
                "memory of models: the loaded models need {needed} bytes and the node has {free}"
            ),
        })
        .collect();
    format!("{JOIN_REFUSED}: the node lacks {}", parts.join("; "))
}

/// A node of the cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeInfo {
    /// Identifier.
    pub id: NodeId,
    /// Addresses, name and cores.
    pub addrs: NodeAddrs,
    /// Administrative state.
    pub state: NodeState,
    /// Group 0 index at which it joined.
    pub joined_index: u64,
    /// Fingerprint of its certificate (zeros with `--insecure`).
    pub cert_fingerprint: [u8; 32],
    /// Last `boot_epoch` it reported (0 = it never started).
    pub boot_epoch: u32,
    /// Its tags (`--tags`), sorted by name (007 FR-013).
    pub tags: Vec<(String, String)>,
}

/// Role of a replica in its range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplicaRole {
    /// Votes.
    Voter,
    /// Receives the log without voting, until its change settles.
    Learner,
}

/// A range: opaque bounds, the core that holds it on every node and its replicas (data model §5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeDesc {
    /// Raft group.
    pub group: GroupId,
    /// First key.
    pub start: Vec<u8>,
    /// First key past the range (empty = no end).
    pub end: Vec<u8>,
    /// Core of every node that holds it.
    pub core: u16,
    /// Replicas, in node order.
    pub replicas: Vec<(NodeId, ReplicaRole)>,
    /// Grows with every replica change.
    pub replica_epoch: u64,
    /// Grows with every change of its bounds.
    pub generation: u64,
    /// Where its leader should be.
    pub leader_hint: Option<NodeId>,
    /// The term in which the leader named by `leader_hint` published itself; 0 if the balancer
    /// asked the range to move its leadership there (007 FR-010).
    pub leader_term: u64,
    /// A recorded split not completed yet.
    pub pending_split: Option<Vec<u8>>,
    /// A replica change waits for `ReplicasSettled`.
    pub settling: bool,
    /// Cluster time, in milliseconds, of its last split or move (a replica change, or the
    /// balancer's request for another leader), or of its creation; a merge keeps the later of
    /// both (018 FR-017). 0 in a descriptor written before it was kept.
    pub moved_ms: u64,
}

impl RangeDesc {
    /// Whether `key` falls in the range.
    pub fn contains(&self, key: &[u8]) -> bool {
        key >= self.start.as_slice() && (self.end.is_empty() || key < self.end.as_slice())
    }

    /// Nodes that hold it.
    pub fn nodes(&self) -> Vec<NodeId> {
        self.replicas.iter().map(|(n, _)| *n).collect()
    }

    /// Nodes that vote in it.
    pub fn voters(&self) -> Vec<NodeId> {
        self.replicas.iter().filter(|(_, r)| *r == ReplicaRole::Voter).map(|(n, _)| *n).collect()
    }
}

/// Why a command did not change anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group0Error {
    /// The cluster was already created.
    AlreadyBootstrapped,
    /// No `Bootstrap` yet.
    NotBootstrapped,
    /// The name or an address already belongs to another node.
    NameOrAddrTaken,
    /// Unknown node.
    NoSuchNode,
    /// A node's tags out of order by name, or a name twice.
    InvalidTags,
    /// Unknown range.
    NoSuchGroup,
    /// Empty replicas, unknown or inactive nodes, or nodes repeated.
    BadReplicas,
    /// Bounds that are empty or overlap another range.
    BadBounds,
    /// Another change of the range is in progress, or it does not match the current epoch.
    RangeBusy,
    /// A split key outside the range, on one of its bounds, or not the recorded one.
    BadSplit,
    /// No merge of those two ranges is recorded.
    NoSuchMerge,
    /// A core change to the range's own core, or to a core some node of the range lacks.
    BadCore,
    /// No core change of the range to that core is recorded.
    NoSuchRelocation,
    /// The namespace already has a collection.
    NamespaceExists,
    /// The namespace has no collection.
    NamespaceNotFound,
    /// A user or role change found its name taken (013).
    PrincipalExists(Principal),
    /// A user or role change found its name free (013).
    PrincipalNotFound(Principal),
    /// A user or role change computed from a document that changed since (013).
    SecurityConflict,
    /// A change of settings computed from a value that changed since (007 FR-017).
    SettingConflict,
    /// A signing key proposed on a state that changed since, or one to drop that is gone (013).
    ClusterTimeKeyRaced,
    /// An enrollment token that does not exist, whose secret does not match, or whose id is
    /// taken (013).
    EnrollTokenUnknown,
    /// An enrollment token already used.
    EnrollTokenUsed,
    /// An enrollment token past its expiry.
    EnrollTokenExpired,
    /// The collection already has an index with that name.
    IndexExists,
    /// No such index.
    IndexNotFound,
    /// A database whose name differs only in case from one of the catalog (D-077).
    DatabaseDifferCase,
    /// The descriptors were already handed over to Meta2 (007 FR-014).
    HandedOff,
    /// No range number is left: Group 0 gives numbers below 2^32, a Meta2 range 2^32 per range.
    OutOfGroupIds,
    /// A restore into a catalog that has collections or indexes (007 FR-021), or a tenant
    /// dropped with databases or users (FR-025).
    NotEmpty,
    /// A tenant with that name exists (007 FR-025).
    TenantExists,
    /// No tenant with that name.
    TenantNotFound,
    /// No tenant can have that name: empty, too long or with a zero byte.
    InvalidTenantName,
    /// The default tenant has no limits, access list or suspension (007 FR-030).
    InvalidOptions,
    /// An entry some node that is not removed does not read yet: it waits until every node runs
    /// the version that brought it (007 FR-027).
    NotEveryNodeRunsIt,
    /// The catalog of embedding models refused the change (026 FR-011).
    EmbeddingModel(ModelError),
    /// The embedding providers refused the change (026 FR-062).
    EmbeddingProvider(crate::embedding_providers::ProviderError),
}

impl From<TokenError> for Group0Error {
    fn from(e: TokenError) -> Group0Error {
        match e {
            TokenError::Unknown => Group0Error::EnrollTokenUnknown,
            TokenError::Used => Group0Error::EnrollTokenUsed,
            TokenError::Expired => Group0Error::EnrollTokenExpired,
        }
    }
}

/// Result of applying a Group 0 command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Group0Result {
    /// Done.
    Ok,
    /// The node created (or the one that already had that fingerprint).
    Node(NodeId),
    /// The range created.
    Range(GroupId),
    /// The collection created, or found by an implicit creation.
    Collection(CollectionEntry),
    /// The index created (kind 41).
    Index(IndexEntry),
    /// Refused: the descriptor is held by this Meta2 range (007 FR-014), where the sender
    /// repeats the order.
    Meta1(Meta2Range),
    /// The tenant created (007 FR-025).
    Tenant(u32),
    /// Nothing changed.
    Err(Group0Error),
}

/// Group 0's state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group0Sm {
    /// Cluster identifier (zeros until `Bootstrap`).
    pub cluster_id: [u8; 16],
    /// Nodes.
    pub nodes: BTreeMap<NodeId, NodeInfo>,
    /// The nodes started with `--non-voting` (025 FR-080): their replicas are permanent learners.
    /// A removed node may stay here; [`Group0Sm::permanent_learners`] leaves it out.
    pub non_voting: BTreeSet<NodeId>,
    /// Ranges.
    pub ranges: BTreeMap<GroupId, RangeDesc>,
    /// Cluster settings.
    pub settings: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Cluster time: the highest of every entry's.
    pub cluster_time_ms: u64,
    /// Last node number given.
    pub last_node: u64,
    /// Last range number given (Group 0 is 0: ranges start at 1).
    pub last_group: u64,
    /// Last applied index.
    pub applied: u64,
    /// The cluster's archive keys, wrapped (025 FR-066).
    pub archive_keys: crate::archive_keys::ArchiveKeys,
    /// The catalog (006 FR-027), shared with the operations that read it: a change copies it
    /// only while one of them still holds it.
    pub catalog: Arc<Catalog>,
    /// Index definitions of the catalog (007 FR-001).
    pub indexes: Indexes,
    /// Results of the idempotent commands (007 contract `catalog.md`).
    pub requests: Requests,
    /// The ranges by first key (007 FR-002), derived from `ranges`.
    pub range_index: RangeIndex,
    /// The number each recorded split gives its new range, by the range being split (007).
    pub split_ids: BTreeMap<GroupId, GroupId>,
    /// The core each split recorded by `SplitRangeTo` gives its new range (007 FR-040), by
    /// the range being split: `CompleteSplit` records the new range's move there.
    pub split_cores: BTreeMap<GroupId, u16>,
    /// The merges recorded and not completed nor aborted (007 FR-009), by the range that absorbs:
    /// the range absorbed and the index of the intent, which names the merge in the ranges' logs.
    pub merges: BTreeMap<GroupId, (GroupId, u64)>,
    /// The core changes recorded and not completed (007 FR-011), by range: the target core and
    /// the index of the intent, which names the change in the range's log.
    pub relocations: BTreeMap<GroupId, (u16, u64)>,
    /// Users and roles (013 FR-009).
    pub security: Security,
    /// The `$clusterTime` signing keys, sealed (013 FR-014); boxed, so that Group 0's state
    /// grows by a pointer.
    pub clustertime_keys: Box<ClusterTimeKeys>,
    /// The node enrollment tokens (013 FR-005), boxed for the same reason.
    pub enroll_tokens: Box<EnrollTokens>,
    /// The Meta2 ranges, once the descriptors were handed over to them (007 FR-014).
    pub meta1: Option<Meta1>,
    /// The history of the changes of its descriptors (`config.changelog`).
    pub changelog: Changelog,
    /// The tenants (007 FR-025), boxed to keep Group 0's state small.
    pub tenants: Box<Tenants>,
    /// The catalog changes change streams read (014 FR-014), boxed for the same reason.
    pub ddl: Box<DdlLog>,
    /// The batches that undo the changes of the users, roles and API keys, by mark (025 lane
    /// R47): a backup at a mark takes the security state of that mark. Boxed for the same reason.
    pub security_log: Box<crate::security_log::SecurityLog>,
    /// The index of the last change of the secondary indexes of each collection this node applied (009 FR-006), boxed
    /// for the same reason.
    pub index_changes: Box<IndexChanges>,
    /// The catalog of embedding models with what each node announces of its inference (026 FR-011), boxed for the
    /// same reason.
    pub embedding_models: Box<EmbeddingModels>,
    /// The embedding providers of each tenant (026 FR-062), boxed for the same reason.
    pub embedding_providers: Box<crate::embedding_providers::EmbeddingProviders>,
}

/// The Group 0 index of the last change of the secondary indexes of each collection that this node applied since it
/// started: the barrier of a change waits only for the operations of its collection (009 FR-006). It is neither kept in
/// a snapshot nor compared: a node that starts from a snapshot holds no read of the indexes older than it.
#[derive(Clone, Debug, Default)]
pub struct IndexChanges(BTreeMap<u32, u64>);

impl PartialEq for IndexChanges {
    /// Always equal: it is what this node saw, not part of Group 0's state.
    fn eq(&self, _: &IndexChanges) -> bool {
        true
    }
}

impl Eq for IndexChanges {}

impl IndexChanges {
    /// Notes that the change at `index` changed the secondary indexes of `collection`.
    pub fn note(&mut self, collection: u32, index: u64) {
        let last = self.0.entry(collection).or_insert(index);
        *last = (*last).max(index);
    }

    /// The index of the last change of the secondary indexes of `collection` this node applied.
    #[must_use]
    pub fn last(&self, collection: u32) -> Option<u64> {
        self.0.get(&collection).copied()
    }
}

impl Group0Sm {
    /// What makes a change of the replicas of range `g` asked at `epoch` come back
    /// [`Group0Error::RangeBusy`] now, cause by cause as the change looks at them: for the log
    /// of the node whose balancer sent the order, which has only the error (007 FR-010). None
    /// for a range that is free, or that Group 0 does not hold.
    pub fn busy_causes(&self, g: GroupId, epoch: u64) -> Vec<String> {
        let Some(r) = self.ranges.get(&g) else { return Vec::new() };
        let merging = self.merges.contains_key(&g)
            || crate::descriptors::merging_in(&self.merges, g).is_some();
        let causes = [
            merging.then(|| "it merges with another range".to_owned()),
            self.relocations.get(&g).map(|(core, _)| format!("it moves to core {core}")),
            r.settling.then(|| "a change of its replicas has not settled".to_owned()),
            (r.replica_epoch != epoch).then(|| {
                let at = r.replica_epoch;
                format!("its replicas are at epoch {at} and the order names {epoch}")
            }),
            r.pending_split.is_some().then(|| "it waits for its cut".to_owned()),
        ];
        causes.into_iter().flatten().collect()
    }

    /// Whether the cluster exists.
    pub fn bootstrapped(&self) -> bool {
        self.cluster_id != [0; 16]
    }

    /// Active nodes.
    pub fn active_nodes(&self) -> Vec<NodeId> {
        self.nodes.values().filter(|n| n.state == NodeState::Active).map(|n| n.id).collect()
    }

    /// Whether a node other than `except` that is not removed has the name or inter-node address
    /// of `a`.
    fn addr_taken(&self, a: &NodeAddrs, except: Option<NodeId>) -> bool {
        self.nodes.values().any(|n| {
            Some(n.id) != except
                && n.state != NodeState::Removed
                && (n.addrs.name == a.name || n.addrs.peer_addr == a.peer_addr)
        })
    }

    /// New name and addresses of a node that is not removed; the cores are those it joined with.
    fn set_node_addrs(
        &mut self,
        node: NodeId,
        addrs: &NodeAddrs,
    ) -> Result<Group0Result, Group0Error> {
        if !self.nodes.get(&node).is_some_and(|n| n.state != NodeState::Removed) {
            return Err(Group0Error::NoSuchNode);
        }
        if self.addr_taken(addrs, Some(node)) {
            return Err(Group0Error::NameOrAddrTaken);
        }
        let n = self.nodes.get_mut(&node).expect("checked above");
        n.addrs = NodeAddrs { cores: n.addrs.cores, ..addrs.clone() };
        Ok(Group0Result::Ok)
    }

    /// The tags of a node that is not removed.
    fn set_node_tags(
        &mut self,
        node: NodeId,
        tags: &[(String, String)],
    ) -> Result<Group0Result, Group0Error> {
        if !self.nodes.get(&node).is_some_and(|n| n.state != NodeState::Removed) {
            return Err(Group0Error::NoSuchNode);
        }
        if !tags.windows(2).all(|w| w[0].0 < w[1].0) {
            return Err(Group0Error::InvalidTags);
        }
        self.nodes.get_mut(&node).expect("checked above").tags = tags.to_vec();
        Ok(Group0Result::Ok)
    }

    /// `SetNodeVoting` of a node that is not removed. Making one non-voting waits until every node
    /// reads the format that brought it (007 FR-027); making it a voter again does not.
    fn set_node_voting(&mut self, node: NodeId, voting: bool) -> Result<Group0Result, Group0Error> {
        if !self.nodes.get(&node).is_some_and(|n| n.state != NodeState::Removed) {
            return Err(Group0Error::NoSuchNode);
        }
        if voting {
            self.non_voting.remove(&node);
            return Ok(Group0Result::Ok);
        }
        if !crate::node_versions::all_run(self, SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS) {
            return Err(Group0Error::NotEveryNodeRunsIt);
        }
        self.non_voting.insert(node);
        Ok(Group0Result::Ok)
    }

    /// `ArchiveKey` of a node of the cluster (025 FR-066): a new archive key or the node's
    /// wrapping of one ([`crate::archive_keys::ArchiveKeys::apply`]); it waits until every node
    /// reads the format that brought the keys. A key made at the same time as another's is
    /// refused with [`Group0Error::SettingConflict`]: its node takes the other one.
    fn archive_key(
        &mut self,
        key_id: u16,
        node: NodeId,
        wrapped: &[u8],
        shared: Option<&[u8]>,
    ) -> Result<Group0Result, Group0Error> {
        if !self.nodes.get(&node).is_some_and(|n| n.state != NodeState::Removed) {
            return Err(Group0Error::NoSuchNode);
        }
        if !crate::node_versions::all_run(self, SNAPSHOT_VERSION_WITHOUT_DROPPED_AT) {
            return Err(Group0Error::NotEveryNodeRunsIt);
        }
        match self.archive_keys.apply(key_id, node, wrapped, shared) {
            Ok(()) => Ok(Group0Result::Ok),
            Err(crate::archive_keys::ArchiveKeyRefusal::Raced) => Err(Group0Error::SettingConflict),
            Err(crate::archive_keys::ArchiveKeyRefusal::Malformed) => {
                Err(Group0Error::InvalidOptions)
            }
        }
    }

    /// Whether `node` is a non-voting node (025 FR-080).
    #[must_use]
    pub fn is_non_voting(&self, node: NodeId) -> bool {
        self.non_voting.contains(&node)
    }

    /// The permanent learners every core gives its groups: the non-voting nodes that are not
    /// removed, in order.
    #[must_use]
    pub fn permanent_learners(&self) -> Vec<NodeId> {
        self.non_voting
            .iter()
            .copied()
            .filter(|n| self.nodes.get(n).is_some_and(|i| i.state != NodeState::Removed))
            .collect()
    }

    /// Whether setting `key` to `value` records a node's format below the one that brought the
    /// non-voting nodes while one that is not removed exists (the downgrade refused, FR-056).
    fn lowers_below_node_voting(&self, key: &[u8], value: &[u8]) -> bool {
        key.starts_with(crate::node_versions::PREFIX)
            && crate::node_versions::format_of(value)
                .is_some_and(|f| f < SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS)
            && !self.permanent_learners().is_empty()
    }

    fn add_node(&mut self, addrs: &NodeAddrs, fingerprint: [u8; 32], index: u64) -> NodeId {
        self.last_node += 1;
        let id = NodeId(self.last_node);
        let info = NodeInfo {
            id,
            addrs: addrs.clone(),
            state: NodeState::Active,
            joined_index: index,
            cert_fingerprint: fingerprint,
            boot_epoch: 0,
            tags: Vec::new(),
        };
        self.nodes.insert(id, info);
        id
    }

    /// The merge that absorbs range `g`, if one is recorded: the range that absorbs it and the
    /// index of the intent.
    pub fn merging(&self, g: GroupId) -> Option<(GroupId, u64)> {
        crate::descriptors::merging_in(&self.merges, g)
    }

    /// The numbers of the capped collections in the catalog.
    pub fn capped_collections(&self) -> BTreeSet<(u32, u32)> {
        self.catalog
            .collections
            .values()
            .filter(|e| {
                matches!(
                    crate::collection_types::CollectionKind::of(&e.options),
                    Ok(crate::collection_types::CollectionKind::Capped { .. })
                )
            })
            .map(|e| (e.tenant, e.id))
            .collect()
    }

    /// An order on a data descriptor after the handoff to Meta2 (007 FR-014): the Meta2 range
    /// that holds the descriptor, if Group 0 still has it, or `NoSuchGroup`; `None` for any
    /// other command, which Group 0 applies.
    fn handed_off(&self, cmd: &Group0Command) -> Option<Group0Result> {
        // Faulty variant (007 T028): Group 0 goes on taking orders on the descriptors it handed
        // over, a stale route the Meta2 ranges never see.
        #[cfg(teseladb_bug = "meta2_stale_route")]
        let m1 = None::<&Meta1>?;
        #[cfg(not(teseladb_bug = "meta2_stale_route"))]
        let m1 = self.meta1.as_ref()?;
        let by_group = |g: &GroupId| match self.ranges.get(g) {
            Some(r) => {
                m1.holder_of(&r.end).map_or(Group0Result::Err(Group0Error::NoSuchGroup), |h| {
                    Group0Result::Meta1(h.clone())
                })
            }
            None => Group0Result::Err(Group0Error::NoSuchGroup),
        };
        Some(match cmd {
            Group0Command::CreateRange { end, .. } => {
                m1.holder_of(end).map_or(Group0Result::Err(Group0Error::BadBounds), |h| {
                    Group0Result::Meta1(h.clone())
                })
            }
            Group0Command::SetReplicas { group, .. }
            | Group0Command::ReplicasSettled { group, .. }
            | Group0Command::SetLeaderHint { group, .. }
            | Group0Command::SplitRange { group, .. }
            | Group0Command::SplitRangeTo { group, .. }
            | Group0Command::CompleteSplit { group, .. }
            | Group0Command::RelocateRange { group, .. }
            | Group0Command::CompleteRelocate { group, .. } => by_group(group),
            Group0Command::MergeRanges { left, .. }
            | Group0Command::CompleteMerge { left, .. }
            | Group0Command::AbortMerge { left, .. } => by_group(left),
            _ => return None,
        })
    }

    /// `HandoffMeta2` (007 FR-014): the Meta2 ranges that split space `04`, numbered here.
    fn handoff(&mut self, ranges: &[Meta2Range]) -> Result<Group0Result, Group0Error> {
        if self.meta1.is_some() {
            return Err(Group0Error::HandedOff);
        }
        if !crate::meta2::partitions(ranges) {
            return Err(Group0Error::BadBounds);
        }
        let good = |r: &Meta2Range| {
            let nodes: Vec<NodeId> = r.replicas.iter().map(|(n, _)| *n).collect();
            crate::descriptors::good_replicas(&nodes, &self.nodes)
                && r.replicas.iter().any(|(_, role)| *role == ReplicaRole::Voter)
        };
        if !ranges.iter().all(good) {
            return Err(Group0Error::BadReplicas);
        }
        let n = ranges.len() as u64;
        if self.last_group + n >= crate::descriptors::BLOCK_BASE {
            return Err(Group0Error::OutOfGroupIds);
        }
        let numbered = ranges
            .iter()
            .zip(self.last_group + 1..)
            .map(|(r, g)| Meta2Range { group: GroupId(g), ..r.clone() })
            .collect();
        self.last_group += n;
        let facts = crate::meta2::Meta2Cluster::of(self);
        self.meta1 = Some(Meta1 { ranges: numbered, facts, seeded: BTreeSet::new() });
        Ok(Group0Result::Ok)
    }

    /// `Meta2Seeded` (007 FR-014): Meta2 range `g` committed its first entry, so Group 0 drops
    /// the descriptors of its interval with their changes in progress.
    fn seeded(&mut self, g: GroupId) -> Result<Group0Result, Group0Error> {
        let m1 = self.meta1.as_mut().ok_or(Group0Error::NoSuchGroup)?;
        let (start, end) = m1.interval(g).ok_or(Group0Error::NoSuchGroup)?;
        m1.seeded.insert(g);
        let inside = |r: &RangeDesc| crate::meta2::in_interval(&r.end, &start, &end);
        let (gone, kept) =
            std::mem::take(&mut self.ranges).into_iter().partition(|(_, r)| inside(r));
        self.ranges = kept;
        let gone: BTreeMap<GroupId, RangeDesc> = gone;
        for (g, r) in gone {
            self.range_index.remove(&r.start);
            self.split_ids.remove(&g);
            self.split_cores.remove(&g);
            self.merges.remove(&g);
            self.relocations.remove(&g);
        }
        Ok(Group0Result::Ok)
    }

    /// `SetSettings`: every change or none, if each setting is as its change expects.
    fn set_settings(
        &mut self,
        changes: &[crate::command::SettingChange],
    ) -> Result<Group0Result, Group0Error> {
        if changes.iter().any(|c| self.settings.get(&c.key) != c.expect.as_ref()) {
            return Err(Group0Error::SettingConflict);
        }
        for c in changes {
            match &c.value {
                Some(v) => self.settings.insert(c.key.clone(), v.clone()),
                None => self.settings.remove(&c.key),
            };
        }
        Ok(Group0Result::Ok)
    }

    /// What a node that announces `inference` would lack to join the cluster (026 FR-014, FR-017): the built-in
    /// models of the catalog, the executors and operator sets of its models, the tokenizer and chunker versions its
    /// indexes pin and the memory of its loaded models. Group 0's leader refuses a join with any.
    #[must_use]
    pub fn join_gaps(&self, inference: &NodeInference) -> Vec<JoinGap> {
        self.embedding_models.join_gaps(inference)
    }

    /// The nodes that are not removed, whose announcements the catalog of embedding models reads (026 FR-012).
    fn live_nodes(&self) -> Vec<NodeId> {
        self.nodes.values().filter(|n| n.state != NodeState::Removed).map(|n| n.id).collect()
    }

    /// `SetEmbeddingModelState` (kind 58) of `model`.
    fn set_model_state(
        &mut self,
        model: &ModelKey,
        change: StateChange,
    ) -> Result<Group0Result, Group0Error> {
        let live = self.live_nodes();
        self.embedding_models
            .set_state(model, change, &live)
            .map(|()| Group0Result::Ok)
            .map_err(Group0Error::EmbeddingModel)
    }

    /// `SetNodeInference` (kind 60): what a node that is not removed announces of its inference (026 FR-012, FR-014).
    fn set_node_inference(
        &mut self,
        node: NodeId,
        inference: &NodeInference,
    ) -> Result<Group0Result, Group0Error> {
        if !self.nodes.get(&node).is_some_and(|n| n.state != NodeState::Removed) {
            return Err(Group0Error::NoSuchNode);
        }
        self.embedding_models.announce(node, inference.clone());
        Ok(Group0Result::Ok)
    }

    /// A command on the indexes (kind 41). A search index that pins models of the catalog of embedding models pins
    /// them all in this same entry (026 FR-017): one model it cannot pin refuses the whole command. A drop lets its
    /// pins go; a change keeps the pins of the definition it replaces, which answers until the new one is built, and
    /// lets those it no longer uses go when its status becomes `Ready` (FR-033).
    fn apply_indexes(
        &mut self,
        index: u64,
        mark: Option<teseladb_hlc::Hlc>,
        c: &IndexCommand,
    ) -> Result<Group0Result, Group0Error> {
        let touched = self.indexes.collection_of(c);
        let (provided, cluster): (Vec<_>, Vec<_>) =
            c.pinned_models().iter().partition(|m| m.is_provider());
        // A model of a provider is the provider's of the tenant of the index's collection (026 FR-062).
        let searched = match c {
            IndexCommand::CreateSearch { collection, .. }
            | IndexCommand::UpdateSearch { collection, .. } => Some(*collection),
            _ => None,
        };
        let tenant = searched
            .and_then(|id| self.catalog.by_number(id))
            .map(|(ns, _)| crate::tenants::split_db(&ns.db).0);
        let unprovided = provided.iter().any(|m| {
            tenant.is_none_or(|t| self.embedding_providers.with_model(t, &m.name).is_none())
        });
        if unprovided {
            return Err(Group0Error::EmbeddingModel(ModelError::NotFound));
        }
        let pins = cluster
            .into_iter()
            .map(|m| m.check(&self.embedding_models))
            .collect::<Result<Vec<_>, _>>()
            .map_err(Group0Error::EmbeddingModel)?;
        let changed = self.indexes.unpinned_by(c);
        let ddl = crate::ddl_log::index_changes(&self.catalog, &self.indexes, c);
        let live: BTreeSet<u32> = self.catalog.collections.values().map(|e| e.id).collect();
        let r = self
            .indexes
            .apply(c, |id| live.contains(&id))
            .map_err(catalog_error)
            .map(|entry| entry.map_or(Group0Result::Ok, Group0Result::Index));
        if r.is_ok() {
            match c {
                // A drop lets every pin go; a change keeps those of the definition it replaces while that one still
                // answers (026 FR-033).
                IndexCommand::DropSearch { .. } => {
                    if let Some(id) = changed {
                        self.embedding_models.unpin(id);
                    }
                }
                // The new definition built: it replaces the old one, whose models no longer in use are let go.
                IndexCommand::SetSearchStatus {
                    collection,
                    name,
                    status: SearchIndexStatus::Ready,
                } => self.release_replaced(*collection, name),
                // A node built the new definition: once every node that serves the index did, it is `Ready`.
                IndexCommand::SearchBuilt { collection, name, .. } => {
                    self.built_everywhere(*collection, name);
                }
                _ => {}
            }
            let created = match c {
                IndexCommand::CreateSearch { id, .. } => Some(*id),
                IndexCommand::UpdateSearch { .. } => changed,
                _ => None,
            };
            if let Some(id) = created {
                for (key, p) in pins {
                    // Checked above: the model is `READY`.
                    self.embedding_models.pin(&key, id, p).map_err(Group0Error::EmbeddingModel)?;
                }
            }
        }
        if let (Some(collection), Ok(_)) = (touched, &r) {
            self.index_changes.note(collection, index);
        }
        self.record_ddl(mark, &r, ddl);
        r
    }

    /// Search index `name` of collection `collection` serves its latest definition: the pins of the models only the
    /// definition it replaced used go (026 FR-033).
    fn release_replaced(&mut self, collection: u32, name: &str) {
        if let Some(s) = self.indexes.search.get(&(collection, name.to_owned())) {
            let keep: Vec<ModelKey> = s
                .models
                .iter()
                .map(|p| ModelKey { name: p.name.clone(), version: p.version })
                .collect();
            self.embedding_models.retain_pins(s.id, &keep);
        }
    }

    /// After a node reported that it built search index `name`'s latest definition: when every node that serves the
    /// index and is still in the cluster reported it, the index becomes `Ready` and the models only the definition
    /// before pinned are let go (026 FR-033, `contracts/model-catalog.md`, «Modelo que fija un índice»). A node that
    /// still serves the definition before keeps its models until then.
    fn built_everywhere(&mut self, collection: u32, name: &str) {
        let nodes = &self.nodes;
        let live = |n: u64| nodes.get(&NodeId(n)).is_some_and(|i| i.state != NodeState::Removed);
        let done =
            self.indexes.builds_of(collection, name).is_some_and(|b| b.missing(live).is_empty());
        if !done {
            return;
        }
        let key = (collection, name.to_owned());
        if let Some(s) = self.indexes.search.get_mut(&key) {
            s.status = SearchIndexStatus::Ready;
        }
        self.indexes.builds.remove(&key);
        self.release_replaced(collection, name);
    }

    /// `CreateTenant`: a valid name no tenant has, with the next number.
    fn create_tenant(&mut self, name: &str) -> Result<Group0Result, Group0Error> {
        if !crate::tenants::valid_name(name) {
            return Err(Group0Error::InvalidTenantName);
        }
        if self.tenants.id_of(name).is_some() {
            return Err(Group0Error::TenantExists);
        }
        self.tenants.add(name).map(Group0Result::Tenant).ok_or(Group0Error::OutOfGroupIds)
    }

    /// `DropTenant`: a tenant without databases, users or roles goes.
    fn drop_tenant(&mut self, name: &str) -> Result<Group0Result, Group0Error> {
        if !crate::tenants::valid_name(name) {
            return Err(Group0Error::InvalidTenantName);
        }
        let id = self.tenants.id_of(name).ok_or(Group0Error::TenantNotFound)?;
        let has_db = self.catalog.dbs.keys().any(|db| crate::tenants::split_db(db).0 == id);
        let has_user = self.security.users.docs().any(|d| crate::tenants::of_user(d) == id);
        let has_role = self.security.roles.docs().any(|d| crate::tenants::of_user(d) == id);
        if has_db || has_user || has_role {
            return Err(Group0Error::NotEmpty);
        }
        self.tenants.remove(id);
        self.forget_tenant_providers(id);
        Ok(Group0Result::Ok)
    }

    /// Applies a decoded command at `index`.
    pub fn apply_command(&mut self, index: u64, cmd: &Group0Command) -> Group0Result {
        self.apply_command_at(index, None, cmd)
    }

    /// [`Group0Sm::apply_command`] of the entry with HLC mark `mark` (the catalog keeps the mark
    /// that added each database).
    pub fn apply_command_at(
        &mut self,
        index: u64,
        mark: Option<teseladb_hlc::Hlc>,
        cmd: &Group0Command,
    ) -> Group0Result {
        if !self.bootstrapped() && !matches!(cmd, Group0Command::Bootstrap { .. }) {
            return Group0Result::Err(Group0Error::NotBootstrapped);
        }
        if let Some(r) = self.handed_off(cmd) {
            return r;
        }
        let r = match cmd {
            Group0Command::Bootstrap { cluster_id, first_node, cert_fingerprint } => {
                if self.bootstrapped() {
                    return Group0Result::Err(Group0Error::AlreadyBootstrapped);
                }
                self.cluster_id = *cluster_id;
                Ok(Group0Result::Node(self.add_node(first_node, *cert_fingerprint, index)))
            }
            Group0Command::AddNode { node, cert_fingerprint } => {
                // Idempotent by fingerprint (except the `--insecure` one, all zeros).
                let again = self.nodes.values().find(|n| {
                    *cert_fingerprint != [0; 32]
                        && n.state != NodeState::Removed
                        && n.cert_fingerprint == *cert_fingerprint
                });
                match again {
                    Some(n) => Ok(Group0Result::Node(n.id)),
                    None if self.addr_taken(node, None) => Err(Group0Error::NameOrAddrTaken),
                    None => Ok(Group0Result::Node(self.add_node(node, *cert_fingerprint, index))),
                }
            }
            Group0Command::SetNodeState { node, state } => match self.nodes.get_mut(node) {
                Some(n) => {
                    n.state = *state;
                    // A removed node's inference holds no model back (026 FR-012).
                    if *state == NodeState::Removed {
                        self.embedding_models.forget(*node);
                        // Nor does it hold back a definition the other nodes built (FR-033).
                        let pending: Vec<(u32, String)> =
                            self.indexes.builds.keys().cloned().collect();
                        for (collection, name) in pending {
                            self.built_everywhere(collection, &name);
                        }
                    }
                    Ok(Group0Result::Ok)
                }
                None => Err(Group0Error::NoSuchNode),
            },
            Group0Command::SetNodeAddrs { node, addrs } => self.set_node_addrs(*node, addrs),
            Group0Command::SetNodeTags { node, tags } => self.set_node_tags(*node, tags),
            Group0Command::SetNodeVoting { node, voting } => self.set_node_voting(*node, *voting),
            Group0Command::ArchiveKey { key_id, node, wrapped, shared } => {
                self.archive_key(*key_id, *node, wrapped, shared.as_deref())
            }
            // No node goes back to a format without the non-voting nodes while one exists.
            Group0Command::SetSetting { key, value }
                if self.lowers_below_node_voting(key, value) =>
            {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            Group0Command::SetSettings(changes)
                if changes.iter().any(|c| {
                    c.value.as_ref().is_some_and(|v| self.lowers_below_node_voting(&c.key, v))
                }) =>
            {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            Group0Command::NodeBoot { node, boot_epoch } => match self.nodes.get_mut(node) {
                Some(n) => {
                    n.boot_epoch = n.boot_epoch.max(*boot_epoch);
                    Ok(Group0Result::Ok)
                }
                None => Err(Group0Error::NoSuchNode),
            },
            Group0Command::ClusterTick { cluster_time_ms } => {
                self.cluster_time_ms = self.cluster_time_ms.max(*cluster_time_ms);
                Ok(Group0Result::Ok)
            }
            Group0Command::SetSetting { key, value } => {
                self.settings.insert(key.clone(), value.clone());
                Ok(Group0Result::Ok)
            }
            Group0Command::SetSettings(changes) => self.set_settings(changes),
            Group0Command::CreateTenant { name } => self.create_tenant(name),
            Group0Command::DropTenant { name } => self.drop_tenant(name),
            // The archive and SQL switches only go into a snapshot every node reads (025 FR-079).
            Group0Command::SetTenantLimits { limits, .. }
                if (limits.archive_enabled || !limits.sql_enabled)
                    && !crate::node_versions::all_run(
                        self,
                        SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS,
                    ) =>
            {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            // The limits of the embeddings came with format 29 (026 FR-071).
            Group0Command::SetTenantLimits { limits, .. }
                if limits.limits_embedding()
                    && !crate::node_versions::all_run(
                        self,
                        SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS,
                    ) =>
            {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            Group0Command::SetTenantLimits { tenant, limits } => {
                self.change_tenant(*tenant, |s| s.limits = limits.clone())
            }
            Group0Command::SetTenantSuspended { tenant, suspended } => {
                self.change_tenant(*tenant, |s| s.suspended = *suspended)
            }
            Group0Command::SetTenantAccess { tenant, sources } => {
                self.change_tenant(*tenant, |s| s.allowed_sources = sources.clone())
            }
            Group0Command::CreateRange { start, end, replicas } => {
                let (mut t, nodes) = self.table();
                t.create_range(start, end, replicas, nodes).map(Group0Result::Range)
            }
            Group0Command::SetReplicas { group, epoch, add, remove } => {
                let (mut t, nodes) = self.table();
                t.set_replicas(*group, *epoch, add, remove, nodes).map(|()| Group0Result::Ok)
            }
            Group0Command::ReplicasSettled { group, epoch } => {
                self.table().0.settle(*group, *epoch).map(|()| Group0Result::Ok)
            }
            Group0Command::SetLeaderHint { group, node, term } => {
                self.table().0.leader_hint(*group, *node, *term).map(|()| Group0Result::Ok)
            }
            Group0Command::SplitRange { group, at } => {
                let capped = self.capped_collections();
                self.table().0.split(*group, at, &capped).map(Group0Result::Range)
            }
            // A node of format 27 does not decode it (007 FR-027): its proposer asks first.
            Group0Command::SplitRangeTo { .. }
                if !crate::node_versions::all_run(
                    self,
                    SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS,
                ) =>
            {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            // A node of format 28 does not decode kinds 57 to 60 (026 FR-012, FR-062): their proposer asks first.
            Group0Command::RegisterEmbeddingModel(_)
            | Group0Command::SetEmbeddingModelState { .. }
            | Group0Command::SetNodeInference { .. }
            | Group0Command::SetEmbeddingProvider { .. }
                if !crate::node_versions::all_run(self, SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS) =>
            {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            Group0Command::SetEmbeddingProvider { tenant, change } => {
                self.set_embedding_provider(*tenant, change)
            }
            Group0Command::RegisterEmbeddingModel(entry) => {
                let live = self.live_nodes();
                self.embedding_models
                    .register(entry, &live)
                    .map(|()| Group0Result::Ok)
                    .map_err(Group0Error::EmbeddingModel)
            }
            Group0Command::SetEmbeddingModelState { model, change } => {
                self.set_model_state(model, *change)
            }
            Group0Command::SetNodeInference { node, inference } => {
                self.set_node_inference(*node, inference)
            }
            Group0Command::SplitRangeTo { group, at, core } => {
                let capped = self.capped_collections();
                let (mut t, nodes) = self.table();
                t.split_to(*group, at, *core, (&capped, nodes)).map(Group0Result::Range)
            }
            Group0Command::CompleteSplit { group, at, .. } => {
                self.table().0.complete_split(index, *group, at).map(Group0Result::Range)
            }
            Group0Command::MergeRanges { left, right } => {
                let capped = self.capped_collections();
                self.table().0.merge(index, (*left, *right), &capped).map(|()| Group0Result::Ok)
            }
            Group0Command::CompleteMerge { left, right } => {
                self.table().0.complete_merge(*left, *right).map(|()| Group0Result::Ok)
            }
            Group0Command::AbortMerge { left, right } => {
                self.table().0.end_merge(*left, *right).map(|()| Group0Result::Ok)
            }
            Group0Command::RelocateRange { group, core } => {
                let (mut t, nodes) = self.table();
                t.relocate(index, *group, *core, nodes).map(|()| Group0Result::Ok)
            }
            Group0Command::CompleteRelocate { group, core } => {
                self.table().0.complete_relocate(*group, *core).map(|()| Group0Result::Ok)
            }
            // A dictionary of field names only goes into a snapshot every node reads (003 FR-022).
            // The archive's records only go into a snapshot every node reads (025 FR-056).
            Group0Command::Catalog(c) if !crate::node_versions::all_read(self, c) => {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            Group0Command::Catalog(c) => {
                let ddl = crate::ddl_log::catalog_changes(&self.catalog, c);
                if let CatalogCommand::Purged { id } = c {
                    // The pins of its search indexes go with them (026 FR-017).
                    for search in self.indexes.search_ids_of(*id) {
                        self.embedding_models.unpin(search);
                    }
                    self.indexes.forget_collection(*id);
                }
                let r = Arc::make_mut(&mut self.catalog)
                    .apply_at(index, mark, c)
                    .map_err(catalog_error)
                    .map(|entry| entry.map_or(Group0Result::Ok, Group0Result::Collection));
                self.record_ddl(mark, &r, ddl);
                r
            }
            // An index that pins a model goes only into a snapshot every node reads (026 FR-017).
            Group0Command::Indexes(c)
                if !c.pinned_models().is_empty()
                    && !crate::node_versions::all_run(
                        self,
                        SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS,
                    ) =>
            {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            Group0Command::Indexes(c) => self.apply_indexes(index, mark, c),
            Group0Command::Security(ops) => {
                // What undoes the batch, read before it applies, kept once it applied.
                let undo = mark.map(|_| crate::security_log::undo_of(&self.security, ops));
                let r = self.security.apply(ops);
                if let (Some(mark), Some(undo), Ok(())) = (mark, undo, &r) {
                    self.security_log.record(mark, undo);
                }
                r.map(|()| Group0Result::Ok).map_err(|e| match e {
                    SecurityError::Exists(p) => Group0Error::PrincipalExists(p),
                    SecurityError::NotFound(p) => Group0Error::PrincipalNotFound(p),
                    SecurityError::Conflict => Group0Error::SecurityConflict,
                })
            }
            Group0Command::AddClusterTimeKey { key, after } => {
                let added = self.clustertime_keys.add(key, *after);
                added.then_some(Group0Result::Ok).ok_or(Group0Error::ClusterTimeKeyRaced)
            }
            Group0Command::ExpireClusterTimeKey { id } => {
                let gone = self.clustertime_keys.expire(*id);
                gone.then_some(Group0Result::Ok).ok_or(Group0Error::ClusterTimeKeyRaced)
            }
            Group0Command::CreateEnrollToken(t) => {
                let created = self.enroll_tokens.create(t, self.cluster_time_ms);
                created.then_some(Group0Result::Ok).ok_or(Group0Error::EnrollTokenUnknown)
            }
            Group0Command::ConsumeEnrollToken { id, secret_hash } => self
                .enroll_tokens
                .consume(id, secret_hash, self.cluster_time_ms)
                .map(|()| Group0Result::Ok)
                .map_err(Group0Error::from),
            // It changes the snapshot: a node of a format before it would not write the key.
            Group0Command::EnrollNode { .. }
                if !crate::node_versions::all_run(self, SNAPSHOT_VERSION) =>
            {
                Err(Group0Error::NotEveryNodeRunsIt)
            }
            Group0Command::EnrollNode { id, secret_hash, key_hash } => self
                .enroll_tokens
                .enroll(id, secret_hash, key_hash, self.cluster_time_ms)
                .map(|()| Group0Result::Ok)
                .map_err(Group0Error::from),
            Group0Command::HandoffMeta2 { ranges } => self.handoff(ranges),
            Group0Command::Meta2Seeded { group } => self.seeded(*group),
            Group0Command::RestoreCatalog { catalog, indexes, security } => {
                self.restore(catalog, indexes, security.as_deref(), mark)
            }
            Group0Command::EndRestore(models) => self.end_restore(models),
            Group0Command::Idempotent { req, cmd } => {
                if let Some(done) = self.requests.get(*req) {
                    return done.clone();
                }
                let done = self.apply_command_at(index, mark, cmd);
                self.requests.record(*req, done.clone());
                return done;
            }
        };
        r.unwrap_or_else(Group0Result::Err)
    }

    /// `RestoreCatalog`: a backup's catalog and index definitions, into a catalog without
    /// collections or indexes, and with them the backup's tenants and security state in place of
    /// the cluster's (FR-021, FR-037), once every node reads them. No tenant number is given
    /// twice, and the security state's version keeps growing, so the nodes see it changed.
    fn restore(
        &mut self,
        catalog: &crate::catalog::Catalog,
        indexes: &crate::indexes::Indexes,
        security: Option<&crate::command::RestoredSecurity>,
        mark: Option<teseladb_hlc::Hlc>,
    ) -> Result<Group0Result, Group0Error> {
        if !self.catalog.collections.is_empty() || !self.indexes.indexes.is_empty() {
            return Err(Group0Error::NotEmpty);
        }
        let keys = security.map(|s| s.archive_keys.clone()).unwrap_or_default();
        if !keys.is_empty() && !self.archive_keys.is_empty() {
            // The cluster made keys of its own: their ids would name other keys.
            return Err(Group0Error::NotEmpty);
        }
        let needs = crate::node_versions::restore_format(catalog, security);
        if needs.is_some_and(|v| !crate::node_versions::all_run(self, v)) {
            return Err(Group0Error::NotEveryNodeRunsIt);
        }
        // A rule or a manifest of the cold tier is restored only where every node has
        // `--archive-url` (025 FR-060, FR-068): restoring them sets the rule at once, and the
        // restored cluster reads the original's released entries from the store; without it those
        // rows would fail to read and the job would have nowhere to write.
        if restores_archive(catalog) && !crate::node_versions::all_archive(self) {
            return Err(Group0Error::InvalidOptions);
        }
        // The backup's models and the pins of its search indexes (026 FR-018), checked before
        // anything changes.
        let backup_models = security.map_or(&[][..], |s| s.models.as_slice());
        let models = self
            .embedding_models
            .restored(backup_models, indexes)
            .map_err(Group0Error::EmbeddingModel)?;
        // A provider's model an index pins is a model of the backup's provider of the tenant of the index's collection
        // (026 FR-062), as when the index was created.
        let providers = security.map(|s| &s.providers);
        for s in indexes.search.values() {
            let tenant =
                catalog.by_number(s.collection).map(|(ns, _)| crate::tenants::split_db(&ns.db).0);
            let unprovided = s.models.iter().filter(|p| p.is_provider()).any(|p| {
                !tenant.zip(providers).is_some_and(|(t, all)| all.with_model(t, &p.name).is_some())
            });
            if unprovided {
                return Err(Group0Error::EmbeddingModel(ModelError::NotFound));
            }
        }
        let mut restored = (*self.embedding_models).clone();
        restored.models = models;
        // The backup's embedding providers in place of the cluster's (026 FR-018), their models in the catalog as
        // models of level 3 of their tenant, checked against the restored models before anything changes.
        if let Some(s) = security {
            restored.provider_models.clear();
            for (tenant, names) in s.providers.model_names() {
                restored.set_provider_models(tenant, names).map_err(Group0Error::EmbeddingModel)?;
            }
            self.embedding_providers.restore_from(&s.providers);
        }
        *self.embedding_models = restored;
        let mut catalog = catalog.clone();
        catalog.mark_archive_foreign();
        self.catalog = Arc::new(catalog);
        // The original's keys in their shared form: every node of a cluster with the same PKI
        // takes them and opens the original's encrypted objects (decision of 30-11-2026).
        if !keys.is_empty() {
            self.archive_keys = keys;
        }
        self.indexes = indexes.clone();
        if let Some(s) = security {
            let mut tenants = s.tenants.clone();
            tenants.keep_numbers_above(self.tenants.last_number());
            *self.tenants = tenants;
            let version = self.security.version.max(s.security.version) + 1;
            self.security = s.security.clone();
            self.security.version = version;
            // No batch undoes a replacement: a backup at a mark before it is refused (025 lane
            // R47). Without a mark, from nowhere.
            let never = teseladb_hlc::Hlc { physical: u64::MAX, logical: u32::MAX };
            self.security_log.replaced_at(mark.unwrap_or(never));
            // The backup's cluster parameters over the cluster's own of the same names; only
            // those a backup carries, whatever names the entry holds (025 lane R47).
            for (key, value) in &s.parameters {
                if crate::command::restorable_parameter(key) {
                    self.settings.insert(key.clone(), value.clone());
                }
            }
        }
        Ok(Group0Result::Ok)
    }

    /// `EndRestore`: the models, the providers and the keys of a backup in place of those of a cluster that waits for
    /// it, which waits no more. Nothing changes if any of them cannot go in.
    fn end_restore(
        &mut self,
        backup: &crate::command::RestoredModels,
    ) -> Result<Group0Result, Group0Error> {
        if !self.settings.contains_key(crate::command::RESTORE_WAIT) {
            return Err(Group0Error::NotEmpty);
        }
        if !backup.keys.is_empty() && !self.archive_keys.is_empty() {
            // The cluster made keys of its own: their ids would name other keys.
            return Err(Group0Error::NotEmpty);
        }
        let mut models = (*self.embedding_models).clone();
        models.models = models
            .restored(&backup.models, &crate::indexes::Indexes::default())
            .map_err(Group0Error::EmbeddingModel)?;
        models.provider_models.clear();
        for (tenant, names) in backup.providers.model_names() {
            models.set_provider_models(tenant, names).map_err(Group0Error::EmbeddingModel)?;
        }
        *self.embedding_models = models;
        self.embedding_providers.restore_from(&backup.providers);
        if !backup.keys.is_empty() {
            self.archive_keys = backup.keys.clone();
        }
        self.settings.remove(crate::command::RESTORE_WAIT);
        Ok(Group0Result::Ok)
    }

    /// Records `changes` of the entry at `mark` when its command applied (`r`).
    fn record_ddl(
        &mut self,
        mark: Option<teseladb_hlc::Hlc>,
        r: &Result<Group0Result, Group0Error>,
        changes: Vec<DdlChange>,
    ) {
        let (Some(mark), Ok(result)) = (mark, r) else { return };
        let created = match result {
            Group0Result::Collection(c) => Some(c),
            _ => None,
        };
        self.ddl.record_applied(mark, changes, created);
    }

    /// The snapshot in the lowest format a node that is not removed runs (007 FR-027).
    fn encode_snapshot(&self) -> Vec<u8> {
        self.encode_snapshot_as(crate::node_versions::snapshot_format(self))
    }

    /// The snapshot in format `version`: older ones leave out what they did not have (core changes,
    /// databases' marks) and keep the users and roles by name.
    pub fn encode_snapshot_as(&self, version: u8) -> Vec<u8> {
        let mut e = Encoder::new();
        e.u8(version).raw(&self.cluster_id);
        e.u64(self.cluster_time_ms).u64(self.last_node).u64(self.last_group).u64(self.applied);
        e.var(self.nodes.len() as u64);
        for n in self.nodes.values() {
            e.u64(n.id.0);
            put_addrs(&mut e, &n.addrs);
            e.u8(state_code(n.state))
                .u64(n.joined_index)
                .raw(&n.cert_fingerprint)
                .u32(n.boot_epoch);
            crate::command::put_tags(&mut e, &n.tags);
        }
        e.var(self.ranges.len() as u64);
        for r in self.ranges.values() {
            put_range(&mut e, r, version > SNAPSHOT_VERSION_WITHOUT_RANGE_MARKS);
        }
        e.var(self.settings.len() as u64);
        for (k, v) in &self.settings {
            e.bytes(k).bytes(v);
        }
        self.catalog.encode_with(&mut e, version != SNAPSHOT_VERSION_WITHOUT_DB_MARKS);
        self.indexes.encode(&mut e);
        self.requests.encode(&mut e);
        e.var(self.split_ids.len() as u64);
        for (g, new) in &self.split_ids {
            e.u64(g.0).u64(new.0);
        }
        e.var(self.merges.len() as u64);
        for (l, (r, at)) in &self.merges {
            e.u64(l.0).u64(r.0).u64(*at);
        }
        if version > SNAPSHOT_VERSION_WITH_NAMED_SECURITY {
            self.security.encode(&mut e);
        } else {
            self.security.encode_named(&mut e);
        }
        self.clustertime_keys.encode(&mut e);
        self.enroll_tokens.encode(&mut e);
        if version > SNAPSHOT_VERSION_WITHOUT_RELOCATIONS {
            e.var(self.relocations.len() as u64);
            for (g, (core, at)) in &self.relocations {
                e.u64(g.0).u16(*core).u64(*at);
            }
        }
        if version > SNAPSHOT_VERSION_WITHOUT_META1 {
            e.bool(self.meta1.is_some());
            if let Some(m) = &self.meta1 {
                m.encode_with(&mut e, version > SNAPSHOT_VERSION_WITHOUT_TENANTS);
            }
        }
        if version > SNAPSHOT_VERSION_WITHOUT_CHANGELOG {
            self.changelog.encode(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_DDL {
            self.ddl.encode(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_TENANTS {
            let state = version > SNAPSHOT_VERSION_WITHOUT_TENANT_STATE;
            let archive = version > SNAPSHOT_VERSION_WITHOUT_ARCHIVE;
            let embed = version > SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS;
            self.tenants.encode_as(&mut e, state, archive, embed);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_API_KEYS {
            self.security.encode_keys(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_INDEX_PLACES {
            self.indexes.encode_places(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_FIELD_NAMES {
            self.catalog.encode_fields(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_ARCHIVE {
            self.catalog.encode_archive(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS {
            self.catalog.encode_sql_schemas(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_NODE_VOTING {
            e.var(self.non_voting.len() as u64);
            for n in &self.non_voting {
                e.u64(n.0);
            }
        }
        if version > SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS {
            self.archive_keys.encode(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_DROPPED_AT {
            self.catalog.encode_dropped_at(&mut e);
            // The history of the users and roles last (025 lane R47); a format-27 snapshot
            // written before it ends without it.
            self.security_log.encode(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES {
            e.var(self.split_cores.len() as u64);
            for (g, core) in &self.split_cores {
                e.u64(g.0).u16(*core);
            }
        }
        if version > SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS {
            self.embedding_models.encode(&mut e);
            // The models the search indexes pin (026 FR-017).
            self.indexes.encode_models(&mut e);
            // The embedding providers (026 FR-062).
            self.embedding_providers.encode(&mut e);
            // What the nodes reported of the builds last (FR-033).
            self.indexes.encode_builds(&mut e);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS {
            self.enroll_tokens.encode_keys(&mut e);
        }
        e.finish()
    }

    fn decode_snapshot(b: &[u8]) -> Result<Group0Sm, DecodeError> {
        let mut d = Decoder::new(b);
        let at = d.position();
        let version = d.u8()?;
        if !(SNAPSHOT_VERSION_WITHOUT_DB_MARKS..=SNAPSHOT_VERSION).contains(&version) {
            return Err(DecodeError::InvalidValue { offset: at });
        }
        let mut sm = Group0Sm {
            cluster_id: get_bytes_array(&mut d)?,
            cluster_time_ms: d.u64()?,
            last_node: d.u64()?,
            last_group: d.u64()?,
            applied: d.u64()?,
            ..Group0Sm::default()
        };
        for _ in 0..d.var()? {
            let id = NodeId(d.u64()?);
            let info = NodeInfo {
                id,
                addrs: get_addrs(&mut d)?,
                state: get_state(&mut d)?,
                joined_index: d.u64()?,
                cert_fingerprint: get_bytes_array(&mut d)?,
                boot_epoch: d.u32()?,
                tags: crate::command::get_tags(&mut d)?,
            };
            sm.nodes.insert(id, info);
        }
        for _ in 0..d.var()? {
            let desc = get_range(&mut d, version > SNAPSHOT_VERSION_WITHOUT_RANGE_MARKS)?;
            sm.ranges.insert(desc.group, desc);
        }
        sm.reindex();
        for _ in 0..d.var()? {
            let k = d.bytes()?.to_vec();
            sm.settings.insert(k, d.bytes()?.to_vec());
        }
        sm.catalog =
            Arc::new(Catalog::decode_with(&mut d, version != SNAPSHOT_VERSION_WITHOUT_DB_MARKS)?);
        sm.indexes = Indexes::decode(&mut d)?;
        sm.requests = Requests::decode(&mut d)?;
        for _ in 0..d.var()? {
            sm.split_ids.insert(GroupId(d.u64()?), GroupId(d.u64()?));
        }
        for _ in 0..d.var()? {
            let (l, r, at) = (GroupId(d.u64()?), GroupId(d.u64()?), d.u64()?);
            sm.merges.insert(l, (r, at));
        }
        sm.security = if version > SNAPSHOT_VERSION_WITH_NAMED_SECURITY {
            Security::decode(&mut d)?
        } else {
            Security::decode_named(&mut d)?
        };
        sm.clustertime_keys = Box::new(ClusterTimeKeys::decode(&mut d)?);
        sm.enroll_tokens = Box::new(EnrollTokens::decode(&mut d)?);
        if version > SNAPSHOT_VERSION_WITHOUT_RELOCATIONS {
            for _ in 0..d.var()? {
                let (g, core, at) = (GroupId(d.u64()?), d.u16()?, d.u64()?);
                sm.relocations.insert(g, (core, at));
            }
        }
        if version > SNAPSHOT_VERSION_WITHOUT_META1 && d.bool()? {
            let tenants = version > SNAPSHOT_VERSION_WITHOUT_TENANTS;
            sm.meta1 = Some(Meta1::decode_with(&mut d, tenants)?);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_CHANGELOG {
            sm.changelog = Changelog::decode(&mut d)?;
        }
        // Without the catalog's changes the history at a mark is unknown until the first entry
        // this copy applies, rather than complete from the beginning.
        sm.ddl = Box::new(match version > SNAPSHOT_VERSION_WITHOUT_DDL {
            true => DdlLog::decode(&mut d)?,
            false => DdlLog::unknown(),
        });
        if version > SNAPSHOT_VERSION_WITHOUT_TENANTS {
            let state = version > SNAPSHOT_VERSION_WITHOUT_TENANT_STATE;
            sm.tenants = Box::new(Tenants::decode_with(&mut d, state)?);
        }
        if version > SNAPSHOT_VERSION_WITHOUT_API_KEYS {
            sm.security.decode_keys(&mut d)?;
        }
        if version > SNAPSHOT_VERSION_WITHOUT_INDEX_PLACES {
            sm.indexes.decode_places(&mut d)?;
        }
        if version > SNAPSHOT_VERSION_WITHOUT_FIELD_NAMES {
            Arc::make_mut(&mut sm.catalog).decode_fields(&mut d)?;
        }
        if version > SNAPSHOT_VERSION_WITHOUT_ARCHIVE {
            Arc::make_mut(&mut sm.catalog).decode_archive(&mut d)?;
        }
        if version > SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS {
            Arc::make_mut(&mut sm.catalog).decode_sql_schemas(&mut d)?;
        }
        if version > SNAPSHOT_VERSION_WITHOUT_NODE_VOTING {
            let at = d.position();
            let n = usize::try_from(d.var()?)
                .ok()
                .filter(|&n| n <= d.remaining() / 8)
                .ok_or(DecodeError::InvalidValue { offset: at })?;
            for _ in 0..n {
                sm.non_voting.insert(NodeId(d.u64()?));
            }
        }
        if version > SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS {
            sm.archive_keys = crate::archive_keys::ArchiveKeys::decode(&mut d)?;
        }
        if version > SNAPSHOT_VERSION_WITHOUT_DROPPED_AT {
            Arc::make_mut(&mut sm.catalog).decode_dropped_at(&mut d)?;
        }
        // Without the history of the users and roles, it is complete from this snapshot on only:
        // a backup at an earlier mark is refused rather than given the users of now.
        sm.security_log = Box::new(match d.remaining() {
            0 if version <= SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES => {
                crate::security_log::SecurityLog::starting_at(sm.ddl.applied_mark)
            }
            _ => crate::security_log::SecurityLog::decode(&mut d)?,
        });
        if version > SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES {
            let at = d.position();
            let n = usize::try_from(d.var()?)
                .ok()
                .filter(|&n| n <= d.remaining() / 10)
                .ok_or(DecodeError::InvalidValue { offset: at })?;
            for _ in 0..n {
                sm.split_cores.insert(GroupId(d.u64()?), d.u16()?);
            }
        }
        if version > SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS {
            sm.embedding_models = Box::new(EmbeddingModels::decode(&mut d)?);
            sm.indexes.decode_models(&mut d)?;
            // Format 29 is not in any release yet: its providers and builds are always there, so a snapshot cut
            // short at either fails instead of reading as one without them.
            sm.embedding_providers =
                Box::new(crate::embedding_providers::EmbeddingProviders::decode(&mut d)?);
            sm.indexes.decode_builds(&mut d)?;
        }
        if version > SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS {
            sm.enroll_tokens.decode_keys(&mut d)?;
        }
        d.finish()?;
        Ok(sm)
    }
}

/// A descriptor as the snapshots of Group 0 and of the Meta2 ranges write it; `marks`: with
/// [`RangeDesc::moved_ms`] (the formats before it leave it out).
pub(crate) fn put_range(e: &mut Encoder, r: &RangeDesc, marks: bool) {
    e.u64(r.group.0).bytes(&r.start).bytes(&r.end).u16(r.core);
    put_replicas(e, &r.replicas);
    e.u64(r.replica_epoch).u64(r.generation).u64(r.leader_hint.map_or(0, |n| n.0));
    e.u64(r.leader_term);
    e.bool(r.pending_split.is_some()).bytes(r.pending_split.as_deref().unwrap_or(&[]));
    e.bool(r.settling);
    if marks {
        e.u64(r.moved_ms);
    }
}

/// Replicas as every node, then the learners.
pub(crate) fn put_replicas(e: &mut Encoder, replicas: &[(NodeId, ReplicaRole)]) {
    let nodes: Vec<NodeId> = replicas.iter().map(|(n, _)| *n).collect();
    put_node_list(e, &nodes);
    let learners: Vec<NodeId> = replicas
        .iter()
        .filter(|(_, role)| *role == ReplicaRole::Learner)
        .map(|(n, _)| *n)
        .collect();
    put_node_list(e, &learners);
}

/// Replicas written by [`put_replicas`].
pub(crate) fn get_replicas(d: &mut Decoder<'_>) -> Result<Vec<(NodeId, ReplicaRole)>, DecodeError> {
    let (nodes, learners) = (get_node_list(d)?, get_node_list(d)?);
    Ok(nodes
        .into_iter()
        .map(|n| {
            let role =
                if learners.contains(&n) { ReplicaRole::Learner } else { ReplicaRole::Voter };
            (n, role)
        })
        .collect())
}

/// A descriptor written by [`put_range`] with the same `marks`.
pub(crate) fn get_range(d: &mut Decoder<'_>, marks: bool) -> Result<RangeDesc, DecodeError> {
    let group = GroupId(d.u64()?);
    let (start, end, core) = (d.bytes()?.to_vec(), d.bytes()?.to_vec(), d.u16()?);
    let replicas = get_replicas(d)?;
    let (replica_epoch, generation, hint) = (d.u64()?, d.u64()?, d.u64()?);
    let leader_term = d.u64()?;
    let split = d.bool()?;
    let at = d.bytes()?.to_vec();
    Ok(RangeDesc {
        group,
        start,
        end,
        core,
        replicas,
        replica_epoch,
        generation,
        leader_hint: (hint != 0).then_some(NodeId(hint)),
        leader_term,
        pending_split: split.then_some(at),
        settling: d.bool()?,
        moved_ms: if marks { d.u64()? } else { 0 },
    })
}

/// Whether a restore of `catalog` brings a rule or a manifest entry of the cold tier (025
/// FR-068): the dropped manifests do not count, since the restore leaves them out.
pub fn restores_archive(catalog: &Catalog) -> bool {
    catalog.archive.values().any(|s| s.rule.is_some() || !s.entries.is_empty())
}

fn catalog_error(e: CatalogError) -> Group0Error {
    match e {
        CatalogError::NamespaceExists => Group0Error::NamespaceExists,
        CatalogError::NamespaceNotFound => Group0Error::NamespaceNotFound,
        CatalogError::IndexExists => Group0Error::IndexExists,
        CatalogError::IndexNotFound => Group0Error::IndexNotFound,
        CatalogError::DatabaseDifferCase => Group0Error::DatabaseDifferCase,
        CatalogError::ArchiveHasEntries
        | CatalogError::ArchiveWithoutRule
        | CatalogError::ArchiveReleased => Group0Error::InvalidOptions,
    }
}

impl StateMachine for Group0Sm {
    type Output = Group0Result;

    fn apply(&mut self, payload: &[u8], ctx: &ApplyCtx) -> Result<Group0Result, ApplyError> {
        // An entry at or below the state it holds (a restored snapshot whose state runs past
        // the snapshot's index, which Raft hands those entries out again from) is in that
        // state already: applied again, a command would act twice (a node or range created
        // twice, an identifier given out twice).
        if ctx.index <= self.applied {
            return Ok(Group0Result::Ok);
        }
        let cmd = Group0Command::decode(payload).map_err(|e| ApplyError(format!("{e:?}")))?;
        self.applied = ctx.index;
        // The first mark this copy sees after a snapshot that did not know its marks: the
        // history of the users and roles starts there (025 lane R47), and so does that of the
        // catalog's changes when the snapshot did not carry it (their floors were unknown).
        if self.ddl.applied_mark.is_none() {
            self.security_log.floor = match self.security_log.floor_unknown() {
                true => ctx.ts,
                false => self.security_log.floor.max(ctx.ts),
            };
            if self.ddl.floor_unknown() {
                self.ddl.floor = ctx.ts;
            }
        }
        self.ddl.applied_mark = self.ddl.applied_mark.max(Some(ctx.ts));
        self.cluster_time_ms = self.cluster_time_ms.max(ctx.ts.physical);
        Ok(self.apply_command_at(ctx.index, Some(ctx.ts), &cmd))
    }

    fn skip(&mut self, index: u64) {
        self.applied = index;
    }

    fn snapshot(&self) -> Vec<u8> {
        self.encode_snapshot()
    }

    fn restore(&mut self, snap: &[u8]) -> Result<(), RestoreError> {
        *self = Group0Sm::decode_snapshot(snap).map_err(|e| RestoreError(format!("{e:?}")))?;
        Ok(())
    }

    fn applied_index(&self) -> u64 {
        self.applied
    }
}
