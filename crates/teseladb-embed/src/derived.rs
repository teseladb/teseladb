//! The derived writes that carry the vectors of levels 2 and 3 through the range's log (026
//! FR-065, FR-067, FR-069, FR-070): the body of the range's `DerivedWrite` command (kind 30), format 9 of
//! `range-commands.md` of 005, in the little-endian codec of the commands.
//!
//! The body is the search index (u64) and the version of its definition (u64), the document's key
//! with its length, the document's version (its commit mark, 12 bytes), the SHA-256 of the
//! embedded value, the first ordinal of the command (u32) and whether it is the last of its
//! version, the bytes of the derived writes of the version it replaces (u64, only in the first
//! command of a version), and then a byte that says what follows: passages, terms, a copy or «no
//! vector» with its reason. A passage's vector has the index's dimensions and carries no length, so decoding
//! takes them from the index's definition.

pub use teseladb_keys::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder};

/// Most bytes of passages one command carries (026 FR-067): a version with more goes in
/// several commands in a row.
pub const MAX_PASSAGE_BYTES: usize = 1 << 20;

/// The version of a search index's first definition: the catalog creates the index with it and
/// adds one with each change (009 `updateSearchIndex`). The derived writes a range applied before
/// it noted any build of an index still at this version can only be of this definition.
pub const FIRST_DEFINITION: u64 = 0;

/// Content byte: passages with their vectors.
pub const CONTENT_PASSAGES: u8 = 0;
/// Content byte: passages with their terms, of an `autoEmbedSparse` field.
pub const CONTENT_TERMS: u8 = 1;
/// Content byte: a copy of the vectors of an earlier version.
pub const CONTENT_COPY: u8 = 2;
/// Content byte: the version stays without vector.
pub const CONTENT_NONE: u8 = 3;

/// Bytes of a passage before its vector: ordinal, start and end.
const PASSAGE_HEAD: usize = 12;

/// Why a version stays without vector (026 FR-068, FR-069).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reason {
    /// The provider rejects the text.
    Rejected = 1,
    /// The encoder failed with the text.
    EncoderFailed = 2,
    /// The vector has a value that is not a finite number.
    NotFinite = 3,
    /// The version was replaced and its successor is already under the range's GC threshold: no
    /// read reaches a mark between the two.
    Replaced = 4,
    /// The version is a deletion, or has no text in the index's fields: it has no vectors and only
    /// carries the retired bytes of the version before it (026 FR-066).
    Deleted = 5,
}

impl Reason {
    fn of(byte: u8) -> Option<Reason> {
        match byte {
            1 => Some(Reason::Rejected),
            2 => Some(Reason::EncoderFailed),
            3 => Some(Reason::NotFinite),
            4 => Some(Reason::Replaced),
            5 => Some(Reason::Deleted),
            _ => None,
        }
    }
}

/// A passage with its vector.
#[derive(Clone, Debug, PartialEq)]
pub struct Passage {
    /// Its ordinal in the version.
    pub ordinal: u32,
    /// Its first byte within the field's value.
    pub start: u32,
    /// The byte after its last one.
    pub end: u32,
    /// Its vector, with the index's dimensions.
    pub vector: Vec<f32>,
}

/// A passage of an `autoEmbedSparse` field with its terms and weights.
#[derive(Clone, Debug, PartialEq)]
pub struct TermPassage {
    /// Its ordinal in the version.
    pub ordinal: u32,
    /// Its first byte within the field's value.
    pub start: u32,
    /// The byte after its last one.
    pub end: u32,
    /// Its terms with their weights.
    pub terms: Vec<(String, f32)>,
}

/// What a derived write carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    /// Passages with their vectors.
    Passages(Vec<Passage>),
    /// Passages with their terms.
    Terms(Vec<TermPassage>),
    /// The vectors of the version at this mark, whose embedded value has the same digest.
    Copy(Hlc),
    /// No vector, with its reason.
    NoVector(Reason),
}

/// What every command of a version shares: the index, its definition, the document and the
/// digest of its embedded value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The search index.
    pub index: u64,
    /// The version of the index's definition.
    pub definition: u64,
    /// The document's key.
    pub document: Vec<u8>,
    /// The document's version: its commit mark.
    pub version: Hlc,
    /// The SHA-256 of the embedded value ([`digest`]).
    pub digest: [u8; 32],
}

impl Header {
    fn encode(&self, e: &mut Encoder) {
        e.u64(self.index).u64(self.definition).bytes(&self.document);
        put_hlc(e, self.version);
        e.raw(&self.digest);
    }

    fn read(d: &mut Decoder<'_>) -> Result<Header, DecodeError> {
        let index = d.u64()?;
        let definition = d.u64()?;
        let document = d.bytes()?.to_vec();
        let version = get_hlc(d)?;
        let digest = d.raw(32)?.try_into().expect("32 bytes");
        Ok(Header { index, definition, document, version, digest })
    }

    /// The header, first ordinal and last flag of an encoded body, without reading its content:
    /// what applying needs before it knows the index's dimensions.
    pub fn decode(body: &[u8]) -> Result<(Header, u32, bool), DerivedError> {
        let mut d = Decoder::new(body);
        let header = Header::read(&mut d)?;
        Ok((header, d.u32()?, d.bool()?))
    }
}

/// The body of one `DerivedWrite` command.
#[derive(Clone, Debug, PartialEq)]
pub struct DerivedWrite {
    /// The index, document, version and digest.
    pub header: Header,
    /// The ordinal of the command's first passage (0 for a copy or «no vector»).
    pub first: u32,
    /// Whether it is the last command of its version.
    pub last: bool,
    /// The bytes the derived writes of the version it replaces take, which the leader read before
    /// proposing it: the replica takes them off `storageBytes` once the mark passes this version.
    /// Only the first command of a version carries them; the others, 0.
    pub retired: u64,
    /// What it carries.
    pub content: Content,
}

/// A body that is not a derived write, or a version that cannot be one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DerivedError {
    /// The codec failed: cut short, bytes left over, a flag that is not 0 or 1.
    Decode(DecodeError),
    /// An unknown content byte.
    Content(u8),
    /// A reason out of 1 to 5.
    Reason(u8),
    /// A vector whose dimensions are not the index's.
    Dimensions {
        /// The index's.
        expected: usize,
        /// The vector's.
        got: usize,
    },
}

impl From<DecodeError> for DerivedError {
    fn from(e: DecodeError) -> DerivedError {
        DerivedError::Decode(e)
    }
}

impl std::fmt::Display for DerivedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DerivedError::Decode(e) => write!(f, "derived write: {e}"),
            DerivedError::Content(b) => write!(f, "derived write: unknown content {b}"),
            DerivedError::Reason(b) => write!(f, "derived write: unknown reason {b}"),
            DerivedError::Dimensions { expected, got } => {
                write!(f, "derived write: a vector of {got} dimensions for an index of {expected}")
            }
        }
    }
}

impl std::error::Error for DerivedError {}

impl DerivedWrite {
    /// The copy of the vectors of version `from`, whose embedded value has the same digest, with
    /// the `retired` bytes of the version it replaces.
    pub fn copy(header: Header, from: Hlc, retired: u64) -> DerivedWrite {
        DerivedWrite { header, first: 0, last: true, retired, content: Content::Copy(from) }
    }

    /// The version stays without vector for `reason`, with the `retired` bytes of the version it
    /// replaces.
    pub fn no_vector(header: Header, reason: Reason, retired: u64) -> DerivedWrite {
        DerivedWrite { header, first: 0, last: true, retired, content: Content::NoVector(reason) }
    }

    /// The command's body.
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        self.header.encode(&mut e);
        e.u32(self.first).bool(self.last).u64(self.retired);
        match &self.content {
            Content::Passages(passages) => {
                e.u8(CONTENT_PASSAGES).var(passages.len() as u64);
                for p in passages {
                    e.u32(p.ordinal).u32(p.start).u32(p.end);
                    for x in &p.vector {
                        e.u32(x.to_bits());
                    }
                }
            }
            Content::Terms(passages) => {
                e.u8(CONTENT_TERMS).var(passages.len() as u64);
                for p in passages {
                    e.u32(p.ordinal).u32(p.start).u32(p.end).var(p.terms.len() as u64);
                    for (term, weight) in &p.terms {
                        e.str(term).u32(weight.to_bits());
                    }
                }
            }
            Content::Copy(from) => {
                e.u8(CONTENT_COPY);
                put_hlc(&mut e, *from);
            }
            Content::NoVector(reason) => {
                e.u8(CONTENT_NONE).u8(*reason as u8);
            }
        }
        e.finish()
    }

    /// A command's body, whose vectors have `dims` dimensions: the index's.
    pub fn decode(body: &[u8], dims: usize) -> Result<DerivedWrite, DerivedError> {
        let mut d = Decoder::new(body);
        let header = Header::read(&mut d)?;
        let first = d.u32()?;
        let last = d.bool()?;
        let retired = d.u64()?;
        let content = match d.u8()? {
            CONTENT_PASSAGES => Content::Passages(read_passages(&mut d, dims)?),
            CONTENT_TERMS => Content::Terms(read_terms(&mut d)?),
            CONTENT_COPY => Content::Copy(get_hlc(&mut d)?),
            CONTENT_NONE => {
                let byte = d.u8()?;
                Content::NoVector(Reason::of(byte).ok_or(DerivedError::Reason(byte))?)
            }
            other => return Err(DerivedError::Content(other)),
        };
        d.finish()?;
        Ok(DerivedWrite { header, first, last, retired, content })
    }
}

/// The commands of a version's `passages`, in order, each with at most [`MAX_PASSAGE_BYTES`] of
/// passages (at least one passage each) and the last one flagged; one command without passages
/// when there are none. The first carries the `retired` bytes. Every vector must have the
/// index's `dims`.
pub fn cut_version(
    header: &Header,
    dims: usize,
    passages: Vec<Passage>,
    retired: u64,
) -> Result<Vec<DerivedWrite>, DerivedError> {
    cut_at(header, dims, passages, retired, MAX_PASSAGE_BYTES)
}

/// [`cut_version`] with commands of at most `max` bytes of passages.
fn cut_at(
    header: &Header,
    dims: usize,
    passages: Vec<Passage>,
    retired: u64,
    max: usize,
) -> Result<Vec<DerivedWrite>, DerivedError> {
    if let Some(p) = passages.iter().find(|p| p.vector.len() != dims) {
        return Err(DerivedError::Dimensions { expected: dims, got: p.vector.len() });
    }
    let per = PASSAGE_HEAD + 4 * dims;
    let fit = (max / per).max(1);
    let mut commands = Vec::with_capacity(passages.len().div_ceil(fit).max(1));
    let mut rest = passages.into_iter().peekable();
    loop {
        let chunk: Vec<Passage> = rest.by_ref().take(fit).collect();
        let first = chunk.first().map_or(0, |p| p.ordinal);
        let last = rest.peek().is_none();
        let retired = if commands.is_empty() { retired } else { 0 };
        commands.push(DerivedWrite {
            header: header.clone(),
            first,
            last,
            retired,
            content: Content::Passages(chunk),
        });
        if last {
            return Ok(commands);
        }
    }
}

/// The digest of an embedded value: its SHA-256, which tells a new version whose value did not
/// change, whose vectors a copy reuses (026 FR-070).
pub fn digest(value: &[u8]) -> [u8; 32] {
    teseladb_hash::sha256(value)
}

fn read_passages(d: &mut Decoder<'_>, dims: usize) -> Result<Vec<Passage>, DerivedError> {
    let n = d.var()?;
    // Each passage takes at least its head and vector: a count beyond what is left is refused
    // before anything is reserved.
    let per = PASSAGE_HEAD + 4 * dims;
    let n = bounded(d, n, per)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let (ordinal, start, end) = (d.u32()?, d.u32()?, d.u32()?);
        let mut vector = Vec::with_capacity(dims);
        for _ in 0..dims {
            vector.push(f32::from_bits(d.u32()?));
        }
        out.push(Passage { ordinal, start, end, vector });
    }
    Ok(out)
}

fn read_terms(d: &mut Decoder<'_>) -> Result<Vec<TermPassage>, DerivedError> {
    let n = d.var()?;
    let n = bounded(d, n, PASSAGE_HEAD + 1)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let (ordinal, start, end) = (d.u32()?, d.u32()?, d.u32()?);
        let count = d.var()?;
        // A term takes at least its length byte and its weight.
        let count = bounded(d, count, 5)?;
        let mut terms = Vec::with_capacity(count);
        for _ in 0..count {
            let term = d.str()?.to_string();
            terms.push((term, f32::from_bits(d.u32()?)));
        }
        out.push(TermPassage { ordinal, start, end, terms });
    }
    Ok(out)
}

/// `n` items of at least `each` bytes, if what is left of `d` holds them.
fn bounded(d: &Decoder<'_>, n: u64, each: usize) -> Result<usize, DerivedError> {
    let left = d.remaining() / each.max(1);
    match usize::try_from(n) {
        Ok(n) if n <= left => Ok(n),
        _ => Err(DerivedError::Decode(DecodeError::InvalidValue { offset: d.position() })),
    }
}

fn put_hlc(e: &mut Encoder, ts: Hlc) {
    e.u64(ts.physical).u32(ts.logical);
}

fn get_hlc(d: &mut Decoder<'_>) -> Result<Hlc, DecodeError> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
