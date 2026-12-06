//! The node's routing table for the client connections (007 FR-003): core 0 writes it from its
//! copy of Group 0 whenever the ranges change, and a connection reads it to send each request to
//! the core of the range that holds its key. That core's router finds the range's leader. Core 0
//! also publishes every node's tags, which reads with a `readPreference` match (FR-013), and the
//! cluster's write gates, which every write looks at (FR-029).
//!
//! Each shard reads its own copy of what core 0 published, without a lock, and takes the new one
//! once core 0 publishes again (023 FR-020, [`Published`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use teseladb_meta::group0::{RangeDesc, ReplicaRole};
use teseladb_router::table::{RouteEntry, RouteTable};
use teseladb_types::{GroupId, NodeId};
use teseladb_wire::commands::write_block::WriteGate;

use crate::hosting::Hosting;
use crate::published::Published;

/// The routing table and the cores of its ranges as one worker last read them
/// ([`SharedRoutes::route_of`]).
#[derive(Debug, Default)]
pub struct RouteCache {
    table: Option<(u64, Arc<RouteTable>)>,
    /// The hosting version they were read at, and the single core of each range read since.
    cores: (u64, BTreeMap<GroupId, Option<u16>>),
}

/// Every node's tags, by node.
pub type NodeTags = BTreeMap<NodeId, Vec<(String, String)>>;

/// The routing table shared by core 0 and the client workers, and the nodes' tags.
#[derive(Clone, Debug, Default)]
pub struct SharedRoutes {
    /// Its version grows after every new table: a worker keeps the table it read until it moves.
    table: Published<RouteTable>,
    tags: Published<NodeTags>,
    /// The nodes Group 0 holds as non-voting and not removed (025 FR-080).
    non_voting: Published<Vec<NodeId>>,
    /// The replicas of each range with their roles in Group 0's descriptor, from which [`SharedRoutes::learners`]
    /// takes the learners: the leaf fragments of a statement read those of the non-voting nodes (025 FR-081).
    learners: Published<BTreeMap<GroupId, Vec<(NodeId, ReplicaRole)>>>,
    /// The ranges whose cut Group 0 recorded and this node's copy has not completed: each may already refuse the keys
    /// past the cut while the table still names it for them ([`SharedRoutes::cut_pending`]).
    cutting: Published<BTreeSet<GroupId>>,
    /// Which cores of the node hold each range: a range on its way to another core is sent to
    /// the core that holds it (007 FR-011).
    hosting: Hosting,
    /// The `fsync` locks and the user write block as this node's copy of Group 0 has them.
    gate: Published<WriteGate>,
    /// The highest feature compatibility version every node runs, when one runs less than this
    /// binary's latest (FR-027).
    fcv_limit: Published<Option<String>>,
    /// Every node keeps the documents of a new collection in `_id` order (D-153).
    ordered_ids: Arc<std::sync::atomic::AtomicBool>,
    /// Every node has `--archive-url` (025 FR-060).
    archive_ready: Arc<std::sync::atomic::AtomicBool>,
    /// Some node encrypts at rest and some node has no PKI: the archive key cannot be shared
    /// (025 FR-066, decision of 30-11-2026).
    archive_unshared: Arc<std::sync::atomic::AtomicBool>,
    /// Some node encrypts at rest: every node seals the archive's objects with the cluster's keys.
    archive_encrypts: Arc<std::sync::atomic::AtomicBool>,
    /// Every node speaks the protocol of the SQL frames (025 FR-056).
    sql_frames: Arc<std::sync::atomic::AtomicBool>,
    /// Every node reads the archive's range commands (025 FR-056).
    archive_commands: Arc<std::sync::atomic::AtomicBool>,
    /// The nodes that recorded that they hold or write column pieces (025 FR-056).
    piece_holders: Arc<std::sync::atomic::AtomicUsize>,
    /// The cluster's identifier, once Group 0 has it: it names the cluster's objects in the
    /// cold tier's store (025 FR-061).
    cluster_id: Arc<std::sync::OnceLock<[u8; 16]>>,
    /// Every node reads collections spread over partitions (D-186).
    partitions: Arc<std::sync::atomic::AtomicBool>,
    /// Every node reads a count with the span its asker routed it to (007 FR-039, protocol 8).
    spanned_counts: Arc<std::sync::atomic::AtomicBool>,
    /// Every node reads keyed stages fed by other stages, with chains (025 FR-043, protocol 9).
    stage_chains: Arc<std::sync::atomic::AtomicBool>,
    /// The state of each tenant but the default one: its limits, its access list and whether it
    /// is suspended (FR-030, FR-034, FR-035).
    tenants: Published<TenantStates>,
    /// What this node counts and limits of each tenant (FR-032, FR-033).
    limiter: Arc<crate::tenant_limits::TenantLimiter>,
    /// The tenants' names, for the messages of their quotas.
    tenant_names: Published<BTreeMap<u32, String>>,
    /// The data each tenant uses in the cluster, as this node last read it (FR-031).
    usage: Published<BTreeMap<u32, u64>>,
    /// The nodes of the cluster that are not removed, among which a tenant's margin is shared.
    nodes: Arc<std::sync::atomic::AtomicUsize>,
    /// This node's copy of the catalog, which core 0 publishes before it answers any change of
    /// it: the workers read it here instead of asking core 0 on every command (H-017 of the
    /// native tests against the reference server, whose operations take the latest catalog the same
    /// way).
    catalog: Published<Option<Arc<teseladb_meta::catalog::Catalog>>>,
    /// This node's copy of the cluster settings, published the same way (H-017).
    settings: Published<Option<Arc<Settings>>>,
    /// Some collection's manifest has released entries in the published catalog (025 T157): the
    /// reads of every other collection ask only this flag.
    released: Arc<std::sync::atomic::AtomicBool>,
    /// The store the reads of released windows take files from, and the files they took
    /// (`--archive-url`, 025 FR-063).
    archive_files: Arc<std::sync::OnceLock<Arc<crate::archive_reads::ArchiveFiles>>>,
    /// The rings the keys of the embedding providers are sealed with (026 FR-063).
    provider_keys: Arc<std::sync::OnceLock<Arc<crate::embed_providers::ProviderRings>>>,
    /// The search indexes with derived writes (026 FR-065), published with the ranges.
    embed: Published<crate::embed_ranges::EmbedIndexes>,
}

/// The cluster settings by key, as Group 0 has them.
pub type Settings = BTreeMap<Vec<u8>, Vec<u8>>;

/// The state of each tenant, by number.
pub type TenantStates = BTreeMap<u32, teseladb_meta::tenants::TenantState>;

/// Publishes `v` in place of what `p` holds; the shards take it at their next read (023 FR-020).
fn replace<T>(p: &Published<T>, v: Arc<T>) {
    p.publish(v);
}

/// This thread's copy of what `p` holds, read without a lock.
fn read<T: Clone + 'static>(p: &Published<T>) -> Arc<T> {
    p.get()
}

impl SharedRoutes {
    /// The table that sends each range to the core of the node that holds it in `hosting`.
    pub fn with_hosting(self, hosting: Hosting) -> SharedRoutes {
        SharedRoutes { hosting, ..self }
    }

    /// `e` with the core that holds its range on this node, when only one does.
    fn local(&self, mut e: RouteEntry) -> RouteEntry {
        if let Some(core) = self.hosting.single(e.group) {
            e.core = core;
        }
        e
    }

    /// Replaces the table with one built from Group 0's descriptors.
    pub fn publish(&self, ranges: &[RangeDesc]) {
        let mut t = RouteTable::default();
        t.set_non_voting(read(&self.non_voting).to_vec());
        t.refresh_ranges(ranges.iter());
        replace(&self.table, Arc::new(t));
        replace(&self.learners, Arc::new(replicas_of(ranges)));
        let cutting = ranges.iter().filter(|d| d.pending_split.is_some()).map(|d| d.group);
        replace(&self.cutting, Arc::new(cutting.collect()));
    }

    /// Whether Group 0, as this node's copy has it, recorded a cut of range `g` it has not completed (007 FR-007): the
    /// range refuses the keys past the cut as soon as it applies it, before the copy completes the cut and the table
    /// names the new range, so a refusal of such a range says the table is behind, not that the request is wrong.
    pub fn cut_pending(&self, g: GroupId) -> bool {
        read(&self.cutting).contains(&g)
    }

    /// The nodes with a learner replica of range `g` (025 FR-081): a non-voting node's permanent one, or a node's
    /// on its way to vote.
    pub fn learners(&self, g: GroupId) -> Vec<NodeId> {
        let replicas = read(&self.learners);
        let Some(replicas) = replicas.get(&g) else { return Vec::new() };
        learners_among(replicas, &self.non_voting())
    }

    /// The range that holds `key` and the core of this node that holds it, from the table and
    /// cores `cache` keeps for one worker: it reads them again only when the table or the cores
    /// changed, so a read touches no lock and no counter other workers write (H-013).
    pub fn route_of(&self, cache: &mut RouteCache, key: &[u8]) -> Option<(GroupId, u16)> {
        self.span_of(cache, key).map(|(g, core, _)| (g, core))
    }

    /// [`Routes::route_of`] with the end of the key's range (empty: the end of the keys).
    pub fn span_of<'a>(
        &self,
        cache: &'a mut RouteCache,
        key: &[u8],
    ) -> Option<(GroupId, u16, &'a [u8])> {
        self.refresh(cache);
        let e = cache.table.as_ref()?.1.lookup(key)?;
        let single = *cache.cores.1.entry(e.group).or_insert_with(|| self.hosting.single(e.group));
        Some((e.group, single.unwrap_or(e.core), e.end.as_slice()))
    }

    /// The range that holds the keys just below `bound` (a backward read's first, H-003), as
    /// [`Routes::span_of`] gives it, with that range's start.
    pub fn span_below<'a>(
        &self,
        cache: &'a mut RouteCache,
        bound: &[u8],
    ) -> Option<(GroupId, u16, &'a [u8])> {
        self.refresh(cache);
        let e = cache.table.as_ref()?.1.lookup_below(bound)?;
        let single = *cache.cores.1.entry(e.group).or_insert_with(|| self.hosting.single(e.group));
        Some((e.group, single.unwrap_or(e.core), e.start.as_slice()))
    }

    /// Takes again into `cache` the table or the cores that changed since it read them.
    fn refresh(&self, cache: &mut RouteCache) {
        let tv = self.table.version();
        if cache.table.as_ref().is_none_or(|(v, _)| *v != tv) {
            cache.table = Some((tv, self.table()));
        }
        let hv = self.hosting.version();
        if cache.cores.0 != hv {
            cache.cores = (hv, BTreeMap::new());
        }
    }

    /// Replaces the nodes' tags with `tags`.
    pub fn publish_tags(&self, tags: NodeTags) {
        replace(&self.tags, Arc::new(tags));
    }

    /// Every node's tags.
    pub fn tags(&self) -> Arc<NodeTags> {
        read(&self.tags)
    }

    /// Replaces the non-voting nodes with `nodes` (025 FR-080).
    pub fn publish_non_voting(&self, nodes: Vec<NodeId>) {
        // The table already published lists their replicas among no range's voters from now on either.
        let mut t = RouteTable::clone(&read(&self.table));
        t.set_non_voting(nodes.clone());
        replace(&self.table, Arc::new(t));
        replace(&self.non_voting, Arc::new(nodes));
    }

    /// The nodes Group 0 holds as non-voting and not removed, in order.
    pub fn non_voting(&self) -> Arc<Vec<NodeId>> {
        read(&self.non_voting)
    }

    /// Replaces the write gates with `gate`.
    pub fn publish_gate(&self, gate: WriteGate) {
        replace(&self.gate, Arc::new(gate));
    }

    /// Replaces the published catalog with `catalog`.
    pub fn publish_catalog(&self, catalog: Arc<teseladb_meta::catalog::Catalog>) {
        let released =
            catalog.archive.values().any(teseladb_meta::archive::ArchiveState::has_released);
        self.released.store(released, std::sync::atomic::Ordering::Relaxed);
        replace(&self.catalog, Arc::new(Some(catalog)));
    }

    /// Whether some collection of the published catalog has released entries (025 T157).
    ///
    /// A relaxed load (MQLR row 14): every MQL read asks it, and while no collection has
    /// released entries nothing else of the cold tier runs. The flag orders nothing:
    /// [`SharedRoutes::publish_catalog`] stores it before it publishes the catalog, and a read
    /// that sees it set takes the catalog through the catalog's own publication.
    #[inline]
    pub fn any_released(&self) -> bool {
        self.released.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Sets the store the reads of released windows take files from; the first one stays.
    pub fn set_archive_files(&self, files: Arc<crate::archive_reads::ArchiveFiles>) {
        let _ = self.archive_files.set(files);
    }

    /// The store of the reads of released windows, when the node has `--archive-url`.
    pub fn archive_files(&self) -> Option<Arc<crate::archive_reads::ArchiveFiles>> {
        self.archive_files.get().cloned()
    }

    /// Sets the rings of the providers' keys; the first ones stay.
    pub fn set_provider_keys(&self, rings: Arc<crate::embed_providers::ProviderRings>) {
        let _ = self.provider_keys.set(rings);
    }

    /// The rings of the providers' keys, when the node has a master key or a PKI.
    pub fn provider_keys(&self) -> Option<Arc<crate::embed_providers::ProviderRings>> {
        self.provider_keys.get().cloned()
    }

    /// Replaces the published indexes with derived writes (026 FR-065), which the node's embedding
    /// leader reads.
    pub fn publish_embed(&self, indexes: Arc<crate::embed_ranges::EmbedIndexes>) {
        replace(&self.embed, indexes);
    }

    /// The indexes with derived writes core 0 published last.
    pub fn embed_indexes(&self) -> Arc<crate::embed_ranges::EmbedIndexes> {
        read(&self.embed)
    }

    /// The catalog core 0 published last; `None` before the cluster exists.
    pub fn catalog(&self) -> Option<Arc<teseladb_meta::catalog::Catalog>> {
        (*read(&self.catalog)).clone()
    }

    /// Replaces the published cluster settings with `settings`.
    pub fn publish_settings(&self, settings: Arc<Settings>) {
        replace(&self.settings, Arc::new(Some(settings)));
    }

    /// The cluster settings core 0 published last; `None` before the cluster exists.
    pub fn settings(&self) -> Option<Arc<Settings>> {
        (*read(&self.settings)).clone()
    }

    /// The write gates.
    pub fn gate(&self) -> WriteGate {
        *read(&self.gate)
    }

    /// Replaces the tenants' states with `states`.
    pub fn publish_tenants(&self, states: Arc<TenantStates>) {
        replace(&self.tenants, states);
    }

    /// Replaces the tenants' names with `names`.
    pub fn publish_tenant_names(&self, names: Arc<BTreeMap<u32, String>>) {
        replace(&self.tenant_names, names);
    }

    /// The name of tenant `id`.
    pub fn tenant_name(&self, id: u32) -> Option<String> {
        read(&self.tenant_names).get(&id).cloned()
    }

    /// Replaces the data each tenant uses with `usage`.
    pub fn publish_usage(&self, usage: Arc<BTreeMap<u32, u64>>) {
        replace(&self.usage, usage);
    }

    /// The data each tenant uses in the cluster, as this node last read it.
    pub fn usage(&self) -> Arc<BTreeMap<u32, u64>> {
        read(&self.usage)
    }

    /// Records how many nodes of the cluster are not removed.
    pub fn publish_nodes(&self, n: usize) {
        self.nodes.store(n, std::sync::atomic::Ordering::Release);
    }

    /// How many nodes of the cluster are not removed; at least one.
    pub fn nodes(&self) -> usize {
        self.nodes.load(std::sync::atomic::Ordering::Acquire).max(1)
    }

    /// What this node counts and limits of each tenant.
    pub fn limiter(&self) -> &crate::tenant_limits::TenantLimiter {
        &self.limiter
    }

    /// The tenants' states; the same `Arc` until core 0 publishes a change.
    pub fn tenants(&self) -> Arc<TenantStates> {
        read(&self.tenants)
    }

    /// Replaces the nodes' feature compatibility version limit with `limit`.
    pub fn publish_fcv_limit(&self, limit: Option<String>) {
        replace(&self.fcv_limit, Arc::new(limit));
    }

    /// The nodes' feature compatibility version limit.
    pub fn fcv_limit(&self) -> Option<String> {
        (*read(&self.fcv_limit)).clone()
    }

    /// Records whether every node keeps the documents of a new collection in `_id` order.
    pub fn publish_ordered_ids(&self, on: bool) {
        self.ordered_ids.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Records whether every node reads collections spread over partitions (D-186).
    pub fn publish_partitions(&self, on: bool) {
        self.partitions.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Whether a new collection is spread over partitions (D-186).
    pub fn partitions(&self) -> bool {
        self.partitions.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Records whether every node reads a count with the span its asker routed it to.
    pub fn publish_spanned_counts(&self, on: bool) {
        self.spanned_counts.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Whether a count carries the span its asker routed it to: once every node reads it.
    pub fn spanned_counts(&self) -> bool {
        self.spanned_counts.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Records whether every node reads keyed stages fed by other stages (025 FR-043).
    pub fn publish_stage_chains(&self, on: bool) {
        self.stage_chains.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Whether a coordinator may open keyed stages fed by other stages, with chains, or sending to another stage:
    /// once every node reads them (`teseladb_sqlexec::keyed::CHAINED_SPEC_VERSION`).
    pub fn stage_chains(&self) -> bool {
        self.stage_chains.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Records whether every node has `--archive-url` (025 FR-060).
    pub fn publish_archive_ready(&self, on: bool) {
        self.archive_ready.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Records the cluster's identifier; it never changes once set.
    pub fn publish_cluster_id(&self, id: [u8; 16]) {
        let _ = self.cluster_id.set(id);
    }

    /// The cluster's identifier in hexadecimal, once Group 0 has it.
    pub fn cluster_hex(&self) -> Option<String> {
        self.cluster_id.get().map(|id| id.iter().map(|b| format!("{b:02x}")).collect())
    }

    /// Records whether every node reads `Freeze`, `Release` and `ClearedIndexes` (025 FR-056).
    pub fn publish_archive_commands(&self, on: bool) {
        self.archive_commands.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Records how many nodes hold or write column pieces (025 FR-056).
    pub fn publish_piece_holders(&self, nodes: usize) {
        self.piece_holders.store(nodes, std::sync::atomic::Ordering::Release);
    }

    /// How many nodes hold or write column pieces, which the version before does not read: the
    /// way down from the latest feature version waits until none does.
    pub fn piece_holders(&self) -> usize {
        self.piece_holders.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether every node reads the archive's range commands, so that a leader may propose them.
    pub fn archive_commands(&self) -> bool {
        self.archive_commands.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether every node has `--archive-url`, so that an archive rule may be set.
    pub fn archive_ready(&self) -> bool {
        self.archive_ready.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Records whether some node encrypts at rest while some node has no PKI.
    pub fn publish_archive_unshared(&self, on: bool) {
        self.archive_unshared.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Records whether some node encrypts at rest.
    pub fn publish_archive_encrypts(&self, on: bool) {
        self.archive_encrypts.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Whether some node of the cluster encrypts at rest.
    pub fn archive_encrypts(&self) -> bool {
        self.archive_encrypts.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether the cluster could not share the archive key its objects would be sealed with.
    pub fn archive_unshared(&self) -> bool {
        self.archive_unshared.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Publishes whether every node speaks the protocol of the SQL frames (025 FR-056).
    pub fn publish_sql_frames(&self, on: bool) {
        self.sql_frames.store(on, std::sync::atomic::Ordering::Release);
    }

    /// Whether every node speaks the protocol of the SQL frames, so that the `sql` command runs.
    pub fn sql_frames(&self) -> bool {
        self.sql_frames.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether a new collection keeps its documents in `_id` order (D-153).
    pub fn ordered_ids(&self) -> bool {
        self.ordered_ids.load(std::sync::atomic::Ordering::Acquire)
    }

    fn table(&self) -> Arc<RouteTable> {
        read(&self.table)
    }

    /// The range that holds `key`, as the table knows it.
    pub fn lookup(&self, key: &[u8]) -> Option<RouteEntry> {
        self.table().lookup(key).cloned().map(|e| self.local(e))
    }

    /// The range that holds the keys just below `bound`, as the table knows it (H-003).
    pub fn lookup_below(&self, bound: &[u8]) -> Option<RouteEntry> {
        self.table().lookup_below(bound).cloned().map(|e| self.local(e))
    }

    /// The entry of range `g`.
    pub fn entry(&self, g: GroupId) -> Option<RouteEntry> {
        self.table().entry(g).cloned().map(|e| self.local(e))
    }

    /// The ranges in key order.
    pub fn entries(&self) -> Vec<RouteEntry> {
        self.table().entries().cloned().map(|e| self.local(e)).collect()
    }

    /// Whether a core of node `me` (this node) holds, with its data, a replica of a range with keys in `[start, end)`
    /// (an empty `end`: up to the end of the keys): the search indexes over those keys are built here only then, and
    /// the node lets go of them once it holds none (026 FR-035, 011 FR-013). The range's descriptor has to name the
    /// node among its replicas: a replica removed from it (moved away, the node drained) no longer counts, though its
    /// core may still hold the range in its log.
    pub fn holds_data_in(&self, me: NodeId, start: &[u8], end: &[u8]) -> bool {
        let replicas = read(&self.learners);
        let named = |g: GroupId| replicas.get(&g).is_some_and(|r| r.iter().any(|(n, _)| *n == me));
        self.table().entries().any(|e| {
            let overlaps = (e.end.is_empty() || start < e.end.as_slice())
                && (end.is_empty() || e.start.as_slice() < end);
            overlaps && self.hosting.holds_data(e.group) && named(e.group)
        })
    }

    /// The nodes with a replica, voter or learner, of a range with keys in `[start, end)` (an empty `end`: up to the
    /// end of the keys): those that serve the search indexes over those keys (026 FR-033).
    pub fn data_nodes_in(&self, start: &[u8], end: &[u8]) -> Vec<NodeId> {
        let mut nodes = std::collections::BTreeSet::new();
        for e in self.table().entries() {
            let overlaps = (e.end.is_empty() || start < e.end.as_slice())
                && (end.is_empty() || e.start.as_slice() < end);
            if overlaps {
                nodes.extend(e.voters.iter().copied());
                nodes.extend(self.learners(e.group));
            }
        }
        nodes.into_iter().collect()
    }

    /// Where range `g`, gone from the table, stands on this node (005 FR-036): what a replica
    /// of it here kept when another range absorbed it, or whether a core still holds it.
    pub fn gone(&self, g: GroupId) -> Gone {
        match self.hosting.merged_away(g) {
            Some(kept) => Gone::Merged(kept),
            None if self.hosting.held(g) => Gone::Leaving,
            None => Gone::Unknown,
        }
    }
}

/// Where a range gone from the routing table stands on this node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gone {
    /// A replica of it here was absorbed by another range, with what it kept of its log.
    Merged(crate::hosting::MergedAway),
    /// A core of this node still holds it: its replica goes in a moment.
    Leaving,
    /// No replica of it was here.
    Unknown,
}

/// The replicas of each of `ranges`, with their roles in its descriptor.
fn replicas_of(ranges: &[RangeDesc]) -> BTreeMap<GroupId, Vec<(NodeId, ReplicaRole)>> {
    ranges.iter().map(|d| (d.group, d.replicas.clone())).collect()
}

/// The learners among `replicas` (025 FR-081): a replica the descriptor holds as a learner (a node on its way to
/// vote, or a non-voting node's before its change settled), and every replica on a node of `non_voting`. Once a
/// change of the range's replicas settles, its descriptor holds every replica as a voter, though the replica of a
/// non-voting node stays a learner in the range's configuration and never votes.
fn learners_among(replicas: &[(NodeId, ReplicaRole)], non_voting: &[NodeId]) -> Vec<NodeId> {
    replicas
        .iter()
        .filter(|(node, role)| *role == ReplicaRole::Learner || non_voting.contains(node))
        .map(|(node, _)| *node)
        .collect()
}

/// The span a count routed by `entry` carries when `spanned` ([`SharedRoutes::spanned_counts`]):
/// the range's keys as the routes have them; before, none (the range cannot tell routes older
/// than a split, as in the version before).
pub fn count_span(spanned: bool, entry: &RouteEntry) -> Option<(Vec<u8>, Vec<u8>)> {
    spanned.then(|| (entry.start.clone(), entry.end.clone()))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_meta::group0::ReplicaRole;
    use teseladb_types::NodeId;

    fn range(g: u64, start: &[u8], end: &[u8]) -> RangeDesc {
        RangeDesc {
            group: GroupId(g),
            start: start.to_vec(),
            end: end.to_vec(),
            core: 1,
            replicas: vec![(NodeId(1), ReplicaRole::Voter)],
            replica_epoch: 1,
            generation: 1,
            leader_hint: None,
            leader_term: 0,
            pending_split: None,
            settling: false,
            moved_ms: 0,
        }
    }

    #[test]
    fn reads_see_released_entries_only_once_a_published_catalog_has_some() {
        // MQLR row 14: the one flag every MQL read asks stays off without released entries.
        use teseladb_meta::archive::{ArchiveState, ManifestEntry};
        use teseladb_meta::catalog::Catalog;
        let routes = SharedRoutes::default();
        assert!(!routes.any_released());
        let mut catalog = Catalog::default();
        let mut state = ArchiveState::default();
        state
            .entries
            .insert(1, ManifestEntry { id: 1, released: false, ..ManifestEntry::default() });
        catalog.archive.insert(7, state.clone());
        routes.publish_catalog(Arc::new(catalog.clone()));
        assert!(!routes.any_released(), "entries not released yet");
        state
            .entries
            .insert(2, ManifestEntry { id: 2, released: true, ..ManifestEntry::default() });
        catalog.archive.insert(7, state);
        routes.publish_catalog(Arc::new(catalog.clone()));
        assert!(routes.any_released());
        assert!(routes.catalog().is_some_and(|c| c.archive[&7].has_released()));
        catalog.archive.clear();
        routes.publish_catalog(Arc::new(catalog));
        assert!(!routes.any_released(), "a catalog without them turns the flag off again");
    }

    /// FR-081: the replica of a non-voting node stays a learner of the range once its change settled and the
    /// descriptor names it as a voter.
    #[test]
    fn a_non_voting_node_s_replica_is_a_learner_before_and_after_its_change_settles() {
        let routes = SharedRoutes::default();
        let with = |role| RangeDesc {
            replicas: vec![(NodeId(1), ReplicaRole::Voter), (NodeId(4), role)],
            ..range(1, &[1], &[3])
        };
        routes.publish(&[with(ReplicaRole::Learner)]);
        assert_eq!(routes.learners(GroupId(1)), vec![NodeId(4)], "while its change settles");
        routes.publish(&[with(ReplicaRole::Voter)]);
        assert!(routes.learners(GroupId(1)).is_empty(), "a voting node's replica votes");
        assert_eq!(routes.lookup(&[1]).map(|e| e.voters), Some(vec![NodeId(1), NodeId(4)]));
        routes.publish_non_voting(vec![NodeId(4)]);
        assert_eq!(routes.learners(GroupId(1)), vec![NodeId(4)], "settled, on a non-voting node");
        assert!(routes.learners(GroupId(2)).is_empty(), "no such range");
        // Nor is it a voter of the table already published, or of one published later (FR-080).
        assert_eq!(routes.lookup(&[1]).map(|e| e.voters), Some(vec![NodeId(1)]));
        routes.publish(&[with(ReplicaRole::Voter)]);
        assert_eq!(routes.lookup(&[1]).map(|e| e.voters), Some(vec![NodeId(1)]));
    }

    #[test]
    fn a_worker_keeps_the_table_until_the_table_or_the_cores_change() {
        let hosting = Hosting::default();
        let routes = SharedRoutes::default().with_hosting(hosting.clone());
        let mut cache = RouteCache::default();
        assert_eq!(routes.route_of(&mut cache, &[1]), None);
        routes.publish(&[range(1, &[1], &[3])]);
        assert_eq!(routes.route_of(&mut cache, &[2]), Some((GroupId(1), 1)));
        // A split: the new table is read once it is published.
        routes.publish(&[range(1, &[1], &[2]), range(2, &[2], &[3])]);
        assert_eq!(routes.route_of(&mut cache, &[2]), Some((GroupId(2), 1)));
        // The range moves to core 3 of this node: the cores are read again.
        hosting.add(GroupId(2), 3);
        assert_eq!(routes.route_of(&mut cache, &[2]), Some((GroupId(2), 3)));
        assert_eq!(routes.route_of(&mut cache, &[1]), Some((GroupId(1), 1)));
        assert_eq!(routes.route_of(&mut cache, &[3]), None);
    }

    #[test]
    fn a_table_left_by_a_writer_that_panicked_is_still_read_and_replaced() {
        let routes = SharedRoutes::default();
        assert!(routes.lookup(&[1]).is_none());
        routes.publish(&[range(1, &[1], &[2])]);
        let held = routes.clone();
        let poisoned = std::thread::spawn(move || {
            held.table.update(|_| -> (bool, ()) { panic!("a writer dies holding the lock") });
        });
        assert!(poisoned.join().is_err());
        assert_eq!(routes.lookup(&[1, 5]).map(|e| e.group), Some(GroupId(1)));
        routes.publish(&[range(1, &[1], &[2]), range(2, &[2], &[4])]);
        assert_eq!(routes.entry(GroupId(2)).map(|e| e.start), Some(vec![2]));
        assert_eq!(routes.entries().len(), 2);
        assert!(routes.tags().is_empty());
        let tags = NodeTags::from([(NodeId(2), vec![("dc".to_owned(), "east".to_owned())])]);
        routes.publish_tags(tags.clone());
        assert_eq!(*routes.tags(), tags);
    }

    #[test]
    fn a_range_on_its_way_to_another_core_goes_to_the_core_that_holds_it() {
        let hosting = Hosting::default();
        let routes = SharedRoutes::default().with_hosting(hosting.clone());
        routes.publish(&[range(1, &[1], &[2])]);
        let core = |r: &SharedRoutes| r.lookup(&[1, 5]).map(|e| e.core);
        assert_eq!(core(&routes), Some(1), "the descriptor's core");
        hosting.add(GroupId(1), 1);
        hosting.add(GroupId(1), 3);
        assert_eq!(core(&routes), Some(1), "both hold it: the descriptor's core");
        hosting.remove(GroupId(1), 1);
        assert_eq!(core(&routes), Some(3));
        assert_eq!(routes.entry(GroupId(1)).map(|e| e.core), Some(3));
        assert_eq!(routes.entries()[0].core, 3);
    }

    /// 026 FR-035: the keys of a range count as held here once a core holds it with its data.
    #[test]
    fn keys_are_held_here_once_a_core_holds_their_range_with_its_data() {
        let me = NodeId(1);
        let hosting = Hosting::default();
        let routes = SharedRoutes::default().with_hosting(hosting.clone());
        routes.publish(&[range(1, &[1], &[3]), range(2, &[3], &[])]);
        assert!(!routes.holds_data_in(me, &[1], &[]), "no replica here");
        hosting.await_data(GroupId(2));
        hosting.add(GroupId(2), 0);
        assert!(!routes.holds_data_in(me, &[3], &[]), "its snapshot has not come");
        hosting.has_data(GroupId(2));
        assert!(routes.holds_data_in(me, &[3], &[]));
        assert!(routes.holds_data_in(me, &[2], &[4]), "an interval across both ranges");
        assert!(routes.holds_data_in(me, &[], &[]), "every key");
        assert!(!routes.holds_data_in(me, &[1], &[3]), "range 1 alone");
        assert!(!routes.holds_data_in(NodeId(2), &[3], &[]), "another node's replica");
    }

    /// 011 FR-013, 026 FR-035: a replica the range's descriptor no longer names (moved away, the node drained) holds
    /// no keys here, though a core of the node still holds the range in its log.
    #[test]
    fn a_replica_removed_from_its_range_holds_no_keys() {
        let me = NodeId(1);
        let hosting = Hosting::default();
        let routes = SharedRoutes::default().with_hosting(hosting.clone());
        routes.publish(&[range(1, &[1], &[])]);
        hosting.add(GroupId(1), 0);
        assert!(routes.holds_data_in(me, &[1], &[]));
        let moved =
            RangeDesc { replicas: vec![(NodeId(2), ReplicaRole::Voter)], ..range(1, &[1], &[]) };
        routes.publish(&[moved]);
        assert!(!routes.holds_data_in(me, &[1], &[]), "the range left this node");
        let learner =
            RangeDesc { replicas: vec![(me, ReplicaRole::Learner)], ..range(1, &[1], &[]) };
        routes.publish(&[learner]);
        assert!(routes.holds_data_in(me, &[1], &[]), "a learner with its data holds them");
    }
}
