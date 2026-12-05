//! Where a statement's tables are read: the ranges of each table with the node that reads each, the learners a
//! read may use, the statement's mark, and the fragment of a leaf stage over them ([`placement`]).

use teseladb_sql::vars::{VECTOR_READ_AT, VECTOR_READ_AT_INDEXED};
use teseladb_wire::commands::search_ops;

use super::*;

impl LearnerReads {
    /// The learner of range `e` (its learners `learners`) that `usable` lets run a leaf fragment of a statement its
    /// coordinator `me` runs; `None` when none is left.
    pub(super) fn node_for(
        &self,
        me: NodeId,
        (e, learners): (&RouteEntry, &[NodeId]),
        usable: impl Fn(NodeId) -> bool,
    ) -> Option<NodeId> {
        let own = self.tags.get(&me).map_or(&[][..], Vec::as_slice);
        let ask = replica::LearnerAsk {
            here: Coordinator { node: me, non_voting: self.non_voting.contains(&me), tags: own },
            pref: self.pref.as_ref(),
            linearizable: false,
            non_voting: self.non_voting.as_slice(),
            tags: &self.tags,
        };
        replica::learner_left(&ask, e, learners, usable)
    }
}

impl Placement {
    /// The ranges of `table`, as the statement names it, as the physical planner takes them.
    pub fn ranges(&self, table: &TableReference) -> Vec<RangeInfo> {
        let Some(place) = table_of(table, &self.database).and_then(|name| self.tables.get(&name))
        else {
            return Vec::new();
        };
        place
            .ranges
            .iter()
            .map(|range| RangeInfo { id: range.id, node: node_u32(range.node), rows: range.rows })
            .collect()
    }

    /// Whether the fragments over table `table` (by its name, as a leaf stage gives it: `database.collection`) read the
    /// files of the windows its collection released beside their ranges (025 FR-064), which `EXPLAIN` shows.
    #[must_use]
    pub fn archived(&self, table: &str) -> bool {
        self.tables.values().any(|place| place.archive && place.collection == table)
    }

    /// The one mark the statement reads every range at.
    #[must_use]
    pub fn mark(&self) -> Hlc {
        self.mark
    }

    /// A key of each range the statement reads, once per range: what an open cursor asks for the ranges' GC
    /// thresholds (FR-023).
    #[must_use]
    pub fn range_keys(&self) -> Vec<Vec<u8>> {
        let mut seen = BTreeSet::new();
        self.tables
            .values()
            .flat_map(|table| &table.ranges)
            .filter(|range| seen.insert(range.id))
            .map(|range| range.start.clone())
            .collect()
    }

    /// Whether `plan` reads a table with ranges.
    pub fn spreads(&self, plan: &PhysicalPlan) -> bool {
        matches!(&plan.op, OperatorSpec::Scan(scan) if !scan.ranges.is_empty())
            || plan.inputs.iter().any(|input| self.spreads(input))
    }

    /// Where `table`, as the statement names it, is, when fragments read its ranges.
    pub(super) fn place_of(&self, table: &TableReference) -> Option<&TablePlace> {
        table_of(table, &self.database)
            .and_then(|name| self.tables.get(&name))
            .filter(|place| !place.ranges.is_empty())
    }

    /// The cores of the nodes that hold the ranges of `scans`: a keyed stage runs where its rows already are. One
    /// core alone runs nothing spread: the coordinator keeps the stage.
    pub(super) fn partitions_of(&self, scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        let mut all = BTreeSet::new();
        for scan in scans {
            let Some(place) = self.place_of(&scan.table) else { return Vec::new() };
            all.extend(
                place.ranges.iter().map(|range| (node_u32(range.node), u32::from(range.core))),
            );
        }
        if all.len() < 2 {
            return Vec::new();
        }
        all.into_iter().collect()
    }

    /// Where `spec`'s table is and the fragment that reads each of its ranges when the coordinator's scan seam reads
    /// it through fragments; `None` when the coordinator reads it (no ranges, or a column whose type cannot travel).
    pub(super) fn seam_fragment(
        &self,
        spec: &ScanSpec,
        batch_rows: u32,
    ) -> Option<(&TablePlace, FragmentSpec)> {
        let place = self.place_of(&spec.table)?;
        let fragment =
            scan_fragment(spec, &place.collection, place.schema_version, batch_rows).ok()?;
        Some((place, fragment))
    }
}

/// The leaf of `place`'s ranges as `EXPLAIN` shows it: its fragments, numbered from `first`, run `operators` and
/// send through `exchange`.
pub(super) fn leaf_stage(
    place: &TablePlace,
    operators: Vec<OperatorSpec>,
    first: u32,
    exchange: u32,
) -> LeafStage {
    LeafStage {
        collection: place.collection.clone(),
        ranges: place
            .ranges
            .iter()
            .map(|range| RangeInfo { id: range.id, node: node_u32(range.node), rows: 0 })
            .collect(),
        operators,
        first_fragment: first,
        exchange,
        // As `Hub::open_leaves` lets them.
        statistics: place.statistics,
    }
}

pub(super) fn node_u32(node: NodeId) -> u32 {
    u32::try_from(node.0).unwrap_or(u32::MAX)
}

fn table_of(reference: &TableReference, database: &str) -> Option<TableName> {
    let parts: Vec<&str> = match reference.schema() {
        Some(schema) => vec![schema, reference.table()],
        None => vec![reference.table()],
    };
    TableName::resolve(&parts, database)
}

/// The ranges of the keys `[start, end)` as `backend`'s routing table cuts them, each on its leader, or, with a read
/// preference that reads replicas (T074b), on the replica the preference picks. A statement that came to a non-voting
/// node or whose preference names tags (`learners`, 025 FR-081) reads, before any of those, the learner replica of a
/// non-voting node of the tags where the range has one. `prefer` is [`replica::replica_preference`]'s. The ranges
/// without a leader hint that this node found it leads go to `led`, for the retries of their fragments.
fn ranges_of(
    backend: &ServerBackend,
    (me, learners, prefer): (NodeId, Option<&replica::LearnerAsk<'_>>, Option<&ReadPreference>),
    (start, end): (&[u8], &[u8]),
    led: &mut BTreeSet<GroupId>,
) -> Vec<RangePlace> {
    let mut out = Vec::new();
    let mut from = start.to_vec();
    let tags = prefer.map(|_| backend.node_tags());
    while from.as_slice() < end {
        let Some(entry) = backend.routes().lookup(&from) else { break };
        let stop = if entry.end.is_empty() || entry.end.as_slice() > end {
            end.to_vec()
        } else {
            entry.end.clone()
        };
        let leader = entry.leader_hint.or_else(|| entry.voters.first().copied()).unwrap_or(me);
        let learner = learners.and_then(|ask| {
            replica::learner_node(ask, &entry, &backend.routes().learners(entry.group))
        });
        let node = match (learner, prefer, &tags) {
            (Some(learner), _, _) => learner,
            (None, Some(pref), Some(tags)) => {
                // Without a leader hint the node asks itself whether it leads the range before it takes its own
                // replica as a follower.
                let entry =
                    replica::with_local_leader(&entry, me, || backend.leads_locally(&entry));
                if matches!(entry, std::borrow::Cow::Owned(_)) {
                    led.insert(entry.group);
                }
                let chosen = replica::replica_node(pref, &entry, me, tags);
                replica::note_placement(replica::placement_of(&entry, me, chosen));
                chosen.unwrap_or(leader)
            }
            _ => leader,
        };
        out.push(RangePlace {
            id: entry.group.0,
            node,
            core: entry.core,
            start: from.clone(),
            end: stop.clone(),
            rows: 0,
        });
        if stop.as_slice() <= from.as_slice() {
            break;
        }
        from = stop;
    }
    out
}

/// Whether a statement over `tables` tables asks each range for its rows: the physical planner chooses the side of a
/// join that builds with them (010 FR-029), as the original's join selection does with the statistics of its files.
/// A statement over one table has no join between different tables, and does not pay the requests.
pub(super) fn counts_rows(tables: usize) -> bool {
    tables > 1
}

/// The live documents of collection `coll` (tenant and number) in `range`, from the counts its leader keeps; 0, which
/// the planner reads as unknown, when the range cannot say them.
fn range_rows(backend: &mut ServerBackend, coll: (u32, u32), range: &RangePlace) -> u64 {
    // A collection spread over partitions (003 FR-012, D-186) keeps each partition's documents, and their counts,
    // under the partition's own number: the range is asked for the number its keys carry.
    let (tenant, first) = coll;
    let number = crate::sql_host::number_of_key(&range.start)
        .filter(|&n| {
            n != first
                && teseladb_wire::commands::Backend::partitions_at(backend, tenant, first)
                    .is_some_and(|p| p.contains(n))
        })
        .unwrap_or(first);
    match backend.doc_tally((tenant, number), (range.start.as_slice(), range.end.as_slice())) {
        Ok(Some((rows, _, _))) => rows,
        Ok(None) => 0,
        // Only the plan's estimate is lost: the statement reads the range all the same.
        Err(e) => {
            crate::log::defer_failure(
                crate::log::Level::Debug,
                "The documents of a range could not be counted for a SQL plan",
                &e.errmsg,
            );
            0
        }
    }
}

/// Where the tables of `job` are, read with `backend` (the command's), with the mark its reads are at.
///
/// # Errors
///
/// What a range's leader answered when a `linearizable` statement asked it for its mark (a leadership it could not
/// confirm within the statement's time).
pub fn placement(backend: &mut ServerBackend, job: &SqlJob) -> Result<Placement, CommandError> {
    let me = backend.node_id();
    // A statement that came to a non-voting node, or whose preference names tags, reads the learners of the
    // non-voting nodes of those tags (025 FR-081).
    let non_voting = backend.routes().non_voting();
    let all_tags = backend.node_tags();
    let pref = backend.read_preference().cloned();
    let own_tags = all_tags.get(&me).cloned().unwrap_or_default();
    let linearizable = matches!(job.concern, ReadConcern::Linearizable);
    let ask = replica::LearnerAsk {
        here: Coordinator { node: me, non_voting: non_voting.contains(&me), tags: &own_tags },
        pref: pref.as_ref(),
        linearizable,
        non_voting: non_voting.as_slice(),
        tags: &all_tags,
    };
    let learners = ask.applies().then_some(&ask);
    // Kept to place a leaf whose learner is lost during the statement on another learner (FR-055).
    let learner_reads = learners.map(|_| LearnerReads {
        pref: pref.clone(),
        non_voting: Arc::clone(&non_voting),
        tags: Arc::clone(&all_tags),
    });
    // `linearizable` reads the leaders whatever the preference (FR-081).
    let prefer = replica::replica_preference(pref.as_ref(), linearizable);
    let mut tables = BTreeMap::new();
    // The ranges without a leader hint this node found it leads, for the retries of their leaves on replicas.
    let mut led_here = BTreeSet::new();
    for table in &job.tables {
        // The measurements of a time series were read and unpacked by the command: no fragment reads its buckets.
        if matches!(table.data, TableData::Documents(_)) {
            continue;
        }
        let ns = Namespace { db: table.name.database.clone(), coll: table.name.collection.clone() };
        let Ok(Some(entry)) = backend.collection(&ns) else { continue };
        let (start, end) = teseladb_wire::commands::query::documents_of(&entry);
        let asked = (backend.read_mark().is_some(), job.concern, replica::reads_replicas(prefer));
        let statistics = statistics_allowed(asked, || {
            backend.counts_stand_for_documents(entry.id, (start.as_slice(), end.as_slice()))
        });
        let archive = backend.has_released(entry.id);
        let archive_statistics = archive
            && statistics_allowed(asked, || {
                backend.archive_statistics_stand(entry.id, (start.as_slice(), end.as_slice()))
            });
        let spans = teseladb_wire::commands::partition_spans(backend, &start, &end)
            .unwrap_or_else(|| vec![(start, end)]);
        let mut ranges: Vec<RangePlace> = spans
            .iter()
            .flat_map(|(start, end)| {
                ranges_of(backend, (me, learners, prefer), (start, end), &mut led_here)
            })
            .collect();
        if counts_rows(job.tables.len()) {
            for range in &mut ranges {
                range.rows = range_rows(backend, (entry.tenant, entry.id), range);
            }
        }
        let schema_version =
            table.schema.as_ref().map_or(0, |kept| i64::try_from(kept.version).unwrap_or(i64::MAX));
        let collection = table.name.namespace();
        tables.insert(
            table.name.clone(),
            TablePlace {
                collection,
                schema_version,
                ranges,
                statistics,
                archive,
                archive_statistics,
            },
        );
    }
    let nodes = tables.values().flat_map(|table| table.ranges.iter().map(|range| range.node));
    let replica =
        replica::replicas_read(nodes, non_voting.as_slice(), replica::reads_replicas(prefer));
    // Fragments on replicas or learners read no view of a leader: they read their rows.
    if replica.is_some() {
        for table in tables.values_mut() {
            table.statistics = false;
        }
    }
    let mark = match replica {
        // On replicas: the client's mark, or one the leaders closed (T074b, FR-081).
        Some(_) => {
            let command = backend.read_mark();
            let now = backend.cluster_mark();
            let mark = replica::replica_statement_mark(command, job.after_cluster_time, now);
            // A `snapshot` read answers the mark it read at as its cursor's `atClusterTime`.
            if let Some(given) = command.filter(|given| given.at != mark) {
                backend.set_read_mark(Some(teseladb_txn::causal::ReadMark { at: mark, ..given }));
            }
            mark
        }
        None => statement_mark(backend, job.concern, &tables)?,
    };
    // Under `vector_read_at = 'indexed'` the whole statement reads where its vector indexes already embedded, without
    // waiting for them (026 FR-043, D-221).
    let mark = indexed_mark(backend, job).map_or(mark, |indexed| indexed.min(mark));
    Ok(Placement {
        me,
        tables,
        database: job.database.clone(),
        user: job.user.as_ref().map(|user| (user.user.clone(), user.db.clone())),
        mark,
        replica,
        routes: backend.routes().clone(),
        prefer: pref.filter(|_| replica.is_some()).map(|p| (p, Arc::clone(&all_tags))),
        stage_chains: backend.routes().stage_chains(),
        learners: learner_reads,
        led_here: Arc::new(led_here),
    })
}

/// The mark a statement of a session that set `vector_read_at = 'indexed'` reads at (026 FR-043): the lowest mark up to
/// which this node's segments of the vector indexes of its tables applied every write, a coherent snapshot that the
/// search of each range finds embedded, with no wait. `None` under `latest`, for a statement without a session, or
/// when no table of the statement has a vector index this node built.
fn indexed_mark(backend: &mut ServerBackend, job: &SqlJob) -> Option<Hlc> {
    let lsid = job.session.as_ref()?;
    let read_at = teseladb_wire::commands::sql::session_var(lsid, VECTOR_READ_AT)?;
    if read_at != VECTOR_READ_AT_INDEXED {
        return None;
    }
    let shared = Arc::clone(&backend.handle().sessions);
    job.tables
        .iter()
        .flat_map(|table| {
            let ns =
                Namespace { db: table.name.database.clone(), coll: table.name.collection.clone() };
            let names: Vec<String> =
                table.vector_indexes.iter().map(|index| index.name.clone()).collect();
            names.into_iter().map(move |name| (ns.clone(), name))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .filter_map(|(ns, name)| search_ops::embedded_mark(backend, &shared, &ns, &name))
        .min()
}

/// The one mark every fragment of a statement reads its range at (FR-023, T075): the command's when its read concern
/// gives one (`afterClusterTime`, `atClusterTime`, `snapshot`). Else, under `local`, `majority` or `available`, when
/// this node leads every range the statement reads and their views can serve it, the lowest closed mark of those
/// views ([`mark::closed_statement_mark`]): every write answered in them and every commit of this session is at or
/// below it, and the fragments read their pieces from the views on their own threads. Else the node's clock now,
/// which has seen the cluster time the client sent and every commit of this node, as an aggregation over several
/// ranges would read. Under `linearizable`, the highest mark the leaders of its ranges give once each confirmed its
/// leadership as a `linearizable` read of the router does (ReadIndex, [`ServerBackend::linearizable_mark`]): every
/// write confirmed before the statement began is at or below it, even from a leader whose clock is ahead of this one.
fn statement_mark(
    backend: &mut ServerBackend,
    concern: ReadConcern,
    tables: &BTreeMap<TableName, TablePlace>,
) -> Result<Hlc, CommandError> {
    if let Some(mark) = backend.read_mark() {
        return Ok(mark.at);
    }
    if concern == ReadConcern::Linearizable {
        let mut seen = BTreeSet::new();
        let keys: Vec<Vec<u8>> = tables
            .values()
            .flat_map(|table| &table.ranges)
            .filter(|range| seen.insert(range.id))
            .map(|range| range.start.clone())
            .collect();
        return backend.linearizable_mark(&keys);
    }
    let now = backend.cluster_mark();
    if !matches!(concern, ReadConcern::Local | ReadConcern::Majority | ReadConcern::Available) {
        return Ok(now);
    }
    let me = backend.node_id();
    let ranges: Option<Vec<(GroupId, usize)>> = tables
        .values()
        .flat_map(|table| &table.ranges)
        .map(|range| (range.node == me).then_some((GroupId(range.id), usize::from(range.core))))
        .collect();
    let views = ranges.and_then(|ranges| backend.statement_view_marks(&ranges));
    let committed = backend.last_commit().unwrap_or(Hlc { physical: 0, logical: 0 });
    let chosen = mark::closed_statement_mark(now, committed, views);
    if chosen != now {
        mark::count_closed_mark();
    }
    Ok(chosen)
}
