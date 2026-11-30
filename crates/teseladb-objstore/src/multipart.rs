//! Storing an object as its bytes come (025 FR-063): an object that fits in one part goes whole;
//! a larger one goes as an upload in parts, each part sent as soon as it is full, so the writer of
//! a file of 256 MiB holds one part at a time. One operation is in flight at a time; each runs as
//! a [`crate::retry::Call`].

use std::fmt;

use crate::client::{Op, Reply};

/// The least size of a part but the last, as the store's API requires.
pub const MIN_PART_BYTES: usize = 5 << 20;

/// Why an upload cannot go on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadError(pub String);

impl fmt::Display for UploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UploadError {}

/// The operation in flight, and so the reply it waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    Put,
    Create,
    Part(u32),
    Complete,
}

/// An object being stored.
#[derive(Debug)]
pub struct Upload {
    key: String,
    part_bytes: usize,
    buf: Vec<u8>,
    closed: bool,
    started: bool,
    upload_id: Option<String>,
    parts: Vec<(u32, String)>,
    in_flight: Option<Expect>,
    stored: Option<String>,
    aborted: bool,
}

impl Upload {
    /// An upload of `key` in parts of `part_bytes`.
    ///
    /// # Errors
    ///
    /// [`UploadError`] for parts below [`MIN_PART_BYTES`].
    pub fn new(key: String, part_bytes: usize) -> Result<Upload, UploadError> {
        if part_bytes < MIN_PART_BYTES {
            return Err(UploadError(format!("a part takes {MIN_PART_BYTES} bytes at least")));
        }
        Ok(Upload {
            key,
            part_bytes,
            buf: Vec::new(),
            closed: false,
            started: false,
            upload_id: None,
            parts: Vec::new(),
            in_flight: None,
            stored: None,
            aborted: false,
        })
    }

    /// Adds the next bytes of the object.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// No more bytes come.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// The bytes waiting to go.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    fn take_part(&mut self) -> Vec<u8> {
        let rest = if self.buf.len() > self.part_bytes {
            self.buf.split_off(self.part_bytes)
        } else {
            Vec::new()
        };
        std::mem::replace(&mut self.buf, rest)
    }

    /// The next operation to run; `None` while one is in flight, while it waits for bytes, and
    /// once the object is stored or the upload aborted.
    pub fn next_op(&mut self) -> Option<Op> {
        if self.aborted || self.stored.is_some() || self.in_flight.is_some() {
            return None;
        }
        let key = self.key.clone();
        let (expect, op) = match &self.upload_id {
            None if self.started => return None,
            None if self.closed && self.buf.len() <= self.part_bytes => {
                (Expect::Put, Op::Put { key, body: std::mem::take(&mut self.buf) })
            }
            None if self.buf.len() > self.part_bytes => {
                self.started = true;
                (Expect::Create, Op::CreateUpload { key })
            }
            None => return None,
            Some(id) => {
                let upload_id = id.clone();
                if self.buf.len() > self.part_bytes || (self.closed && !self.buf.is_empty()) {
                    let part = u32::try_from(self.parts.len() + 1).ok()?;
                    let body = self.take_part();
                    (Expect::Part(part), Op::UploadPart { key, upload_id, part, body })
                } else if self.closed {
                    let parts = self.parts.clone();
                    (Expect::Complete, Op::CompleteUpload { key, upload_id, parts })
                } else {
                    return None;
                }
            }
        };
        self.in_flight = Some(expect);
        Some(op)
    }

    /// Takes the reply of the operation in flight.
    ///
    /// # Errors
    ///
    /// [`UploadError`] when no operation is in flight or the reply does not answer it.
    pub fn done(&mut self, reply: Reply) -> Result<(), UploadError> {
        let expect =
            self.in_flight.take().ok_or_else(|| UploadError("no operation in flight".into()))?;
        match (expect, reply) {
            (Expect::Put | Expect::Complete, Reply::Stored { etag }) => self.stored = Some(etag),
            (Expect::Create, Reply::Upload { upload_id }) => self.upload_id = Some(upload_id),
            (Expect::Part(n), Reply::Part { etag }) => self.parts.push((n, etag)),
            (expect, reply) => {
                self.in_flight = Some(expect);
                return Err(UploadError(format!("{reply:?} does not answer {expect:?}")));
            }
        }
        Ok(())
    }

    /// Gives the upload up: the operation that frees the parts already sent, when there are.
    pub fn abort(&mut self) -> Option<Op> {
        self.aborted = true;
        self.in_flight = None;
        let upload_id = self.upload_id.take()?;
        Some(Op::AbortUpload { key: self.key.clone(), upload_id })
    }

    /// The stored object's tag, once it is stored.
    #[must_use]
    pub fn stored(&self) -> Option<&str> {
        self.stored.as_deref()
    }
}
