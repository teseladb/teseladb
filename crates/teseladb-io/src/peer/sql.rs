//! The frames of the native SQL between nodes (025 FR-046, contract `exchange-frames.md`), kinds
//! `0x5A` to `0x5E`, from protocol [`SQL_FRAMES_VERSION`]: a fragment opened on the node that
//! owns a range, the batches of an exchange, the credit a receiver grants, a dynamic filter and
//! the end of a fragment or of the statement. A frame is at most [`MAX_SQL_FRAME_LEN`]; a batch
//! that does not fit (one row larger than a frame) goes as `RaftChunk` pieces of version 2, as a
//! large `Forward` does.

use teseladb_keys::Hlc;
use teseladb_types::{Bytes, DecodeError, Decoder, Encoder, NodeId};

/// The first protocol version whose nodes read the SQL frames.
pub const SQL_FRAMES_VERSION: u16 = 8;
/// The first protocol version whose nodes read keyed stages fed by other stages, with a chain, or
/// sending to another stage (025 FR-043): the frames are the same, the specification in an
/// `SqlFragment` is of its second version, which a node of 8 refuses. A coordinator opens such
/// stages only once every node of the cluster recorded this protocol.
pub const STAGE_CHAINS_VERSION: u16 = 9;
/// Largest SQL frame, header included.
pub const MAX_SQL_FRAME_LEN: usize = 1 << 20;
/// `kind` of [`SqlFrame::Fragment`].
pub const SQL_FRAGMENT_KIND: u8 = 0x5a;
/// `kind` of [`SqlFrame::Batch`].
pub const SQL_BATCH_KIND: u8 = 0x5b;
/// `kind` of [`SqlFrame::Credit`].
pub const SQL_CREDIT_KIND: u8 = 0x5c;
/// `kind` of [`SqlFrame::Filter`].
pub const SQL_FILTER_KIND: u8 = 0x5d;
/// `kind` of [`SqlFrame::End`].
pub const SQL_END_KIND: u8 = 0x5e;

/// Whether `kind` is one of the SQL frames.
pub fn is_sql_kind(kind: u8) -> bool {
    (SQL_FRAGMENT_KIND..=SQL_END_KIND).contains(&kind)
}

/// A span of keys `[start, end)`; an empty `end` is the end of the key space.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeySpan {
    /// First key.
    pub start: Vec<u8>,
    /// Key past the last one.
    pub end: Vec<u8>,
}

/// Where the output of a fragment goes: a node and one of its cores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SqlDestination {
    /// Node.
    pub node: NodeId,
    /// Core of that node.
    pub core: u16,
}

/// `0x5A`: opens a fragment on the node that receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlFragment {
    /// Statement.
    pub statement: u128,
    /// Fragment within the statement.
    pub fragment: u32,
    /// Attempt, from 1.
    pub attempt: u8,
    /// The statement's read mark.
    pub mark: Hlc,
    /// Deadline, Unix milliseconds.
    pub deadline_ms: u64,
    /// The user the receiver authorizes with its own authorization state.
    pub user: String,
    /// The user's authentication database.
    pub auth_db: String,
    /// The user's tenant.
    pub tenant: u32,
    /// The fragment's specification (a BSON document of its own).
    pub spec: Bytes,
    /// The key spans of the pieces of the first attempt, when this one is a retry.
    pub pieces: Vec<KeySpan>,
    /// The exchange its output feeds.
    pub exchange: u32,
    /// Where each partition of its output goes.
    pub outputs: Vec<SqlDestination>,
}

/// What an [`SqlBatch`] carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqlBatchBody {
    /// An encoded batch of rows.
    Rows(Bytes),
    /// The first batch a fragment sends its coordinator: its pieces with their key spans.
    Pieces(Vec<(u32, KeySpan)>),
}

/// `0x5B`: a batch of the output of a fragment or of a stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlBatch {
    /// Statement.
    pub statement: u128,
    /// Exchange.
    pub exchange: u32,
    /// Sender within the exchange.
    pub sender: u32,
    /// The partition of the next stage it goes to: two partitions of an exchange may run on one node.
    pub partition: u32,
    /// The sender's attempt.
    pub attempt: u8,
    /// Piece of the sender.
    pub piece: u32,
    /// Sequence within the piece.
    pub seq: u32,
    /// The last batch of its piece in this partition.
    pub last_of_piece: bool,
    /// The last batch of its sender in this partition.
    pub last_of_sender: bool,
    /// Rows or the list of pieces.
    pub body: SqlBatchBody,
}

/// Why a fragment or a statement ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqlEndReason {
    /// Finished.
    Done,
    /// Cancelled (`killOp`, a closed cursor, a newer attempt).
    Cancelled,
    /// Failed with an error.
    Error {
        /// The error's code.
        code: i32,
        /// Its message.
        message: String,
    },
}

/// A frame of the native SQL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqlFrame {
    /// `0x5A`, boxed: the largest frame, sent once per fragment.
    Fragment(Box<SqlFragment>),
    /// `0x5B`.
    Batch(SqlBatch),
    /// `0x5C`: the receiver grants bytes to a sender.
    Credit {
        /// Statement.
        statement: u128,
        /// Exchange.
        exchange: u32,
        /// Sender.
        sender: u32,
        /// The partition whose receiver grants them.
        partition: u32,
        /// The attempt of the sender they are for.
        attempt: u8,
        /// Bytes granted.
        bytes: u32,
    },
    /// `0x5D`: a dynamic filter for the fragments still reading.
    Filter {
        /// Statement.
        statement: u128,
        /// Fragment.
        fragment: u32,
        /// Column it filters.
        column: String,
        /// The bound or the list of values, encoded.
        filter: Bytes,
    },
    /// `0x5E`: the end of a fragment (`None`: of every fragment of the statement).
    End {
        /// Statement.
        statement: u128,
        /// Fragment, or all of them.
        fragment: Option<u32>,
        /// Why.
        reason: SqlEndReason,
        /// The counters of `EXPLAIN ANALYZE`, encoded.
        counters: Bytes,
    },
}

/// Bytes each element of a list takes at least: a piece number and two empty keys.
const MIN_PIECE: usize = 4 + 2;
/// A span: two empty keys.
const MIN_SPAN: usize = 2;
/// A destination: node and core.
const MIN_DESTINATION: usize = 8 + 2;
/// Reason codes of [`SqlEndReason`].
const END_DONE: u8 = 0;
const END_CANCELLED: u8 = 1;
const END_ERROR: u8 = 2;
/// Tags of [`SqlBatchBody`].
const BODY_ROWS: u8 = 0;
const BODY_PIECES: u8 = 1;

impl SqlFrame {
    /// `kind` of the frame.
    pub fn kind(&self) -> u8 {
        match self {
            SqlFrame::Fragment(_) => SQL_FRAGMENT_KIND,
            SqlFrame::Batch(_) => SQL_BATCH_KIND,
            SqlFrame::Credit { .. } => SQL_CREDIT_KIND,
            SqlFrame::Filter { .. } => SQL_FILTER_KIND,
            SqlFrame::End { .. } => SQL_END_KIND,
        }
    }

    pub(super) fn encode(&self, e: &mut Encoder) {
        match self {
            SqlFrame::Fragment(f) => {
                e.u128(f.statement).u32(f.fragment).u8(f.attempt);
                e.u64(f.mark.physical).u32(f.mark.logical).u64(f.deadline_ms);
                e.str(&f.user).str(&f.auth_db).u32(f.tenant).bytes(&f.spec);
                e.var(f.pieces.len() as u64);
                for s in &f.pieces {
                    span(e, s);
                }
                e.u32(f.exchange).var(f.outputs.len() as u64);
                for o in &f.outputs {
                    e.u64(o.node.0).u16(o.core);
                }
            }
            SqlFrame::Batch(b) => {
                e.u128(b.statement).u32(b.exchange).u32(b.sender).u32(b.partition).u8(b.attempt);
                e.u32(b.piece).u32(b.seq).bool(b.last_of_piece).bool(b.last_of_sender);
                match &b.body {
                    SqlBatchBody::Rows(rows) => {
                        e.u8(BODY_ROWS).bytes(rows);
                    }
                    SqlBatchBody::Pieces(pieces) => {
                        e.u8(BODY_PIECES).var(pieces.len() as u64);
                        for (n, s) in pieces {
                            e.u32(*n);
                            span(e, s);
                        }
                    }
                }
            }
            SqlFrame::Credit { statement, exchange, sender, partition, attempt, bytes } => {
                e.u128(*statement).u32(*exchange).u32(*sender).u32(*partition);
                e.u8(*attempt).u32(*bytes);
            }
            SqlFrame::Filter { statement, fragment, column, filter } => {
                e.u128(*statement).u32(*fragment).str(column).bytes(filter);
            }
            SqlFrame::End { statement, fragment, reason, counters } => {
                e.u128(*statement);
                match fragment {
                    None => e.bool(false),
                    Some(f) => e.bool(true).u32(*f),
                };
                match reason {
                    SqlEndReason::Done => e.u8(END_DONE),
                    SqlEndReason::Cancelled => e.u8(END_CANCELLED),
                    SqlEndReason::Error { code, message } => {
                        e.u8(END_ERROR).i64(i64::from(*code)).str(message)
                    }
                };
                e.bytes(counters);
            }
        }
    }

    pub(super) fn decode(kind: u8, d: &mut Decoder<'_>) -> Result<SqlFrame, DecodeError> {
        Ok(match kind {
            SQL_FRAGMENT_KIND => {
                let (statement, fragment, attempt) = (d.u128()?, d.u32()?, d.u8()?);
                let mark = Hlc { physical: d.u64()?, logical: d.u32()? };
                let deadline_ms = d.u64()?;
                let (user, auth_db) = (d.str()?.to_owned(), d.str()?.to_owned());
                let (tenant, spec) = (d.u32()?, Bytes::copy_from_slice(d.bytes()?));
                let n = super::count(d, MIN_SPAN)?;
                let mut pieces = Vec::with_capacity(n);
                for _ in 0..n {
                    pieces.push(read_span(d)?);
                }
                let exchange = d.u32()?;
                let n = super::count(d, MIN_DESTINATION)?;
                let mut outputs = Vec::with_capacity(n);
                for _ in 0..n {
                    outputs.push(SqlDestination { node: NodeId(d.u64()?), core: d.u16()? });
                }
                SqlFrame::Fragment(Box::new(SqlFragment {
                    statement,
                    fragment,
                    attempt,
                    mark,
                    deadline_ms,
                    user,
                    auth_db,
                    tenant,
                    spec,
                    pieces,
                    exchange,
                    outputs,
                }))
            }
            SQL_BATCH_KIND => {
                let (statement, exchange, sender, partition, attempt) =
                    (d.u128()?, d.u32()?, d.u32()?, d.u32()?, d.u8()?);
                let (piece, seq) = (d.u32()?, d.u32()?);
                let (last_of_piece, last_of_sender) = (d.bool()?, d.bool()?);
                let at = d.position();
                let body = match d.u8()? {
                    BODY_ROWS => SqlBatchBody::Rows(Bytes::copy_from_slice(d.bytes()?)),
                    BODY_PIECES => {
                        let n = super::count(d, MIN_PIECE)?;
                        let mut pieces = Vec::with_capacity(n);
                        for _ in 0..n {
                            pieces.push((d.u32()?, read_span(d)?));
                        }
                        SqlBatchBody::Pieces(pieces)
                    }
                    _ => return Err(DecodeError::InvalidValue { offset: at }),
                };
                SqlFrame::Batch(SqlBatch {
                    statement,
                    exchange,
                    sender,
                    partition,
                    attempt,
                    piece,
                    seq,
                    last_of_piece,
                    last_of_sender,
                    body,
                })
            }
            SQL_CREDIT_KIND => SqlFrame::Credit {
                statement: d.u128()?,
                exchange: d.u32()?,
                sender: d.u32()?,
                partition: d.u32()?,
                attempt: d.u8()?,
                bytes: d.u32()?,
            },
            SQL_FILTER_KIND => SqlFrame::Filter {
                statement: d.u128()?,
                fragment: d.u32()?,
                column: d.str()?.to_owned(),
                filter: Bytes::copy_from_slice(d.bytes()?),
            },
            SQL_END_KIND => {
                let statement = d.u128()?;
                let fragment = if d.bool()? { Some(d.u32()?) } else { None };
                let at = d.position();
                let reason = match d.u8()? {
                    END_DONE => SqlEndReason::Done,
                    END_CANCELLED => SqlEndReason::Cancelled,
                    END_ERROR => {
                        let at = d.position();
                        let code = i32::try_from(d.i64()?)
                            .map_err(|_| DecodeError::InvalidValue { offset: at })?;
                        SqlEndReason::Error { code, message: d.str()?.to_owned() }
                    }
                    _ => return Err(DecodeError::InvalidValue { offset: at }),
                };
                SqlFrame::End {
                    statement,
                    fragment,
                    reason,
                    counters: Bytes::copy_from_slice(d.bytes()?),
                }
            }
            _ => return Err(DecodeError::InvalidValue { offset: 0 }),
        })
    }
}

fn span(e: &mut Encoder, s: &KeySpan) {
    e.bytes(&s.start).bytes(&s.end);
}

fn read_span(d: &mut Decoder<'_>) -> Result<KeySpan, DecodeError> {
    Ok(KeySpan { start: d.bytes()?.to_vec(), end: d.bytes()?.to_vec() })
}
