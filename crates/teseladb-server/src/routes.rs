//! The node's routing table for the client connections (007 FR-003): core 0 writes it from its
//! copy of Group 0 whenever the ranges change, and a connection reads it to send each request to
//! the core of the range that holds its key. That core's router finds the range's leader. Core 0
//! also publishes every node's tags, by which a session says which replica it reads.
//!
//! Each shard reads its own copy of what core 0 published, without a lock, and takes the new one
//! once core 0 publishes again (023 FR-020, [`Published`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use teseladb_meta::group0::{RangeDesc, ReplicaRole};
use teseladb_router::table::{RouteEntry, RouteTable};
use teseladb_types::{GroupId, NodeId};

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
    /// The nodes of the cluster that are not removed.
    nodes: Arc<std::sync::atomic::AtomicUsize>,
    /// Its version grows after every new table: a worker keeps the table it read until it moves.
    table: Published<RouteTable>,
    tags: Published<NodeTags>,
    /// The nodes Group 0 holds as non-voting and not removed (025 FR-080).
    non_voting: Published<Vec<NodeId>>,
    /// The replicas of each range with their roles in Group 0's descriptor, from which [`SharedRoutes::learners`]
    /// takes the learners: the leaf fragments of a statement read those of the non-voting nodes (025 FR-081).
    learners: Published<BTreeMap<GroupId, Vec<(NodeId, ReplicaRole)>>>,
    /// Which cores of the node hold each range: a range on its way to another core is sent to
    /// the core that holds it (007 FR-011).
    hosting: Hosting,
    /// This node's copy of the cluster settings, published the same way (H-017).
    settings: Published<Option<Arc<Settings>>>,
    /// The rings the keys of the embedding providers are sealed with (026 FR-063).
    provider_keys: Arc<std::sync::OnceLock<Arc<crate::embed_providers::ProviderRings>>>,
}

/// The cluster settings by key, as Group 0 has them.
pub type Settings = BTreeMap<Vec<u8>, Vec<u8>>;

/// Publishes `v` in place of what `p` holds; the shards take it at their next read (023 FR-020).
fn replace<T>(p: &Published<T>, v: Arc<T>) {
    p.publish(v);
}

/// This thread's copy of what `p` holds, read without a lock.
fn read<T: Clone + 'static>(p: &Published<T>) -> Arc<T> {
    p.get()
}

impl SharedRoutes {
    /// Records how many nodes of the cluster are not removed.
    pub fn publish_nodes(&self, n: usize) {
        self.nodes.store(n, std::sync::atomic::Ordering::Release);
    }

    /// Whether the cluster has no other node. One that did not read its copy of Group 0 yet does not know, and says no.
    pub fn is_alone(&self) -> bool {
        self.nodes.load(std::sync::atomic::Ordering::Acquire) == 1
    }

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

    /// Sets the rings of the providers' keys; the first ones stay.
    pub fn set_provider_keys(&self, rings: Arc<crate::embed_providers::ProviderRings>) {
        let _ = self.provider_keys.set(rings);
    }

    /// The rings of the providers' keys, when the node has a master key or a PKI.
    pub fn provider_keys(&self) -> Option<Arc<crate::embed_providers::ProviderRings>> {
        self.provider_keys.get().cloned()
    }

    /// Replaces the published cluster settings with `settings`.
    pub fn publish_settings(&self, settings: Arc<Settings>) {
        replace(&self.settings, Arc::new(Some(settings)));
    }

    /// The cluster settings core 0 published last; `None` before the cluster exists.
    pub fn settings(&self) -> Option<Arc<Settings>> {
        (*read(&self.settings)).clone()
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

    /// Whether node `me` (this node) has a replica of range `g` with its data, which goes on applying its log.
    pub fn follows(&self, me: NodeId, g: GroupId) -> bool {
        let replicas = read(&self.learners);
        let named = replicas.get(&g).is_some_and(|r| r.iter().any(|(n, _)| *n == me));
        named && self.hosting.holds_data(g)
    }

    /// Where the replicas of this node count what they write of the tables of SQL (032 FR-014).
    pub fn written(&self) -> &teseladb_range::written::Written {
        self.hosting.written()
    }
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
}
