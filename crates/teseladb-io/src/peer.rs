//! Frames of the inter-node protocol (contract `peer-frames.md` of specification 007): header, handshake and messages.
//! Codec only; connections, handshake and reconnection are done by the core loop.
//!
//! 8-byte header: `len u32` (what follows, including `kind`, `flags` and `reserved`; at most
//! 16 MiB, and 1 MiB in `RaftBatch` and its pieces, see [`chunk`]), `kind u8`, `flags u8` (bit0 = payload compressed with DEFLATE, only in `SnapshotChunk`)
//! and `reserved u16` (ignored). Everything little-endian.

use std::fmt;

mod chunk;
mod infer;
mod sql;

pub use chunk::{
    FORWARD_CHUNK_VERSION, MAX_CHUNKED_LEN, MAX_PIECE_LEN, RAFT_CHUNK_KIND, RAFT_CHUNK_VERSION,
};
pub use infer::{
    INFER_FRAMES_VERSION, INFER_KIND, InferFrame, InferMode, InferRefusal, InferReply,
    InferRequest, InferResponse, InferText, MAX_INFER_FRAME_LEN, REASON_MAX, RESPONSE_BOUND,
    request_bound, request_text_bound, response_text_bound,
};
pub use sql::{
    KeySpan, MAX_SQL_FRAME_LEN, SQL_BATCH_KIND, SQL_CREDIT_KIND, SQL_END_KIND, SQL_FILTER_KIND,
    SQL_FRAGMENT_KIND, SQL_FRAMES_VERSION, STAGE_CHAINS_VERSION, SqlBatch, SqlBatchBody,
    SqlDestination, SqlEndReason, SqlFragment, SqlFrame, is_sql_kind,
};

use teseladb_keys::Hlc;
use teseladb_raft::Message;
use teseladb_types::{Bytes, DecodeError, Decoder, Encoder, GroupId, NodeId};

/// Maximum of `len` (and of a `SnapshotChunk`'s decompressed size).
pub const MAX_FRAME_LEN: usize = 16 << 20;
/// Header bytes.
pub const HEADER_LEN: usize = 8;
/// Header bytes counted by `len` (`kind`, `flags`, `reserved`).
pub(crate) const LEN_COVERED: usize = 4;
/// Handshake marker.
pub const MAGIC: &[u8; 8] = b"TSLPEER1";
/// The highest protocol version this binary speaks: 12 since a core tells the others what it sees
/// of their clocks in its pings (`0x05`, 005 FR-006, [`PING_VERSION`]). 11 since the frames of embedding on another
/// node (`0x5F`, 026 FR-083, [`INFER_FRAMES_VERSION`]). 10 since a `JoinRequest` carries what the
/// joining node announces of its inference (026 FR-017, [`JOIN_INFERENCE_VERSION`]). 9 since its
/// nodes read keyed stages fed by other stages (025 FR-043, [`STAGE_CHAINS_VERSION`]), with the same
/// frames. 8 since the frames
/// of the native SQL (`0x5A` to `0x5E`, 025 FR-046). 7 since a `Forward` or `ForwardResp` carries
/// its sender's HLC (005 FR-003). 6 since a `Forward` or `ForwardResp` larger than a frame goes in
/// pieces ([`encode_frame_for`]). 5 since a forwarded request asks a node
/// whether it applies the cluster's write gates (007 FR-029). 4 since a heartbeat carries its
/// range's closed mark (007 FR-012).
pub const PROTOCOL_VERSION: u16 = 12;
/// The first protocol version whose nodes read a [`PeerMsg::Ping`]: an older one gets it as heartbeats of no group,
/// which is what a ping was.
pub const PING_VERSION: u16 = 12;
/// The first protocol version whose nodes read the inference of a joining node in its `JoinRequest`
/// (026 FR-017).
pub const JOIN_INFERENCE_VERSION: u16 = 10;
/// The first protocol version whose nodes read a forwarded request or answer in pieces.
pub const CHUNKED_FORWARD_VERSION: u16 = 6;
/// The first protocol version whose nodes read a forwarded request or answer with its sender's
/// HLC (`0x35` and `0x36`).
pub const CLOCKED_FORWARD_VERSION: u16 = 7;
/// The lowest protocol version this binary speaks: a node that does not know a forwarded request
/// of 5 answers it with nothing, and the asker counts it as down (007 FR-027).
pub const PROTOCOL_MIN: u16 = 4;

/// The protocol versions a node speaks, from `min` to `max` (007 FR-027): two nodes speak the
/// highest both have, so a cluster upgrades node by node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Versions {
    /// Lowest.
    pub min: u16,
    /// Highest.
    pub max: u16,
}

impl Versions {
    /// This binary's.
    pub const OWN: Versions = Versions { min: PROTOCOL_MIN, max: PROTOCOL_VERSION };
}
/// `flags`: payload compressed with DEFLATE.
pub const FLAG_DEFLATE: u8 = 1;

/// Error reading a frame: the contract says to close the connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// `len` above 16 MiB (or the payload to send does not fit).
    TooLarge {
        /// Declared or required length.
        len: u64,
    },
    /// `len` smaller than what the header covers.
    TooShort {
        /// Declared length.
        len: u32,
    },
    /// Unknown `kind`.
    UnknownKind(u8),
    /// `flags` not valid for that `kind`.
    BadFlags {
        /// Kind.
        kind: u8,
        /// Flags.
        flags: u8,
    },
    /// Invalid compressed payload or one that exceeds 16 MiB decompressed.
    Inflate,
    /// The payload does not match the kind.
    Malformed {
        /// Kind.
        kind: u8,
        /// Decoding error.
        err: DecodeError,
    },
    /// The frame is not written for a node that speaks a protocol below `version`.
    NeedsVersion {
        /// Kind.
        kind: u8,
        /// The first protocol version that reads it.
        version: u16,
    },
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::TooLarge { len } => {
                write!(f, "frame of {len} bytes (max. {MAX_FRAME_LEN})")
            }
            FrameError::TooShort { len } => write!(f, "frame with len = {len}"),
            FrameError::UnknownKind(k) => write!(f, "unknown frame kind {k:#04x}"),
            FrameError::BadFlags { kind, flags } => {
                write!(f, "flags {flags:#04x} not valid in a {kind:#04x} frame")
            }
            FrameError::Inflate => f.write_str("invalid or too large compressed payload"),
            FrameError::Malformed { kind, err } => {
                write!(f, "malformed {kind:#04x} frame: {err}")
            }
            FrameError::NeedsVersion { kind, version } => {
                write!(f, "a {kind:#04x} frame needs protocol {version}")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// Handshake: first frame in each direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    /// Cluster (zeros in the handshake of a `JoinRequest`).
    pub cluster_id: [u8; 16],
    /// Node (0 only for `JoinRequest`).
    pub node_id: NodeId,
    /// Core of the connection.
    pub core: u16,
    /// Cores of the node.
    pub cores: u16,
    /// Inter-node address.
    pub peer_addr: String,
    /// HTTP address.
    pub http_addr: String,
    /// Native protocol address.
    pub native_addr: String,
    /// Protocol versions it speaks.
    pub versions: Versions,
}

/// Coalesced heartbeat of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupHeartbeat {
    /// Group.
    pub group: GroupId,
    /// Leader's term.
    pub term: u64,
    /// `min(commit, matched[target])`.
    pub commit: u64,
    /// Heartbeat round.
    pub lease_seq: u64,
    /// The leader's closed mark and its last log index when it closed it (007 FR-012).
    pub closed: Option<(Hlc, u64)>,
}

/// Response to a coalesced heartbeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupHeartbeatResp {
    /// Group.
    pub group: GroupId,
    /// Term of the responder.
    pub term: u64,
    /// Accepted.
    pub ok: bool,
    /// Round it answers.
    pub lease_seq: u64,
}

/// Accepted join.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinAccepted {
    /// Assigned node.
    pub node_id: NodeId,
    /// Cluster.
    pub cluster_id: [u8; 16],
    /// Cores of the cluster.
    pub cores: u16,
    /// Group 0 voters with the fingerprint of their certificate.
    pub voters: Vec<(NodeId, [u8; 32])>,
    /// Denied fingerprints.
    pub denied: Vec<[u8; 32]>,
}

/// What a node that enrolls sends (013 FR-005): its token's id and secret, its name and the
/// public key of its new certificate.
#[derive(Clone, PartialEq, Eq)]
pub struct EnrollRequest {
    /// The token's id.
    pub token_id: [u8; 16],
    /// The token's secret.
    pub secret: [u8; 32],
    /// The node's name, the certificate's common name.
    pub name: String,
    /// The node's public key, SubjectPublicKeyInfo in DER.
    pub public_key: Vec<u8>,
}

impl fmt::Debug for EnrollRequest {
    /// Without the secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollRequest").field("name", &self.name).finish()
    }
}

/// An accepted enrollment: the node's certificate, the CA's, and the master key and the CA's key
/// sealed for the node's key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollAccepted {
    /// The node's certificate, DER.
    pub certificate: Vec<u8>,
    /// The CA's certificate, DER.
    pub ca: Vec<u8>,
    /// The master key and the CA's key, sealed for the node's public key.
    pub sealed: Vec<u8>,
}

/// Inter-node message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerMsg {
    /// `0x01`.
    Hello(Hello),
    /// `0x02`: Raft messages of several groups.
    RaftBatch {
        /// Sender's wall clock (Unix ms, 005 FR-006).
        wall_ms: u64,
        /// Sender's HLC: the receiver's clock moves past it (005 FR-003).
        hlc: Hlc,
        /// The messages.
        msgs: Vec<(GroupId, Message)>,
    },
    /// `0x03`: heartbeats of several groups with the sender's wall clock (005 FR-006).
    Heartbeats {
        /// Sender's wall clock (Unix ms).
        wall_ms: u64,
        /// Sender's HLC (005 FR-003).
        hlc: Hlc,
        /// The heartbeats.
        beats: Vec<GroupHeartbeat>,
    },
    /// `0x04`.
    HeartbeatResps {
        /// Sender's wall clock (Unix ms, 005 FR-006).
        wall_ms: u64,
        /// Sender's HLC (005 FR-003).
        hlc: Hlc,
        /// The answers.
        resps: Vec<GroupHeartbeatResp>,
    },
    /// `0x05`: what a core sends every 100 ms to each node it shares a group with, whatever its groups do (005 FR-006,
    /// FR-016): that it is alive, its clock and what it sees of the receiver's. From protocol [`PING_VERSION`].
    Ping {
        /// Sender's wall clock (Unix ms).
        wall_ms: u64,
        /// Sender's HLC (005 FR-003).
        hlc: Hlc,
        /// The least sample that the sender has of the receiver's frames in the last second: its own wall clock when it
        /// read one minus the receiver's when it sent it. `None` if it read none.
        seen_ms: Option<i64>,
        /// The receiver has not told the sender the same of its frames for a while: the sender wants it in an answer.
        asks: bool,
    },
    /// `0x1A`: a range's leader tells a node that left the range to drop its copy.
    RangeRetire {
        /// Range.
        group: GroupId,
    },
    /// `0x20`.
    SnapshotChunk {
        /// Group.
        group: u64,
        /// Index.
        index: u64,
        /// Term.
        term: u64,
        /// Offset of the chunk.
        offset: u64,
        /// Total size.
        total: u64,
        /// Data.
        data: Bytes,
    },
    /// `0x21`.
    SnapshotAck {
        /// Group.
        group: u64,
        /// Index.
        index: u64,
        /// Acknowledged offset.
        offset: u64,
        /// Correct.
        ok: bool,
    },
    /// `0x30`: client request forwarded to the leader's node and core; `0x35` with its sender's
    /// HLC, which moves the receiver's clock past it (005 FR-003, protocol 7).
    Forward {
        /// Request.
        req: u64,
        /// Deadline.
        deadline_ms: u32,
        /// Sender's HLC (`None` from a node of protocol 6 or older).
        hlc: Option<Hlc>,
        /// Encoded request.
        body: Bytes,
    },
    /// `0x31`; `0x36` with its sender's HLC.
    ForwardResp {
        /// Request.
        req: u64,
        /// Sender's HLC (`None` from a node of protocol 6 or older).
        hlc: Option<Hlc>,
        /// Encoded response.
        body: Bytes,
    },
    /// `0x32`.
    ProxyOpen {
        /// Session.
        stream: u64,
        /// Routing key the receiver resolves to the destination (for instance, a range).
        route: u64,
        /// Client protocol of the session.
        proto: u8,
        /// Encoded principal (specification 013).
        principal: Bytes,
        /// First bytes of the request.
        data: Bytes,
    },
    /// `0x33`.
    ProxyData {
        /// Session.
        stream: u64,
        /// End of this direction.
        fin: bool,
        /// Data.
        data: Bytes,
    },
    /// `0x34`.
    ProxyClose {
        /// Session.
        stream: u64,
        /// Reason.
        reason: String,
    },
    /// `0x40`.
    NodeHeartbeat {
        /// Node.
        node: NodeId,
        /// The node's clock.
        now_ms: u64,
        /// Groups.
        groups: u64,
        /// Leaders.
        leaders: u64,
        /// Bytes used.
        bytes: u64,
        /// Free bytes of the data directory's disk (007 FR-010).
        free_bytes: u64,
        /// Size of that disk; 0 while unknown.
        total_bytes: u64,
        /// Operations per second the ranges it leads served.
        ops: u64,
    },
    /// `0x41`: name, addresses and cores; `0x43` with what the node announces of its inference
    /// after them (026 FR-017), never empty. `0x43` goes only to a node of
    /// [`JOIN_INFERENCE_VERSION`]: one of an earlier protocol does not know the kind. Boxed, so that
    /// a `PeerMsg` stays small.
    JoinRequest(Box<crate::handshake::JoinRequest>),
    /// `0x42`: accepted join or the reason for the rejection.
    JoinResponse(Result<JoinAccepted, String>),
    /// `0x44`.
    ClockReport {
        /// Node.
        node: NodeId,
        /// The node's clock minus the voters' median.
        offset_ms: i64,
    },
    /// `0x46`: a node asks Group 0's leader for an authorization lease (013 FR-012).
    AuthLeaseAsk {
        /// Node.
        node: NodeId,
        /// The request's number, echoed in the answer.
        seq: u64,
        /// The index of the node's copy of Group 0.
        applied: u64,
    },
    /// `0x47`: Group 0's leader answers an [`PeerMsg::AuthLeaseAsk`].
    AuthLeaseGrant {
        /// Node.
        node: NodeId,
        /// The request's number.
        seq: u64,
        /// Group 0's commit index: the lease holds only on a copy at or past it.
        commit: u64,
        /// Every change of users and roles up to this index is fenced.
        fenced: u64,
    },
    /// `0x48`: a node enrolls with a token.
    EnrollRequest(EnrollRequest),
    /// `0x49`: the answer to an [`PeerMsg::EnrollRequest`], or why it was refused.
    EnrollResponse(Result<EnrollAccepted, String>),
    /// `0x45`.
    NodeSuspect {
        /// Node.
        node: NodeId,
        /// Becomes `Suspect` (or goes back to `Alive`).
        suspect: bool,
    },
    /// `0x5A` to `0x5E`: a frame of the native SQL (025 FR-046), from protocol
    /// [`SQL_FRAMES_VERSION`].
    Sql(SqlFrame),
    /// `0x5F`: a request or an answer of embedding on another node (026 FR-083), from protocol
    /// [`INFER_FRAMES_VERSION`].
    Infer(InferFrame),
    /// `0x7F`.
    Goodbye {
        /// Reason.
        reason: String,
    },
}

impl PeerMsg {
    /// `kind` of the frame.
    pub fn kind(&self) -> u8 {
        match self {
            PeerMsg::Hello(_) => 0x01,
            PeerMsg::RaftBatch { .. } => 0x02,
            PeerMsg::Heartbeats { .. } => 0x03,
            PeerMsg::HeartbeatResps { .. } => 0x04,
            PeerMsg::Ping { .. } => 0x05,
            PeerMsg::SnapshotChunk { .. } => 0x20,
            PeerMsg::SnapshotAck { .. } => 0x21,
            PeerMsg::Forward { hlc: None, .. } => 0x30,
            PeerMsg::ForwardResp { hlc: None, .. } => 0x31,
            PeerMsg::Forward { hlc: Some(_), .. } => 0x35,
            PeerMsg::ForwardResp { hlc: Some(_), .. } => 0x36,
            PeerMsg::ProxyOpen { .. } => 0x32,
            PeerMsg::ProxyData { .. } => 0x33,
            PeerMsg::ProxyClose { .. } => 0x34,
            PeerMsg::NodeHeartbeat { .. } => 0x40,
            PeerMsg::JoinRequest(r) if r.inference.is_empty() => 0x41,
            PeerMsg::JoinRequest(_) => 0x43,
            PeerMsg::JoinResponse(_) => 0x42,
            PeerMsg::ClockReport { .. } => 0x44,
            PeerMsg::NodeSuspect { .. } => 0x45,
            PeerMsg::AuthLeaseAsk { .. } => 0x46,
            PeerMsg::AuthLeaseGrant { .. } => 0x47,
            PeerMsg::EnrollRequest(_) => 0x48,
            PeerMsg::EnrollResponse(_) => 0x49,
            PeerMsg::RangeRetire { .. } => 0x1a,
            PeerMsg::Sql(f) => f.kind(),
            PeerMsg::Infer(_) => INFER_KIND,
            PeerMsg::Goodbye { .. } => 0x7f,
        }
    }

    fn encode_payload(&self, e: &mut Encoder) {
        match self {
            PeerMsg::Hello(h) => {
                e.raw(MAGIC).u16(h.versions.min).raw(&h.cluster_id).u64(h.node_id.0);
                e.u16(h.core).u16(h.cores).str(&h.peer_addr).str(&h.http_addr).str(&h.native_addr);
            }
            PeerMsg::RaftBatch { wall_ms, hlc, msgs: ms } => {
                e.u64(*wall_ms).u64(hlc.physical).u32(hlc.logical).var(ms.len() as u64);
                for (g, m) in ms {
                    e.u64(g.0);
                    m.encode(e);
                }
            }
            PeerMsg::Heartbeats { wall_ms, hlc, beats } => {
                e.u64(*wall_ms).u64(hlc.physical).u32(hlc.logical).var(beats.len() as u64);
                for h in beats {
                    e.u64(h.group.0).var(h.term).var(h.commit).var(h.lease_seq);
                    match h.closed {
                        None => e.bool(false),
                        Some((c, index)) => e.bool(true).u64(c.physical).u32(c.logical).var(index),
                    };
                }
            }
            PeerMsg::HeartbeatResps { wall_ms, hlc, resps: rs } => {
                e.u64(*wall_ms).u64(hlc.physical).u32(hlc.logical).var(rs.len() as u64);
                for r in rs {
                    e.u64(r.group.0).var(r.term).bool(r.ok).var(r.lease_seq);
                }
            }
            PeerMsg::Ping { wall_ms, hlc, seen_ms, asks } => {
                e.u64(*wall_ms).u64(hlc.physical).u32(hlc.logical).bool(*asks);
                e.bool(seen_ms.is_some());
                if let Some(seen) = seen_ms {
                    e.i64(*seen);
                }
            }
            PeerMsg::RangeRetire { group } => {
                e.u64(group.0);
            }
            PeerMsg::SnapshotChunk { group, index, term, offset, total, data } => {
                e.u64(*group).u64(*index).u64(*term).u64(*offset).u64(*total).bytes(data);
            }
            PeerMsg::SnapshotAck { group, index, offset, ok } => {
                e.u64(*group).u64(*index).u64(*offset).bool(*ok);
            }
            PeerMsg::Forward { req, deadline_ms, hlc, body } => {
                e.u64(*req).u32(*deadline_ms);
                if let Some(h) = hlc {
                    e.u64(h.physical).u32(h.logical);
                }
                e.bytes(body);
            }
            PeerMsg::ForwardResp { req, hlc, body } => {
                e.u64(*req);
                if let Some(h) = hlc {
                    e.u64(h.physical).u32(h.logical);
                }
                e.bytes(body);
            }
            PeerMsg::ProxyOpen { stream, route, proto, principal, data } => {
                e.u64(*stream).u64(*route).u8(*proto).bytes(principal).bytes(data);
            }
            PeerMsg::ProxyData { stream, fin, data } => {
                e.u64(*stream).bool(*fin).bytes(data);
            }
            PeerMsg::ProxyClose { stream, reason } => {
                e.u64(*stream).str(reason);
            }
            PeerMsg::NodeHeartbeat {
                node,
                now_ms,
                groups,
                leaders,
                bytes,
                free_bytes,
                total_bytes,
                ops,
            } => {
                e.u64(node.0).u64(*now_ms).var(*groups).var(*leaders).var(*bytes);
                e.var(*free_bytes).var(*total_bytes).var(*ops);
            }
            PeerMsg::JoinRequest(r) => {
                e.str(&r.name).str(&r.peer_addr).str(&r.http_addr).str(&r.native_addr).u16(r.cores);
                if !r.inference.is_empty() {
                    e.bytes(&r.inference);
                }
            }
            PeerMsg::JoinResponse(Ok(a)) => {
                e.u8(0).u64(a.node_id.0).raw(&a.cluster_id).u16(a.cores);
                e.var(a.voters.len() as u64);
                for (n, fp) in &a.voters {
                    e.u64(n.0).raw(fp);
                }
                e.var(a.denied.len() as u64);
                for fp in &a.denied {
                    e.raw(fp);
                }
            }
            PeerMsg::JoinResponse(Err(reason)) => {
                e.u8(1).str(reason);
            }
            PeerMsg::EnrollRequest(r) => {
                e.raw(&r.token_id).raw(&r.secret).str(&r.name).bytes(&r.public_key);
            }
            PeerMsg::EnrollResponse(Ok(a)) => {
                e.u8(0).bytes(&a.certificate).bytes(&a.ca).bytes(&a.sealed);
            }
            PeerMsg::EnrollResponse(Err(reason)) => {
                e.u8(1).str(reason);
            }
            PeerMsg::ClockReport { node, offset_ms } => {
                e.u64(node.0).i64(*offset_ms);
            }
            PeerMsg::AuthLeaseAsk { node, seq, applied } => {
                e.u64(node.0).u64(*seq).u64(*applied);
            }
            PeerMsg::AuthLeaseGrant { node, seq, commit, fenced } => {
                e.u64(node.0).u64(*seq).u64(*commit).u64(*fenced);
            }
            PeerMsg::NodeSuspect { node, suspect } => {
                e.u64(node.0).bool(*suspect);
            }
            PeerMsg::Sql(f) => f.encode(e),
            PeerMsg::Infer(f) => f.encode(e),
            PeerMsg::Goodbye { reason } => {
                e.str(reason);
            }
        }
    }

    fn decode_payload(kind: u8, d: &mut Decoder<'_>) -> Result<PeerMsg, DecodeError> {
        Ok(match kind {
            0x01 => {
                let at = d.position();
                if d.raw(MAGIC.len())? != MAGIC {
                    return Err(DecodeError::InvalidValue { offset: at });
                }
                let at = d.position();
                // The lowest version; the highest goes in the header ([`decode_frame`]).
                let version = d.u16()?;
                if version == 0 {
                    return Err(DecodeError::InvalidValue { offset: at });
                }
                PeerMsg::Hello(Hello {
                    cluster_id: array(d)?,
                    node_id: NodeId(d.u64()?),
                    core: d.u16()?,
                    cores: d.u16()?,
                    peer_addr: d.str()?.to_owned(),
                    http_addr: d.str()?.to_owned(),
                    native_addr: d.str()?.to_owned(),
                    versions: Versions { min: version, max: version },
                })
            }
            0x02 => {
                let (wall_ms, hlc) = (d.u64()?, decode_hlc(d)?);
                let n = count(d, 9)?;
                let mut ms = Vec::with_capacity(n);
                for _ in 0..n {
                    ms.push((GroupId(d.u64()?), Message::decode(d)?));
                }
                PeerMsg::RaftBatch { wall_ms, hlc, msgs: ms }
            }
            0x03 => {
                let (wall_ms, hlc) = (d.u64()?, decode_hlc(d)?);
                let n = count(d, 12)?;
                let mut hs = Vec::with_capacity(n);
                for _ in 0..n {
                    let (group, term, commit, lease_seq) =
                        (GroupId(d.u64()?), d.var()?, d.var()?, d.var()?);
                    let closed = if d.bool()? { Some((decode_hlc(d)?, d.var()?)) } else { None };
                    hs.push(GroupHeartbeat { group, term, commit, lease_seq, closed });
                }
                PeerMsg::Heartbeats { wall_ms, hlc, beats: hs }
            }
            0x04 => {
                let (wall_ms, hlc) = (d.u64()?, decode_hlc(d)?);
                let n = count(d, 11)?;
                let mut rs = Vec::with_capacity(n);
                for _ in 0..n {
                    rs.push(GroupHeartbeatResp {
                        group: GroupId(d.u64()?),
                        term: d.var()?,
                        ok: d.bool()?,
                        lease_seq: d.var()?,
                    });
                }
                PeerMsg::HeartbeatResps { wall_ms, hlc, resps: rs }
            }
            0x05 => {
                let (wall_ms, hlc, asks) = (d.u64()?, decode_hlc(d)?, d.bool()?);
                let seen_ms = if d.bool()? { Some(d.i64()?) } else { None };
                PeerMsg::Ping { wall_ms, hlc, seen_ms, asks }
            }
            0x20 => PeerMsg::SnapshotChunk {
                group: d.u64()?,
                index: d.u64()?,
                term: d.u64()?,
                offset: d.u64()?,
                total: d.u64()?,
                data: Bytes::copy_from_slice(d.bytes()?),
            },
            0x21 => PeerMsg::SnapshotAck {
                group: d.u64()?,
                index: d.u64()?,
                offset: d.u64()?,
                ok: d.bool()?,
            },
            0x30 | 0x35 => PeerMsg::Forward {
                req: d.u64()?,
                deadline_ms: d.u32()?,
                hlc: if kind == 0x35 { Some(decode_hlc(d)?) } else { None },
                body: Bytes::copy_from_slice(d.bytes()?),
            },
            0x31 | 0x36 => PeerMsg::ForwardResp {
                req: d.u64()?,
                hlc: if kind == 0x36 { Some(decode_hlc(d)?) } else { None },
                body: Bytes::copy_from_slice(d.bytes()?),
            },
            0x32 => PeerMsg::ProxyOpen {
                stream: d.u64()?,
                route: d.u64()?,
                proto: d.u8()?,
                principal: Bytes::copy_from_slice(d.bytes()?),
                data: Bytes::copy_from_slice(d.bytes()?),
            },
            0x33 => PeerMsg::ProxyData {
                stream: d.u64()?,
                fin: d.bool()?,
                data: Bytes::copy_from_slice(d.bytes()?),
            },
            0x34 => PeerMsg::ProxyClose { stream: d.u64()?, reason: d.str()?.to_owned() },
            0x40 => {
                let (node, now_ms) = (NodeId(d.u64()?), d.u64()?);
                let (groups, leaders, bytes) = (d.var()?, d.var()?, d.var()?);
                let (free_bytes, total_bytes, ops) = (d.var()?, d.var()?, d.var()?);
                PeerMsg::NodeHeartbeat {
                    node,
                    now_ms,
                    groups,
                    leaders,
                    bytes,
                    free_bytes,
                    total_bytes,
                    ops,
                }
            }
            0x41 | 0x43 => {
                let mut r = crate::handshake::JoinRequest {
                    name: d.str()?.to_owned(),
                    peer_addr: d.str()?.to_owned(),
                    http_addr: d.str()?.to_owned(),
                    native_addr: d.str()?.to_owned(),
                    cores: d.u16()?,
                    inference: Vec::new(),
                };
                if kind == 0x43 {
                    let at = d.position();
                    r.inference = d.bytes()?.to_vec();
                    // An empty inference goes as `0x41`: one message, one frame.
                    if r.inference.is_empty() {
                        return Err(DecodeError::InvalidValue { offset: at });
                    }
                }
                PeerMsg::JoinRequest(Box::new(r))
            }
            0x42 => {
                let at = d.position();
                match d.u8()? {
                    0 => {
                        let node_id = NodeId(d.u64()?);
                        let cluster_id = array(d)?;
                        let cores = d.u16()?;
                        let n = count(d, 40)?;
                        let mut voters = Vec::with_capacity(n);
                        for _ in 0..n {
                            voters.push((NodeId(d.u64()?), array(d)?));
                        }
                        let n = count(d, 32)?;
                        let mut denied = Vec::with_capacity(n);
                        for _ in 0..n {
                            denied.push(array(d)?);
                        }
                        PeerMsg::JoinResponse(Ok(JoinAccepted {
                            node_id,
                            cluster_id,
                            cores,
                            voters,
                            denied,
                        }))
                    }
                    1 => PeerMsg::JoinResponse(Err(d.str()?.to_owned())),
                    _ => return Err(DecodeError::InvalidValue { offset: at }),
                }
            }
            0x44 => PeerMsg::ClockReport { node: NodeId(d.u64()?), offset_ms: d.i64()? },
            0x48 => PeerMsg::EnrollRequest(EnrollRequest {
                token_id: array(d)?,
                secret: array(d)?,
                name: d.str()?.to_owned(),
                public_key: d.bytes()?.to_vec(),
            }),
            0x49 => {
                let at = d.position();
                match d.u8()? {
                    0 => PeerMsg::EnrollResponse(Ok(EnrollAccepted {
                        certificate: d.bytes()?.to_vec(),
                        ca: d.bytes()?.to_vec(),
                        sealed: d.bytes()?.to_vec(),
                    })),
                    1 => PeerMsg::EnrollResponse(Err(d.str()?.to_owned())),
                    _ => return Err(DecodeError::InvalidValue { offset: at }),
                }
            }
            0x45 => PeerMsg::NodeSuspect { node: NodeId(d.u64()?), suspect: d.bool()? },
            0x46 => {
                PeerMsg::AuthLeaseAsk { node: NodeId(d.u64()?), seq: d.u64()?, applied: d.u64()? }
            }
            0x47 => PeerMsg::AuthLeaseGrant {
                node: NodeId(d.u64()?),
                seq: d.u64()?,
                commit: d.u64()?,
                fenced: d.u64()?,
            },
            0x1a => PeerMsg::RangeRetire { group: GroupId(d.u64()?) },
            0x7f => PeerMsg::Goodbye { reason: d.str()?.to_owned() },
            k if is_sql_kind(k) => PeerMsg::Sql(SqlFrame::decode(k, d)?),
            INFER_KIND => PeerMsg::Infer(InferFrame::decode(d)?),
            // `decode_frame` checks the kind first; this answer is for a direct call.
            _ => return Err(DecodeError::InvalidValue { offset: 0 }),
        })
    }
}

/// Kinds that exist.
fn known_kind(kind: u8) -> bool {
    matches!(
        kind,
        0x01..=0x05
            | 0x1a
            | RAFT_CHUNK_KIND
            | 0x20
            | 0x21
            | 0x30..=0x36
            | SQL_FRAGMENT_KIND..=SQL_END_KIND
            | INFER_KIND
            | 0x40
            | 0x41
            | 0x42
            | 0x43
            | 0x44
            | 0x45
            | 0x46
            | 0x47
            | 0x48
            | 0x49
            | 0x7f
    )
}

/// Number of elements of a list, bounded by what is left (each takes at least `min` bytes): an
/// absurd length does not reserve memory.
fn count(d: &mut Decoder<'_>, min: usize) -> Result<usize, DecodeError> {
    let at = d.position();
    let n = d.var()?;
    if n > (d.remaining() / min) as u64 {
        return Err(DecodeError::InvalidValue { offset: at });
    }
    Ok(n as usize)
}

fn array<const N: usize>(d: &mut Decoder<'_>) -> Result<[u8; N], DecodeError> {
    let mut a = [0u8; N];
    a.copy_from_slice(d.raw(N)?);
    Ok(a)
}

/// The sender's HLC of a Raft frame: physical milliseconds and logical counter.
fn decode_hlc(d: &mut Decoder<'_>) -> Result<Hlc, DecodeError> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

/// Writes the frame of `msg` at the end of `out`. With `compress`, a `SnapshotChunk`'s payload is
/// compressed with DEFLATE (ignored for the other kinds). A `RaftBatch` may take several frames of
/// at most 1 MiB (005 FR-023); nothing is written when the message is refused.
pub fn encode_frame(msg: &PeerMsg, compress: bool, out: &mut Vec<u8>) -> Result<(), FrameError> {
    if let PeerMsg::RaftBatch { wall_ms, hlc, msgs } = msg {
        return chunk::encode_batch(*wall_ms, *hlc, msgs, out);
    }
    let mut e = Encoder::new();
    msg.encode_payload(&mut e);
    let mut payload = e.finish();
    let mut flags = 0;
    if compress && matches!(msg, PeerMsg::SnapshotChunk { .. }) {
        // Decompressed, the payload may reach 16 MiB (what the receiver accepts).
        if payload.len() > MAX_FRAME_LEN {
            return Err(FrameError::TooLarge { len: payload.len() as u64 });
        }
        payload = teseladb_deflate::deflate(&payload, 1);
        flags = FLAG_DEFLATE;
    }
    // `len` counts what follows itself: an SQL frame of 1 MiB has 4 bytes less of it, and an
    // inference frame of 4 MiB too.
    let max = match msg {
        PeerMsg::Sql(_) => MAX_SQL_FRAME_LEN - 4,
        PeerMsg::Infer(_) => MAX_INFER_FRAME_LEN - 4,
        _ => MAX_FRAME_LEN,
    };
    if payload.len() > max - LEN_COVERED {
        return Err(FrameError::TooLarge { len: (payload.len() + LEN_COVERED) as u64 });
    }
    out.reserve(HEADER_LEN + payload.len());
    out.extend_from_slice(&((payload.len() + LEN_COVERED) as u32).to_le_bytes());
    // A `Hello` carries the highest version it speaks in the header's spare bytes, where a node
    // that only speaks 4 does not look (007 FR-027).
    let spare = match msg {
        PeerMsg::Hello(h) => h.versions.max.to_le_bytes(),
        _ => [0, 0],
    };
    out.extend_from_slice(&[msg.kind(), flags, spare[0], spare[1]]);
    out.extend_from_slice(&payload);
    Ok(())
}

/// Writes the frames of `msg` for a node that speaks protocol `version`, at the end of `out`: as
/// [`encode_frame`], but from [`CHUNKED_FORWARD_VERSION`] on a `Forward` or `ForwardResp` too
/// large for a frame goes as `RaftChunk` pieces of version [`FORWARD_CHUNK_VERSION`], up to
/// [`MAX_CHUNKED_LEN`]. Before, it was refused, and its asker waited for an answer that never
/// came. An SQL frame is refused for a node below [`SQL_FRAMES_VERSION`], and an SQL batch larger
/// than [`MAX_SQL_FRAME_LEN`] (a row larger than a frame) goes in pieces as a `Forward` does. What an
/// older node reads in another way goes that way ([`for_older`]).
pub fn encode_frame_for(
    msg: &PeerMsg,
    compress: bool,
    version: u16,
    out: &mut Vec<u8>,
) -> Result<(), FrameError> {
    if let PeerMsg::Sql(f) = msg
        && version < SQL_FRAMES_VERSION
    {
        return Err(FrameError::NeedsVersion { kind: f.kind(), version: SQL_FRAMES_VERSION });
    }
    if matches!(msg, PeerMsg::Infer(_)) && version < INFER_FRAMES_VERSION {
        return Err(FrameError::NeedsVersion { kind: INFER_KIND, version: INFER_FRAMES_VERSION });
    }
    let forward = matches!(
        msg,
        PeerMsg::Forward { .. } | PeerMsg::ForwardResp { .. } | PeerMsg::Sql(SqlFrame::Batch(_))
    );
    let older = for_older(msg, version);
    let msg = older.as_ref().unwrap_or(msg);
    match encode_frame(msg, compress, out) {
        Err(FrameError::TooLarge { .. }) if forward && version >= CHUNKED_FORWARD_VERSION => {
            let mut e = Encoder::new();
            msg.encode_payload(&mut e);
            chunk::encode_forward(msg.kind(), &e.finish(), out)
        }
        r => r,
    }
}

/// The protocol version a frame of `msg` is written for on a link whose last connection spoke
/// `link` (0: no connection yet). An SQL frame to a node not reached yet is written for
/// [`SQL_FRAMES_VERSION`] and waits for the connection with the link's other frames: the cluster
/// sends one only once every node speaks it (025 FR-056). Written for 0, it was refused and dropped
/// without a word, and its statement waited for its deadline.
pub fn version_for(link: u16, msg: &PeerMsg) -> u16 {
    match msg {
        PeerMsg::Sql(_) if link == 0 => SQL_FRAMES_VERSION,
        // An inference frame goes only to a node that recorded protocol 11 (026 FR-083).
        PeerMsg::Infer(_) if link == 0 => INFER_FRAMES_VERSION,
        _ => link,
    }
}

/// Whether a connection whose nodes agreed on protocol `version` carries `msg`: an SQL frame needs
/// [`SQL_FRAMES_VERSION`], an inference frame [`INFER_FRAMES_VERSION`] and a ping [`PING_VERSION`]. A node that sends one
/// on a connection of an older protocol breaks it, and the connection closes as at any other invalid
/// frame.
pub fn carries(version: u16, msg: &PeerMsg) -> bool {
    match msg {
        PeerMsg::Sql(_) => version >= SQL_FRAMES_VERSION,
        PeerMsg::Infer(_) => version >= INFER_FRAMES_VERSION,
        PeerMsg::Ping { .. } => version >= PING_VERSION,
        _ => true,
    }
}

/// `msg` as a node of protocol `version` reads it (`None`: as it is): a forwarded request or answer without its sender's
/// HLC, and a ping as heartbeats of no group.
fn for_older(msg: &PeerMsg, version: u16) -> Option<PeerMsg> {
    match msg {
        PeerMsg::Forward { req, deadline_ms, hlc: Some(_), body }
            if version < CLOCKED_FORWARD_VERSION =>
        {
            Some(PeerMsg::Forward {
                req: *req,
                deadline_ms: *deadline_ms,
                hlc: None,
                body: body.clone(),
            })
        }
        PeerMsg::ForwardResp { req, hlc: Some(_), body } if version < CLOCKED_FORWARD_VERSION => {
            Some(PeerMsg::ForwardResp { req: *req, hlc: None, body: body.clone() })
        }
        PeerMsg::Ping { wall_ms, hlc, .. } if version < PING_VERSION => {
            Some(PeerMsg::Heartbeats { wall_ms: *wall_ms, hlc: *hlc, beats: Vec::new() })
        }
        _ => None,
    }
}

/// Reads a frame from the start of `buf`: `Ok(None)` if bytes are still missing; otherwise the
/// message and the bytes it took (every piece of a `RaftBatch` cut into `RaftChunk` frames). An
/// excessive length is rejected with only the first 5 bytes, without waiting for the payload.
pub fn decode_frame(buf: &[u8]) -> Result<Option<(PeerMsg, usize)>, FrameError> {
    let Some(len) = buf.get(..4) else { return Ok(None) };
    let len = u32::from_le_bytes(len.try_into().expect("4 bytes"));
    if len as usize > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge { len: u64::from(len) });
    }
    if (len as usize) < LEN_COVERED {
        return Err(FrameError::TooShort { len });
    }
    // The kind is checked as soon as it arrives, before the payload.
    if let Some(&kind) = buf.get(4) {
        if !known_kind(kind) {
            return Err(FrameError::UnknownKind(kind));
        }
        let piece = kind == chunk::RAFT_BATCH_KIND || kind == RAFT_CHUNK_KIND;
        let cap = if piece {
            MAX_PIECE_LEN
        } else if is_sql_kind(kind) {
            MAX_SQL_FRAME_LEN
        } else if kind == INFER_KIND {
            MAX_INFER_FRAME_LEN
        } else {
            usize::MAX
        };
        if len as usize > cap.saturating_sub(4) {
            return Err(FrameError::TooLarge { len: u64::from(len) });
        }
        if kind == RAFT_CHUNK_KIND {
            return chunk::decode_pieces(buf);
        }
    }
    let total = 4 + len as usize;
    let Some(frame) = buf.get(..total) else { return Ok(None) };
    let (kind, flags) = (frame[4], frame[5]);
    let compressed = flags == FLAG_DEFLATE && kind == 0x20;
    if flags != 0 && !compressed {
        return Err(FrameError::BadFlags { kind, flags });
    }
    let raw = &frame[HEADER_LEN..];
    let inflated;
    let payload = if compressed {
        inflated = inflate_limited(raw)?;
        &inflated[..]
    } else {
        raw
    };
    let mut d = Decoder::new(payload);
    let msg = PeerMsg::decode_payload(kind, &mut d)
        .and_then(|m| d.finish().map(|()| m))
        .and_then(|m| with_highest(m, u16::from_le_bytes([frame[6], frame[7]])))
        .map_err(|err| FrameError::Malformed { kind, err })?;
    Ok(Some((msg, total)))
}

/// A `Hello` with the highest version of the header's spare bytes: zeros (a node that only speaks
/// one version) leave the lowest; one below the lowest is no range.
fn with_highest(msg: PeerMsg, max: u16) -> Result<PeerMsg, DecodeError> {
    match msg {
        PeerMsg::Hello(h) if max == 0 => Ok(PeerMsg::Hello(h)),
        PeerMsg::Hello(h) if max < h.versions.min => Err(DecodeError::InvalidValue { offset: 2 }),
        PeerMsg::Hello(h) => {
            Ok(PeerMsg::Hello(Hello { versions: Versions { max, ..h.versions }, ..h }))
        }
        m => Ok(m),
    }
}

fn inflate_limited(data: &[u8]) -> Result<Vec<u8>, FrameError> {
    let mut inf = teseladb_deflate::Inflater::with_limit(MAX_FRAME_LEN as u64);
    let mut out = Vec::new();
    match inf.feed(data, &mut out) {
        Ok((used, teseladb_deflate::Status::Done)) if used == data.len() => Ok(out),
        _ => Err(FrameError::Inflate),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_kind_is_not_decoded() {
        assert!(PeerMsg::decode_payload(0x06, &mut Decoder::new(&[])).is_err());
    }

    fn goodbye() -> PeerMsg {
        PeerMsg::Goodbye { reason: "bye".into() }
    }

    #[test]
    fn a_ping_says_what_its_sender_sees_and_an_older_node_gets_heartbeats_of_no_group() {
        let hlc = Hlc { physical: 1_800_000_000_001, logical: 4 };
        for seen_ms in [None, Some(3), Some(-6_000), Some(i64::MIN)] {
            for asks in [false, true] {
                let ping = PeerMsg::Ping { wall_ms: 1_800_000_000_000, hlc, seen_ms, asks };
                let mut out = Vec::new();
                encode_frame_for(&ping, false, PING_VERSION, &mut out).expect("written");
                assert_eq!(decode_frame(&out), Ok(Some((ping.clone(), out.len()))));
                assert!(carries(PING_VERSION, &ping) && !carries(PING_VERSION - 1, &ping));
                // Before the first connection nobody knows what the node reads.
                for older in [version_for(0, &ping), PROTOCOL_MIN, PING_VERSION - 1] {
                    let mut out = Vec::new();
                    encode_frame_for(&ping, false, older, &mut out).expect("written");
                    let beats =
                        PeerMsg::Heartbeats { wall_ms: 1_800_000_000_000, hlc, beats: Vec::new() };
                    assert_eq!(decode_frame(&out), Ok(Some((beats, out.len()))), "{older}");
                }
            }
        }
    }

    fn sql_end() -> PeerMsg {
        PeerMsg::Sql(SqlFrame::End {
            statement: 7,
            fragment: None,
            reason: SqlEndReason::Done,
            counters: Bytes::default(),
        })
    }

    #[test]
    fn an_sql_frame_to_a_node_not_reached_yet_is_written_for_the_sql_protocol_and_not_dropped() {
        let msg = sql_end();
        assert_eq!(version_for(0, &msg), SQL_FRAMES_VERSION);
        let mut out = Vec::new();
        encode_frame_for(&msg, false, version_for(0, &msg), &mut out).expect("written");
        assert!(!out.is_empty());
        // A link that spoke a protocol keeps it, for SQL frames too: one below 8 still refuses them.
        assert_eq!(version_for(7, &msg), 7);
        assert!(encode_frame_for(&msg, false, version_for(7, &msg), &mut Vec::new()).is_err());
        // Other frames keep the link's version, 0 included.
        assert_eq!(version_for(0, &goodbye()), 0);
    }

    #[test]
    fn a_connection_of_a_protocol_before_the_sql_frames_does_not_carry_them() {
        let msg = sql_end();
        assert!(carries(SQL_FRAMES_VERSION, &msg));
        assert!(carries(PROTOCOL_VERSION, &msg));
        for version in [0, PROTOCOL_MIN, SQL_FRAMES_VERSION - 1] {
            assert!(!carries(version, &msg), "{version}");
            assert!(carries(version, &goodbye()), "{version}");
        }
    }

    #[test]
    fn count_rejects_lengths_beyond_the_buffer() {
        let b = [5u8, 0, 0];
        assert!(count(&mut Decoder::new(&b), 1).is_err());
        let b = [2u8, 0, 0];
        let mut d = Decoder::new(&b);
        assert_eq!(count(&mut d, 1), Ok(2));
        assert_eq!(d.remaining(), 2);
    }
}
