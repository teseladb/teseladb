//! The frames of embedding on another node (026 FR-083, `peer-frames.md` of 007), kind `0x5F`, from protocol
//! [`INFER_FRAMES_VERSION`]: a leader or a coordinator without inference threads sends the texts to a node tagged
//! `workload=inference` (`InferRequest`, subtype 0) and gets back, per text and with its index, the vector or why the
//! text has none, or the refusal of the whole request (`InferResponse`, subtype 1). A frame is at most
//! [`MAX_INFER_FRAME_LEN`] with its header, the size of a portion of `loadEmbeddingModel`: the sender puts in a
//! request the texts that fit and whose vectors fit in the answer ([`request_bound`], [`request_text_bound`],
//! [`RESPONSE_BOUND`], [`response_text_bound`]); whoever receives a larger one closes the connection.

use teseladb_types::{DecodeError, Decoder, Encoder};

use super::{HEADER_LEN, count};

/// The first protocol version whose nodes read the inference frames.
pub const INFER_FRAMES_VERSION: u16 = 11;
/// Largest inference frame, header included.
pub const MAX_INFER_FRAME_LEN: usize = 4 << 20;
/// `kind` of both inference frames.
pub const INFER_KIND: u8 = 0x5f;
/// The version of the frames' bodies.
const BODY_VERSION: u8 = 1;
/// Subtype of [`InferFrame::Request`].
const REQUEST: u8 = 0;
/// Subtype of [`InferFrame::Response`].
const RESPONSE: u8 = 1;
/// The longest reason of a text without a vector an answer carries, in bytes: a longer one is cut.
pub const REASON_MAX: usize = 1024;
/// Most bytes of an unsigned LEB128 integer.
const VAR_MAX: usize = 10;
/// Bit of [`InferText`]'s flags: the text was cut to the model's maximum length.
const TRUNCATED: u8 = 1;
/// Bit of [`InferText`]'s flags: a vector follows.
const VECTOR: u8 = 2;

/// Queries or documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferMode {
    /// The texts of a query.
    Query,
    /// The texts of documents.
    Document,
}

/// `InferRequest`: the texts to embed with a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferRequest {
    /// The request's number on the sender, which its answer carries.
    pub req: u64,
    /// The model's name.
    pub model: String,
    /// The model's version.
    pub version: u32,
    /// The SHA-256 of the model file.
    pub sha256: [u8; 32],
    /// Queries or documents.
    pub mode: InferMode,
    /// The dimensions of the vectors; 0 takes the model's.
    pub dimensions: u32,
    /// The texts.
    pub texts: Vec<String>,
}

/// One text of an answer. Two are equal when their vectors have the same bits, so a frame equals itself also with a
/// value that is not a number.
#[derive(Clone, Debug)]
pub struct InferText {
    /// Its position in the request.
    pub index: u32,
    /// Its tokens, the special ones included.
    pub tokens: u32,
    /// Whether it was cut to the model's maximum length.
    pub truncated: bool,
    /// Its vector in float32, or why it has none.
    pub result: Result<Vec<f32>, String>,
}

impl PartialEq for InferText {
    fn eq(&self, other: &InferText) -> bool {
        let same = match (&self.result, &other.result) {
            (Ok(a), Ok(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
            }
            (Err(a), Err(b)) => a == b,
            _ => false,
        };
        same && (self.index, self.tokens, self.truncated)
            == (other.index, other.tokens, other.truncated)
    }
}

impl Eq for InferText {}

/// Why a node refused a whole request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferRefusal {
    /// It does not hold the model prepared.
    NoModel,
    /// It runs no inference threads or their queue is full.
    Busy,
}

/// What an answer carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InferReply {
    /// The texts, each with its index.
    Texts(Vec<InferText>),
    /// The refusal of the whole request.
    Refused(InferRefusal),
}

/// `InferResponse`: the answer to a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferResponse {
    /// The request's number.
    pub req: u64,
    /// The texts or the refusal.
    pub reply: InferReply,
}

/// A frame of kind `0x5F`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InferFrame {
    /// Subtype 0.
    Request(InferRequest),
    /// Subtype 1.
    Response(InferResponse),
}

/// Bytes of `n` in LEB128.
fn var_len(n: usize) -> usize {
    let bits = usize::BITS - n.leading_zeros();
    (bits as usize).div_ceil(7).max(1)
}

/// The bytes of a request of `model` without its texts, header included, at most.
#[must_use]
pub fn request_bound(model: &str) -> usize {
    HEADER_LEN + 2 + 8 + var_len(model.len()) + model.len() + 4 + 32 + 1 + 4 + VAR_MAX
}

/// The bytes `text` adds to a request.
#[must_use]
pub fn request_text_bound(text: &str) -> usize {
    var_len(text.len()) + text.len()
}

/// The bytes of an answer without its texts, header included, at most.
pub const RESPONSE_BOUND: usize = HEADER_LEN + 2 + 8 + 1 + VAR_MAX;

/// The bytes one text with vectors of `dimensions` adds to an answer, at most: its vector or its reason.
#[must_use]
pub fn response_text_bound(dimensions: u32) -> usize {
    let vector = VAR_MAX + 4 * dimensions as usize;
    let reason = VAR_MAX + REASON_MAX;
    VAR_MAX + 1 + VAR_MAX + vector.max(reason)
}

/// `reason` cut to [`REASON_MAX`] bytes, at a character's boundary.
fn cut(reason: &str) -> &str {
    if reason.len() <= REASON_MAX {
        return reason;
    }
    let mut end = REASON_MAX;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    &reason[..end]
}

impl InferFrame {
    pub(super) fn encode(&self, e: &mut Encoder) {
        e.u8(BODY_VERSION);
        match self {
            InferFrame::Request(r) => {
                e.u8(REQUEST).u64(r.req).str(&r.model).u32(r.version).raw(&r.sha256);
                e.u8(match r.mode {
                    InferMode::Query => 0,
                    InferMode::Document => 1,
                });
                e.u32(r.dimensions).var(r.texts.len() as u64);
                for t in &r.texts {
                    e.str(t);
                }
            }
            InferFrame::Response(r) => {
                e.u8(RESPONSE).u64(r.req);
                match &r.reply {
                    InferReply::Texts(texts) => {
                        e.u8(0).var(texts.len() as u64);
                        texts.iter().for_each(|t| encode_text(t, e));
                    }
                    InferReply::Refused(why) => {
                        e.u8(1).u8(match why {
                            InferRefusal::NoModel => 0,
                            InferRefusal::Busy => 1,
                        });
                    }
                }
            }
        }
    }

    pub(super) fn decode(d: &mut Decoder<'_>) -> Result<InferFrame, DecodeError> {
        let at = d.position();
        if d.u8()? != BODY_VERSION {
            return Err(DecodeError::InvalidValue { offset: at });
        }
        let at = d.position();
        match d.u8()? {
            REQUEST => decode_request(d).map(InferFrame::Request),
            RESPONSE => decode_response(d).map(InferFrame::Response),
            _ => Err(DecodeError::InvalidValue { offset: at }),
        }
    }
}

fn encode_text(t: &InferText, e: &mut Encoder) {
    let flags = u8::from(t.truncated) * TRUNCATED + u8::from(t.result.is_ok()) * VECTOR;
    e.var(u64::from(t.index)).u8(flags).var(u64::from(t.tokens));
    match &t.result {
        Ok(v) => {
            e.var(v.len() as u64);
            v.iter().for_each(|x| {
                e.raw(&x.to_le_bytes());
            });
        }
        Err(why) => {
            e.str(cut(why));
        }
    }
}

fn decode_request(d: &mut Decoder<'_>) -> Result<InferRequest, DecodeError> {
    let req = d.u64()?;
    let model = d.str()?.to_owned();
    let version = d.u32()?;
    let sha256 = super::array::<32>(d)?;
    let at = d.position();
    let mode = match d.u8()? {
        0 => InferMode::Query,
        1 => InferMode::Document,
        _ => return Err(DecodeError::InvalidValue { offset: at }),
    };
    let dimensions = d.u32()?;
    let n = count(d, 1)?;
    let texts = (0..n).map(|_| d.str().map(str::to_owned)).collect::<Result<_, _>>()?;
    Ok(InferRequest { req, model, version, sha256, mode, dimensions, texts })
}

fn decode_response(d: &mut Decoder<'_>) -> Result<InferResponse, DecodeError> {
    let req = d.u64()?;
    let at = d.position();
    let reply = match d.u8()? {
        0 => {
            let n = count(d, 3)?;
            InferReply::Texts((0..n).map(|_| decode_text(d)).collect::<Result<_, _>>()?)
        }
        1 => {
            let at = d.position();
            InferReply::Refused(match d.u8()? {
                0 => InferRefusal::NoModel,
                1 => InferRefusal::Busy,
                _ => return Err(DecodeError::InvalidValue { offset: at }),
            })
        }
        _ => return Err(DecodeError::InvalidValue { offset: at }),
    };
    Ok(InferResponse { req, reply })
}

fn decode_text(d: &mut Decoder<'_>) -> Result<InferText, DecodeError> {
    let at = d.position();
    let index = u32::try_from(d.var()?).map_err(|_| DecodeError::InvalidValue { offset: at })?;
    let at = d.position();
    let flags = d.u8()?;
    if flags & !(TRUNCATED | VECTOR) != 0 {
        return Err(DecodeError::InvalidValue { offset: at });
    }
    let at = d.position();
    let tokens = u32::try_from(d.var()?).map_err(|_| DecodeError::InvalidValue { offset: at })?;
    let result = if flags & VECTOR != 0 {
        let n = count(d, 4)?;
        let raw = d.raw(n * 4)?;
        Ok(raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
    } else {
        Err(d.str()?.to_owned())
    };
    Ok(InferText { index, tokens, truncated: flags & TRUNCATED != 0, result })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn frames() -> Vec<InferFrame> {
        vec![
            InferFrame::Request(InferRequest {
                req: 9,
                model: "acme/graph".to_owned(),
                version: 2,
                sha256: [3; 32],
                mode: InferMode::Query,
                dimensions: 0,
                texts: vec!["gato".to_owned(), String::new(), "ñandú".to_owned()],
            }),
            InferFrame::Response(InferResponse {
                req: 9,
                reply: InferReply::Texts(vec![
                    InferText {
                        index: 0,
                        tokens: 4,
                        truncated: true,
                        result: Ok(vec![0.25, -1.0]),
                    },
                    InferText {
                        index: 2,
                        tokens: 0,
                        truncated: false,
                        result: Err("NaN".to_owned()),
                    },
                ]),
            }),
            InferFrame::Response(InferResponse {
                req: 1,
                reply: InferReply::Refused(InferRefusal::NoModel),
            }),
            InferFrame::Response(InferResponse {
                req: 2,
                reply: InferReply::Refused(InferRefusal::Busy),
            }),
        ]
    }

    #[test]
    fn every_inference_frame_reads_as_it_was_written() {
        for f in frames() {
            let mut e = Encoder::new();
            f.encode(&mut e);
            let bytes = e.finish();
            let mut d = Decoder::new(&bytes);
            assert_eq!(InferFrame::decode(&mut d), Ok(f));
            assert_eq!(d.remaining(), 0);
        }
    }

    #[test]
    fn damaged_inference_frames_give_an_error_or_a_frame_never_a_panic() {
        for f in frames() {
            let mut e = Encoder::new();
            f.encode(&mut e);
            let bytes = e.finish();
            for cut_at in 0..bytes.len() {
                let mut d = Decoder::new(&bytes[..cut_at]);
                assert!(InferFrame::decode(&mut d).is_err(), "cut at {cut_at}");
            }
            for at in 0..bytes.len() {
                for flip in [1u8, 0x80, 0xff] {
                    let mut b = bytes.clone();
                    b[at] ^= flip;
                    let _ = InferFrame::decode(&mut Decoder::new(&b));
                }
            }
        }
    }

    #[test]
    fn the_bounds_cover_what_is_written() {
        let model = "acme/graph";
        let texts: Vec<String> =
            ["", "a", &"b".repeat(300)].iter().map(|s| (*s).to_owned()).collect();
        let r = InferRequest {
            req: u64::MAX,
            model: model.to_owned(),
            version: u32::MAX,
            sha256: [0; 32],
            mode: InferMode::Document,
            dimensions: u32::MAX,
            texts: texts.clone(),
        };
        let mut e = Encoder::new();
        InferFrame::Request(r).encode(&mut e);
        let bound =
            request_bound(model) + texts.iter().map(|t| request_text_bound(t)).sum::<usize>();
        assert!(HEADER_LEN + e.finish().len() <= bound);
        let long = InferText {
            index: u32::MAX,
            tokens: u32::MAX,
            truncated: true,
            result: Err("é".repeat(5_000)),
        };
        let vector = InferText {
            index: u32::MAX,
            tokens: u32::MAX,
            truncated: true,
            result: Ok(vec![1.0; 384]),
        };
        let mut e = Encoder::new();
        let reply = InferReply::Texts(vec![long, vector]);
        InferFrame::Response(InferResponse { req: u64::MAX, reply }).encode(&mut e);
        assert!(HEADER_LEN + e.finish().len() <= RESPONSE_BOUND + 2 * response_text_bound(384));
        assert_eq!(cut(&"é".repeat(5_000)).len(), REASON_MAX);
    }
}
