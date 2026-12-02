//! The versions each node runs (007 FR-027): at start, a node records in Group 0 the lowest and
//! highest protocol versions it speaks, its format version and the latest feature compatibility version it runs, as a
//! setting of its own; while some node that is not removed runs less than this binary's latest,
//! `setFeatureCompatibilityVersion` cannot go past it, so new features turn on once every node
//! has them.

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_meta::command::NodeState;
use teseladb_meta::group0::Group0Sm;
use teseladb_wire::commands::fcv::VERSIONS;

use teseladb_meta::node_versions::FORMAT;
pub use teseladb_meta::node_versions::{PREFIX, key};

const PROTOCOL: &str = "protocol";
const PROTOCOL_MIN: &str = "protocolMin";
const FCV: &str = "fcv";
/// The format of the range commands a node reads (007 FR-039).
const RANGE: &str = "range";
/// The document key layouts a node reads: 1 adds the `_id` order of new collections (D-153).
const KEYS: &str = "keys";
/// The layout version that brings the `_id` order of new collections.
const KEYS_ORDERED: u8 = 1;
/// The layout version that brings new collections spread over partitions (D-186).
const KEYS_PARTITIONS: u8 = 2;
/// The pieces of the column blocks a node reads (025 FR-056, FR-058), as [`Pieces::bits`]; a node
/// that recorded its versions before it recorded them reads none.
const COLUMNS: &str = "columns";

use teseladb_keys::columns::Pieces;

/// What this binary runs: the peer protocol, Group 0's snapshot format and the latest feature
/// compatibility version.
pub fn ours() -> Vec<u8> {
    ours_with(ArchiveFlags::default())
}

/// What a node's versions record says of its archive (025 FR-060, FR-066).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArchiveFlags {
    /// It has `--archive-url`.
    pub url: bool,
    /// It encrypts at rest.
    pub encrypts: bool,
    /// It runs with the cluster's PKI (not `--insecure`).
    pub pki: bool,
}

/// [`ours`], saying whether the node has `--archive-url` (025 FR-060): a rule of the cold tier
/// waits until every node says so.
pub fn ours_with(archive: ArchiveFlags) -> Vec<u8> {
    ours_holding(archive, false)
}

/// The field of a node's record set while some core of the node holds data files with column
/// pieces or still writes them (025 FR-056): the version before the pieces does not read such a
/// file, so leaving the latest feature compatibility version waits until no node sets it.
const PIECE_FILES: &str = "pieceFiles";

/// [`ours_with`], saying whether the node holds or writes column pieces (`piece_files`): the
/// field goes only when it does, so a node without them records what it recorded before.
pub fn ours_holding(archive: ArchiveFlags, piece_files: bool) -> Vec<u8> {
    let d = versions_doc(archive);
    let d = if piece_files { d.with(PIECE_FILES, true) } else { d };
    d.to_bytes().unwrap_or_default()
}

/// The nodes that are not removed and recorded that they hold or write column pieces.
pub fn piece_holders(sm: &Group0Sm) -> usize {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .filter(|v| {
            RawDoc::from_bytes(v)
                .ok()
                .and_then(|d| d.get(PIECE_FILES))
                .is_some_and(|f| matches!(f, teseladb_bson::RawValue::Boolean(true)))
        })
        .count()
}

/// Whether the cluster's feature compatibility version is below this binary's latest (025
/// FR-056): set by `setFeatureCompatibilityVersion` on its way to the version before.
fn fcv_lowered(sm: &Group0Sm) -> bool {
    let key =
        [crate::backend::PARAMETER_PREFIX, teseladb_wire::commands::fcv::FCV.as_bytes()].concat();
    let Some(value) = sm.settings.get(&key) else { return false };
    let mut all = std::collections::BTreeMap::new();
    all.insert(teseladb_wire::commands::fcv::FCV.to_owned(), value.clone());
    teseladb_wire::commands::fcv::version_of(&all) != VERSIONS[0]
}

fn versions_doc(archive: ArchiveFlags) -> Document {
    Document::new()
        .with(PROTOCOL, i64::from(teseladb_io::peer::PROTOCOL_VERSION))
        .with(PROTOCOL_MIN, i64::from(teseladb_io::peer::PROTOCOL_MIN))
        .with(FORMAT, i64::from(teseladb_meta::group0::SNAPSHOT_VERSION))
        .with(FCV, VERSIONS[0])
        .with(RANGE, i64::from(teseladb_range::command::FORMAT))
        .with(KEYS, i64::from(KEYS_PARTITIONS))
        .with(COLUMNS, i64::from(Pieces::READ.bits()))
        .with(teseladb_meta::node_versions::ARCHIVE, archive.url)
        .with(teseladb_meta::node_versions::ENCRYPTS, archive.encrypts)
        .with(teseladb_meta::node_versions::PKI, archive.pki)
}

/// The latest feature compatibility version a node's setting `value` says it runs.
fn fcv_of(value: &[u8]) -> Option<String> {
    let d = Document::from(RawDoc::from_bytes(value).ok()?);
    match d.get(FCV) {
        Some(Value::String(v)) => Some(v.clone()),
        _ => None,
    }
}

/// The version a node's setting `value` records under `field`: 0 for a node that recorded its
/// versions before it recorded that one.
fn version_of(value: &[u8], field: &str) -> u8 {
    match RawDoc::from_bytes(value).ok().and_then(|d| d.get(field)) {
        Some(teseladb_bson::RawValue::Int64(v)) => u8::try_from(v).unwrap_or(0),
        Some(teseladb_bson::RawValue::Int32(v)) => u8::try_from(v).unwrap_or(0),
        _ => 0,
    }
}

/// Whether every node that is not removed reads the writes that carry their change of each
/// collection's documents (007 FR-039). A node that recorded nothing yet runs this binary.
pub fn counted_writes(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, RANGE) >= teseladb_range::command::FORMAT_COUNTED)
}

/// Whether every node that is not removed reads the writes whose idempotence records keep the
/// greatest data key they wrote (007 FR-022). A node that recorded nothing yet runs this binary.
pub fn reaching_records(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, RANGE) >= teseladb_range::command::FORMAT_REACHING)
}

/// Whether every node that is not removed reads the writes that number their new documents
/// (009 FR-023). A node that recorded nothing yet runs this binary.
pub fn local_ids(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, RANGE) >= teseladb_range::command::FORMAT_LOCAL_IDS)
}

/// Whether every node that is not removed reads the commits of transactions that carry their
/// change of each collection's documents (007 FR-039). A node that recorded nothing yet runs this
/// binary.
pub fn counted_resolutions(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, RANGE) >= teseladb_range::command::FORMAT_RESOLVE_COUNTED)
}

/// Whether every node that is not removed reads the changes of documents that carry their bytes
/// of BSON and of keys (007 FR-039, `collStats`). A node that recorded nothing yet runs this
/// binary.
pub fn sized_counts(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, RANGE) >= teseladb_range::command::FORMAT_SIZED)
}

/// Whether every node that is not removed reads the range snapshots that carry their exact counts
/// with the intents not resolved yet (007 FR-039): a node of an earlier binary refuses a snapshot
/// with bytes past what it knows. A node that recorded nothing yet runs this binary. The cold
/// tier's section that comes before the counts needs format 6 ([`newer_range_state`]); the counts
/// need 7, which implies it.
pub fn snapshot_counts(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, RANGE) >= teseladb_range::command::FORMAT_SNAPSHOT_COUNTS)
}

/// Whether every node that is not removed reads the requests for a range snapshot's data that ask
/// for the last entry the data holds, and states it in the data it serves (007 FR-039): a node of
/// an earlier binary refuses such a request, and a replica of 0.2.2 a bundle whose last file
/// states it. A node that recorded nothing yet runs this binary.
pub fn stated_index(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, RANGE) >= teseladb_range::command::FORMAT_STATED_INDEX)
}

/// Whether a range's leader may ask for a split that names the core its new half is born on
/// (`SplitRangeTo`, 007 FR-040): every node that is not removed reads Group 0's format 28,
/// which brought the entry (FR-027; a node of the version before stops applying Group 0 at an
/// entry it does not decode), and Group 0 still holds the descriptors (a Meta2 range takes plain
/// splits only). Until then the leader cuts and then moves the half, as before. A node that
/// recorded nothing yet runs this binary.
pub fn split_cores(sm: &Group0Sm) -> bool {
    let to = teseladb_meta::command::Group0Command::SplitRangeTo {
        group: teseladb_types::GroupId(0),
        at: Vec::new(),
        core: 0,
    };
    sm.meta1.is_none() && teseladb_meta::node_versions::all_read_entry(sm, &to)
}

/// The pieces of the column blocks whose measure let them in (025 FR-059): a node writes no other,
/// whatever its cluster reads. None until the measurement campaign lets one in, which changes this
/// set; a measurement run pins its own pieces with [`teseladb_lsm::COLUMN_PIECES_ENV`].
pub const MEASURED_PIECES: Pieces = Pieces::NONE;

/// The pieces of the column blocks every node that is not removed reads (025 FR-056). A node
/// that recorded nothing yet runs this binary; a node that recorded its versions without the
/// pieces reads none, and a piece a node records that this binary does not know is left out.
pub fn column_pieces_read(sm: &Group0Sm) -> Pieces {
    pieces_read_by(sm.nodes.values().map(|n| (n.id, n.state)), &sm.settings)
}

/// [`column_pieces_read`] of the nodes `nodes`, with their states, and Group 0's `settings`.
pub fn pieces_read_by(
    nodes: impl IntoIterator<Item = (teseladb_types::NodeId, NodeState)>,
    settings: &std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
) -> Pieces {
    nodes
        .into_iter()
        .filter(|(_, state)| *state != NodeState::Removed)
        .filter_map(|(id, _)| settings.get(&key(id)))
        .map(|v| Pieces::from_bits(version_of(v, COLUMNS) & Pieces::READ.bits()))
        .fold(Pieces::READ, |all, one| all.intersect(one.unwrap_or(Pieces::NONE)))
}

/// The column pieces the data files of a backup taken now may carry (025 FR-056, FR-058): a
/// backup links the ranges' files whole, so a file with pieces goes as it is. None while no node
/// records [`PIECE_FILES`] in Group 0's `settings`; otherwise this binary's pieces, which hold
/// every piece the cluster wrote, since a piece is written only once every node reads it and this
/// node is one of them. A removed node's record only makes the answer wider, never narrower.
pub fn backup_pieces(settings: &std::collections::BTreeMap<Vec<u8>, Vec<u8>>) -> Pieces {
    let holds = settings.range(PREFIX.to_vec()..).take_while(|(k, _)| k.starts_with(PREFIX)).any(
        |(_, v)| {
            RawDoc::from_bytes(v)
                .ok()
                .and_then(|d| d.get(PIECE_FILES))
                .is_some_and(|f| matches!(f, teseladb_bson::RawValue::Boolean(true)))
        },
    );
    if holds { Pieces::READ } else { Pieces::NONE }
}

/// The pieces a node's flushes and compactions write: those every node reads (FR-056,
/// [`column_pieces_read`]) whose measure let them in (FR-059, `measured`).
/// On the way to the version before (FR-056) none: no node writes a piece any more, and each
/// core's compactions write again, without them, the files that hold some.
pub fn column_pieces_with(sm: &Group0Sm, measured: Pieces) -> Pieces {
    if fcv_lowered(sm) {
        return Pieces::NONE;
    }
    column_pieces_read(sm).intersect(measured)
}

/// [`column_pieces_with`] the pieces measured so far, [`MEASURED_PIECES`].
pub fn column_pieces(sm: &Group0Sm) -> Pieces {
    column_pieces_with(sm, MEASURED_PIECES)
}

/// Whether every node that is not removed keeps the documents of a new collection in `_id`
/// order (D-153): a node of the version before would key them by the hash bucket of their `_id`.
/// A node that recorded nothing yet runs this binary.
pub fn ordered_ids(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, KEYS) >= KEYS_ORDERED)
}

/// Whether every node that is not removed reads collections spread over partitions (D-186). A
/// node that recorded nothing yet runs this binary.
pub fn partitions(sm: &Group0Sm) -> bool {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .all(|v| version_of(v, KEYS) >= KEYS_PARTITIONS)
}

/// The highest format of range commands every node that is not removed reads (007 FR-039): a node
/// that recorded its versions without one reads only the first format, and a node that recorded
/// nothing yet runs this binary.
pub fn range_format(sm: &Group0Sm) -> u8 {
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)))
        .map(|v| version_of(v, RANGE))
        .min()
        .unwrap_or(teseladb_range::command::FORMAT)
}

/// Whether every node that is not removed reads the ranges' newer state (025 FR-056): the
/// sections of the counts and the cold tier in a range snapshot, and the intents in a range's
/// local key of counts. They came with the range format of the cold tier's commands; a node of
/// 0.2.2 records format 5 and refuses them as corrupt.
pub fn newer_range_state(sm: &Group0Sm) -> bool {
    range_format(sm) >= teseladb_range::command::FORMAT_ARCHIVE
}

/// Whether every node that is not removed reads the range command `cmd` (025 FR-056): a leader
/// proposes `Freeze`, `Release`, or a merge that carries the cut, only once this is true, since a
/// node of the version before stops applying its range at a command it does not decode.
pub fn reads_range_command(sm: &Group0Sm, cmd: &teseladb_range::command::Command) -> bool {
    cmd.format() <= range_format(sm)
}

/// Whether every node that is not removed speaks the protocol of the SQL frames (025 FR-056,
/// SC-017): until then the `sql` command answers `CommandNotSupported` and no node is sent a
/// fragment. A draining node still counts: it may still own ranges a fragment reads.
pub fn sql_frames(sm: &Group0Sm) -> bool {
    protocols_at_least(sm, teseladb_io::peer::SQL_FRAMES_VERSION)
}

/// Whether every node that is not removed reads keyed stages fed by other stages, with chains, or sending to another
/// stage (025 FR-043, protocol 9): until then a coordinator cuts only stages over leaves that send to it, which a node
/// of the build before reads.
pub fn stage_chains(sm: &Group0Sm) -> bool {
    protocols_at_least(sm, teseladb_io::peer::STAGE_CHAINS_VERSION)
}

/// Whether every node that is not removed recorded a protocol of at least `least`. A node that recorded nothing yet
/// does not pass: what it speaks is not known (a node of an older build may have joined), and a gate of the SQL
/// frames opens only once every node said it reads them. A node records its versions on its first ticks with Group 0,
/// so the gate stays shut only for that moment after a node starts or joins.
/// The rule itself is `teseladb_sqlexec::gates::every_node_at_least`, which the simulator's `sql-exchange` workload runs
/// too.
fn protocols_at_least(sm: &Group0Sm, least: u16) -> bool {
    let recorded = sm.nodes.values().filter(|n| n.state != NodeState::Removed).map(|n| {
        sm.settings.get(&key(n.id)).map(|v| {
            match RawDoc::from_bytes(v).ok().and_then(|d| d.get(PROTOCOL)) {
                Some(teseladb_bson::RawValue::Int64(p)) => u16::try_from(p).unwrap_or(0),
                Some(teseladb_bson::RawValue::Int32(p)) => u16::try_from(p).unwrap_or(0),
                _ => 0,
            }
        })
    });
    teseladb_sqlexec::gates::every_node_at_least(recorded, least)
}

/// The highest feature compatibility version every node that is not removed runs, if one runs
/// less than this binary's latest. A node that recorded nothing yet runs this binary.
pub fn fcv_limit(sm: &Group0Sm) -> Option<String> {
    let rank = |v: &str| VERSIONS.iter().position(|x| *x == v);
    sm.nodes
        .values()
        .filter(|n| n.state != NodeState::Removed)
        .filter_map(|n| sm.settings.get(&key(n.id)).and_then(|v| fcv_of(v)))
        .filter(|v| rank(v).is_some_and(|r| r > 0))
        .max_by_key(|v| rank(v))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_meta::command::NodeAddrs;
    use teseladb_meta::group0::NodeInfo;
    use teseladb_types::NodeId;

    fn with_nodes(states: &[(u64, NodeState, Option<&str>)]) -> Group0Sm {
        let mut sm = Group0Sm::default();
        for (id, state, fcv) in states {
            let id = NodeId(*id);
            let info = NodeInfo {
                id,
                addrs: NodeAddrs::default(),
                state: *state,
                joined_index: 1,
                cert_fingerprint: [0; 32],
                boot_epoch: 1,
                tags: Vec::new(),
            };
            sm.nodes.insert(id, info);
            if let Some(v) = fcv {
                let value = Document::new().with(FCV, *v).to_bytes().unwrap();
                sm.settings.insert(key(id), value);
            }
        }
        sm
    }

    #[test]
    fn the_limit_is_the_lowest_version_of_the_nodes_that_are_not_removed() {
        use NodeState::{Active, Draining, Removed};
        assert_eq!(fcv_limit(&with_nodes(&[(1, Active, Some("9.0")), (2, Active, None)])), None);
        let sm = with_nodes(&[(1, Active, Some("9.0")), (2, Draining, Some("8.0"))]);
        assert_eq!(fcv_limit(&sm), Some("8.0".to_owned()));
        let sm = with_nodes(&[(1, Active, Some("8.3")), (2, Active, Some("8.0"))]);
        assert_eq!(fcv_limit(&sm), Some("8.0".to_owned()));
        let sm = with_nodes(&[(1, Active, Some("9.0")), (2, Removed, Some("8.0"))]);
        assert_eq!(fcv_limit(&sm), None, "a removed node does not count");
    }

    /// 025 FR-043: a coordinator chains keyed stages only once every node that is not removed
    /// speaks the protocol whose nodes read them.
    #[test]
    fn keyed_stages_chain_only_once_every_node_speaks_the_protocol_that_reads_them() {
        use NodeState::{Active, Removed};
        let protocol =
            |p: u16| Document::new().with(PROTOCOL, Value::Int64(i64::from(p))).to_bytes().unwrap();
        let chains = teseladb_io::peer::STAGE_CHAINS_VERSION;
        let before = teseladb_io::peer::SQL_FRAMES_VERSION;
        assert!(chains > before);
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None), (3, Removed, None)]);
        sm.settings.insert(key(NodeId(1)), protocol(chains));
        sm.settings.insert(key(NodeId(2)), protocol(before));
        sm.settings.insert(key(NodeId(3)), protocol(before));
        assert!(sql_frames(&sm));
        assert!(!stage_chains(&sm), "node 2 runs the build before");
        sm.settings.insert(key(NodeId(2)), ours());
        assert!(stage_chains(&sm), "a removed node does not count");
    }

    /// Lane R56: a node that recorded no versions yet may run a build that does not read chained stages (or the SQL
    /// frames at all); the gates stay shut until it records them, even when every other node reads them.
    #[test]
    fn a_node_that_recorded_no_protocol_yet_keeps_the_sql_gates_shut() {
        use NodeState::{Active, Removed};
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None), (3, Removed, None)]);
        sm.settings.insert(key(NodeId(1)), ours());
        assert!(!sql_frames(&sm), "node 2 recorded nothing");
        assert!(!stage_chains(&sm), "node 2 recorded nothing");
        sm.settings.insert(key(NodeId(2)), ours());
        assert!(sql_frames(&sm), "a removed node without a record does not count");
        assert!(stage_chains(&sm), "a removed node without a record does not count");
        // A record without a protocol (a build before the protocol was recorded) does not pass either.
        sm.settings.insert(key(NodeId(2)), Document::new().with(FCV, "9.0").to_bytes().unwrap());
        assert!(!sql_frames(&sm));
        assert!(!stage_chains(&sm));
    }

    #[test]
    fn this_binary_records_its_own_versions() {
        assert_eq!(fcv_of(&ours()), Some(VERSIONS[0].to_owned()));
        // The range of protocol versions it speaks, from the lowest to the highest.
        let d = Document::from(RawDoc::from_bytes(&ours()).unwrap());
        let range = (d.get(PROTOCOL_MIN).cloned(), d.get(PROTOCOL).cloned());
        let (min, max) = (teseladb_io::peer::PROTOCOL_MIN, teseladb_io::peer::PROTOCOL_VERSION);
        assert_eq!(range, (Some(Value::Int64(i64::from(min))), Some(Value::Int64(i64::from(max)))));
        assert_eq!(fcv_of(b"x"), None);
        assert_eq!(key(NodeId(12)), b"nodeVersions.12".to_vec());
    }

    /// Decision of 30-11-2026: each node records whether it encrypts at rest and has the PKI, and
    /// the cluster refuses an archive rule when some node encrypts and some node has no PKI.
    #[test]
    fn a_node_records_its_encryption_and_pki_for_the_archive_check() {
        use NodeState::Active;
        let flags = |encrypts, pki| ArchiveFlags { url: true, encrypts, pki };
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None)]);
        sm.settings.insert(key(NodeId(1)), ours_with(flags(false, false)));
        sm.settings.insert(key(NodeId(2)), ours_with(flags(false, false)));
        assert!(!teseladb_meta::node_versions::archive_keys_unshared(&sm));
        sm.settings.insert(key(NodeId(2)), ours_with(flags(true, false)));
        assert!(teseladb_meta::node_versions::archive_keys_unshared(&sm));
        sm.settings.insert(key(NodeId(1)), ours_with(flags(false, true)));
        sm.settings.insert(key(NodeId(2)), ours_with(flags(true, true)));
        assert!(!teseladb_meta::node_versions::archive_keys_unshared(&sm));
        assert!(teseladb_meta::node_versions::all_archive(&sm));
    }

    /// 025 FR-056: on the way to the version before, no node writes a column piece, and the way
    /// down waits for the nodes that record they still hold or write some.
    #[test]
    fn below_the_latest_feature_version_no_piece_is_written_and_the_holders_are_counted() {
        use NodeState::{Active, Removed};
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None), (3, Removed, None)]);
        sm.settings.insert(key(NodeId(1)), ours_holding(ArchiveFlags::default(), true));
        sm.settings.insert(key(NodeId(2)), ours());
        sm.settings.insert(key(NodeId(3)), ours_holding(ArchiveFlags::default(), true));
        // Every piece measured in, as a campaign would let them.
        let pieces = |sm: &Group0Sm| column_pieces_with(sm, Pieces::READ);
        assert_eq!(pieces(&sm), Pieces::READ);
        assert_eq!(piece_holders(&sm), 1, "a removed node does not count");
        let fcv = [crate::backend::PARAMETER_PREFIX, teseladb_wire::commands::fcv::FCV.as_bytes()]
            .concat();
        let at = |v: &str| Document::new().with("version", v).to_bytes().unwrap();
        sm.settings.insert(fcv.clone(), at("8.3"));
        assert_eq!(pieces(&sm), Pieces::NONE);
        sm.settings.insert(fcv, at("9.0"));
        assert_eq!(pieces(&sm), Pieces::READ, "back at the latest version");
        // A node without pieces records what it recorded before the field existed.
        assert_eq!(ours_holding(ArchiveFlags::default(), false), ours());
        sm.settings.insert(key(NodeId(1)), ours());
        assert_eq!(piece_holders(&sm), 0);
    }

    #[test]
    fn column_pieces_are_written_only_once_every_node_that_is_not_removed_reads_them() {
        use NodeState::{Active, Removed};
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None)]);
        let read = column_pieces_read;
        assert_eq!(read(&sm), Pieces::READ, "nodes that recorded nothing run this binary");
        sm.settings.insert(key(NodeId(1)), ours());
        sm.settings.insert(key(NodeId(2)), ours());
        assert_eq!(read(&sm), Pieces::READ);
        assert!(read(&sm).bounds);
        // A node of the version before the pieces: none is written.
        let before = Document::new().with(FCV, "9.0").to_bytes().unwrap();
        sm.settings.insert(key(NodeId(2)), before.clone());
        assert_eq!(read(&sm), Pieces::NONE);
        // A node that reads FR-058's pieces and not the bounds: those, without the bounds.
        let no_bounds =
            Document::new().with(FCV, "9.0").with(COLUMNS, i64::from(Pieces::ALL.bits()));
        sm.settings.insert(key(NodeId(2)), no_bounds.to_bytes().unwrap());
        assert_eq!(read(&sm), Pieces::ALL);
        assert!(!read(&sm).bounds);
        // A piece this binary does not know is left out.
        let later = Document::new().with(FCV, "9.0").with(COLUMNS, 0xFF_i64);
        sm.settings.insert(key(NodeId(2)), later.to_bytes().unwrap());
        assert_eq!(read(&sm), Pieces::READ);
        // A removed node does not count.
        let mut sm = with_nodes(&[(1, Active, None), (2, Removed, None)]);
        sm.settings.insert(key(NodeId(1)), ours());
        sm.settings.insert(key(NodeId(2)), before);
        assert_eq!(read(&sm), Pieces::READ);
    }

    #[test]
    fn a_backup_says_which_column_pieces_its_files_may_carry_and_a_restore_checks_them() {
        use NodeState::{Active, Removed};
        let mut source = with_nodes(&[(1, Active, None), (2, Active, None)]);
        source.settings.insert(key(NodeId(1)), ours());
        source.settings.insert(key(NodeId(2)), ours());
        assert_eq!(backup_pieces(&source.settings), Pieces::NONE, "no node holds pieces");
        source.settings.insert(key(NodeId(2)), ours_holding(ArchiveFlags::default(), true));
        let carried = backup_pieces(&source.settings);
        assert_eq!(carried, Pieces::READ);

        // A target where a node of the version before the pieces is active does not read them.
        let mut target = with_nodes(&[(1, Active, None), (2, Active, None)]);
        target.settings.insert(key(NodeId(1)), ours());
        let before = Document::new().with(FCV, "9.0").to_bytes().unwrap();
        target.settings.insert(key(NodeId(2)), before);
        let nodes =
            |sm: &Group0Sm| -> Vec<_> { sm.nodes.values().map(|n| (n.id, n.state)).collect() };
        let read = pieces_read_by(nodes(&target), &target.settings);
        assert_ne!(read.intersect(carried), carried);
        assert_eq!(read, column_pieces_read(&target));
        // Once that node is removed, every node left reads them.
        target.nodes.get_mut(&NodeId(2)).unwrap().state = Removed;
        let read = pieces_read_by(nodes(&target), &target.settings);
        assert_eq!(read.intersect(carried), carried);
    }

    #[test]
    fn a_piece_every_node_reads_is_written_only_once_its_measure_let_it_in() {
        use NodeState::Active;
        // FR-059: none has been let in yet, so a cluster that reads them all writes none.
        assert_eq!(MEASURED_PIECES, Pieces::NONE);
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None)]);
        sm.settings.insert(key(NodeId(1)), ours());
        sm.settings.insert(key(NodeId(2)), ours());
        assert_eq!(column_pieces(&sm), Pieces::NONE);
        // A piece the campaign let in is written once every node reads it, and not before.
        let bounds = Pieces { bounds: true, ..Pieces::NONE };
        assert_eq!(column_pieces_with(&sm, bounds), bounds);
        assert_eq!(column_pieces_with(&sm, Pieces::READ), Pieces::READ);
        let no_bounds =
            Document::new().with(FCV, "9.0").with(COLUMNS, i64::from(Pieces::ALL.bits()));
        sm.settings.insert(key(NodeId(2)), no_bounds.to_bytes().unwrap());
        assert_eq!(column_pieces_with(&sm, bounds), Pieces::NONE);
        assert_eq!(column_pieces_with(&sm, Pieces::READ), Pieces::ALL);
    }

    #[test]
    fn snapshots_carry_the_counts_only_once_every_node_reads_them() {
        use NodeState::{Active, Removed};
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None)]);
        assert!(snapshot_counts(&sm), "nodes that recorded nothing run this binary");
        sm.settings.insert(key(NodeId(1)), ours());
        sm.settings.insert(key(NodeId(2)), ours());
        assert!(snapshot_counts(&sm));
        // A node of the format before (the cold tier's): it refuses a snapshot with the section.
        let format_6 = Document::new()
            .with(FCV, "9.0")
            .with(RANGE, i64::from(teseladb_range::command::FORMAT_ARCHIVE))
            .to_bytes()
            .unwrap();
        sm.settings.insert(key(NodeId(2)), format_6.clone());
        assert!(!snapshot_counts(&sm));
        assert!(sized_counts(&sm), "it reads everything else");
        let mut sm = with_nodes(&[(1, Active, None), (2, Removed, None)]);
        sm.settings.insert(key(NodeId(1)), ours());
        sm.settings.insert(key(NodeId(2)), format_6);
        assert!(snapshot_counts(&sm), "a removed node does not count");
    }

    #[test]
    fn a_snapshots_data_states_its_entry_only_once_every_node_reads_it() {
        use NodeState::{Active, Removed};
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None)]);
        assert!(stated_index(&sm), "nodes that recorded nothing run this binary");
        sm.settings.insert(key(NodeId(1)), ours());
        sm.settings.insert(key(NodeId(2)), ours());
        assert!(stated_index(&sm));
        // A node of 0.2.2 (range format 5) or of format 7 refuses the request that asks for it.
        for format in [teseladb_range::command::FORMAT_SIZED, 7] {
            let older =
                Document::new().with(FCV, "9.0").with(RANGE, i64::from(format)).to_bytes().unwrap();
            sm.settings.insert(key(NodeId(2)), older.clone());
            assert!(!stated_index(&sm), "format {format}");
            assert_eq!(snapshot_counts(&sm), format >= 7, "format {format}");
            let mut gone = with_nodes(&[(1, Active, None), (2, Removed, None)]);
            gone.settings.insert(key(NodeId(1)), ours());
            gone.settings.insert(key(NodeId(2)), older);
            assert!(stated_index(&gone), "a removed node does not count");
        }
    }

    /// 007 FR-040: a cut names the core of its new half only once every node that is not
    /// removed reads Group 0's format 28, and while Group 0 holds the descriptors; otherwise the
    /// leader cuts and then moves the half.
    #[test]
    fn a_cut_names_the_core_of_its_new_half_only_once_every_node_reads_format_28() {
        use NodeState::{Active, Removed};
        use teseladb_meta::group0::SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES;
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None), (3, Removed, None)]);
        assert!(split_cores(&sm), "nodes that recorded nothing run this binary");
        let format_27 = Document::new()
            .with(FCV, "9.0")
            .with(FORMAT, i64::from(SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES))
            .to_bytes()
            .unwrap();
        sm.settings.insert(key(NodeId(1)), ours());
        sm.settings.insert(key(NodeId(2)), format_27.clone());
        sm.settings.insert(key(NodeId(3)), format_27.clone());
        assert!(!split_cores(&sm), "node 2 reads format 27");
        sm.settings.insert(key(NodeId(2)), ours());
        assert!(split_cores(&sm), "a removed node does not count");
        sm.meta1 = Some(teseladb_meta::meta2::Meta1 {
            ranges: Vec::new(),
            facts: teseladb_meta::meta2::Meta2Cluster::default(),
            seeded: std::collections::BTreeSet::new(),
        });
        assert!(!split_cores(&sm), "a Meta2 range takes plain splits");
    }

    #[test]
    fn counted_writes_wait_for_every_node_that_is_not_removed() {
        use NodeState::{Active, Removed};
        // A node of the version before recorded its versions without the range format.
        let old = Document::new().with(FCV, "9.0").to_bytes().unwrap();
        let mut sm = with_nodes(&[(1, Active, None), (2, Active, None)]);
        assert!(counted_writes(&sm), "nodes that recorded nothing run this binary");
        sm.settings.insert(key(NodeId(1)), ours());
        sm.settings.insert(key(NodeId(2)), old.clone());
        assert!(!counted_writes(&sm));
        sm.settings.insert(key(NodeId(2)), ours());
        assert!(counted_writes(&sm));
        assert!(counted_resolutions(&sm));
        // A node of the format before reads counted writes and not counted commits.
        let format_1 = Document::new()
            .with(FCV, "9.0")
            .with(RANGE, i64::from(teseladb_range::command::FORMAT_COUNTED))
            .to_bytes()
            .unwrap();
        sm.settings.insert(key(NodeId(2)), format_1);
        assert!(counted_writes(&sm));
        assert!(!counted_resolutions(&sm));
        // A node of format 2 reads counted commits and not the records that keep their key.
        let format_2 = Document::new()
            .with(FCV, "9.0")
            .with(RANGE, i64::from(teseladb_range::command::FORMAT_RESOLVE_COUNTED))
            .to_bytes()
            .unwrap();
        sm.settings.insert(key(NodeId(2)), format_2);
        assert!(counted_resolutions(&sm));
        assert!(!reaching_records(&sm));
        assert!(!local_ids(&sm));
        // A node of format 3 keeps the records' key and does not number documents.
        let format_3 = Document::new()
            .with(FCV, "9.0")
            .with(RANGE, i64::from(teseladb_range::command::FORMAT_REACHING))
            .to_bytes()
            .unwrap();
        sm.settings.insert(key(NodeId(2)), format_3);
        assert!(reaching_records(&sm));
        assert!(!local_ids(&sm));
        assert!(!sized_counts(&sm), "format 3 does not read the bytes of the counts");
        // A node of format 4 numbers documents and does not read the bytes of the counts.
        let format_4 = Document::new()
            .with(FCV, "9.0")
            .with(RANGE, i64::from(teseladb_range::command::FORMAT_LOCAL_IDS))
            .to_bytes()
            .unwrap();
        sm.settings.insert(key(NodeId(2)), format_4);
        assert!(local_ids(&sm));
        assert!(!sized_counts(&sm));
        sm.settings.insert(key(NodeId(2)), ours());
        assert!(reaching_records(&sm));
        assert!(local_ids(&sm));
        assert!(sized_counts(&sm));
        assert!(ordered_ids(&sm));
        sm.settings.insert(key(NodeId(2)), Document::new().with(FCV, "9.0").to_bytes().unwrap());
        assert!(!ordered_ids(&sm), "a node of the version before keys documents by hash");
        let mut sm = with_nodes(&[(1, Active, None), (2, Removed, None)]);
        sm.settings.insert(key(NodeId(2)), old);
        assert!(counted_writes(&sm), "a removed node does not count");
    }
}
