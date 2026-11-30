//! The writer of a file by row groups (025 FR-062): it does no I/O and hands the bytes of the file in parts
//! of at least a given size, the parts of a multipart upload to the object store.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::rc::Rc;

use crate::bytes::Bytes;
use crate::format::errors::Result;
use crate::format::file::metadata::ParquetMetaData;
use crate::format::file::properties::WriterPropertiesPtr;
use crate::format::file::writer::{SerializedFileWriter, SerializedRowGroupWriter};
use crate::format::schema::types::TypePtr;

/// The bytes written and not handed yet, shared by the writer and the sink the format writes into.
#[derive(Debug, Default)]
struct Pending {
    /// Parts of at least the part size, ready to hand.
    ready: VecDeque<Bytes>,
    /// The part being filled.
    current: Vec<u8>,
}

/// The sink of the format's writer: it cuts what it is given into parts.
#[derive(Debug)]
pub struct PartSink {
    pending: Rc<RefCell<Pending>>,
    part_bytes: usize,
}

impl Write for PartSink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut pending = self.pending.borrow_mut();
        pending.current.extend_from_slice(data);
        if pending.current.len() >= self.part_bytes {
            let part = std::mem::replace(&mut pending.current, Vec::with_capacity(self.part_bytes));
            pending.ready.push_back(Bytes::from(part));
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The writer of one file: row groups go in with [`Writer::next_row_group`], parts come out with
/// [`Writer::take_parts`], and [`Writer::finish`] gives the last part and the file's metadata.
pub struct Writer {
    inner: SerializedFileWriter<PartSink>,
    pending: Rc<RefCell<Pending>>,
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer").finish_non_exhaustive()
    }
}

impl Writer {
    /// A writer of a file of `schema` written with `properties`, handing parts of at least `part_bytes`
    /// (the last one may be shorter).
    ///
    /// # Errors
    ///
    /// When the schema is not a group, or the properties do not fit it.
    pub fn new(
        schema: TypePtr,
        properties: WriterPropertiesPtr,
        part_bytes: usize,
    ) -> Result<Self> {
        let pending = Rc::new(RefCell::new(Pending::default()));
        let parts = PartSink { pending: Rc::clone(&pending), part_bytes: part_bytes.max(1) };
        let inner = SerializedFileWriter::new(parts, schema, properties)?;
        Ok(Self { inner, pending })
    }

    /// The writer of the next row group; it must be closed before the next one.
    ///
    /// # Errors
    ///
    /// When the previous row group was not closed.
    pub fn next_row_group(&mut self) -> Result<SerializedRowGroupWriter<'_, PartSink>> {
        self.inner.next_row_group()
    }

    /// The parts filled so far, in order: each at least the part size.
    pub fn take_parts(&mut self) -> Vec<Bytes> {
        self.pending.borrow_mut().ready.drain(..).collect()
    }

    /// Writes the footer; returns the parts not taken yet, the last one possibly shorter, and the metadata.
    ///
    /// # Errors
    ///
    /// When a row group was left open.
    pub fn finish(mut self) -> Result<(Vec<Bytes>, ParquetMetaData)> {
        self.inner.flush()?;
        let metadata = self.inner.close()?;
        let mut pending = self.pending.borrow_mut();
        let mut parts: Vec<Bytes> = pending.ready.drain(..).collect();
        if !pending.current.is_empty() {
            parts.push(Bytes::from(std::mem::take(&mut pending.current)));
        }
        Ok((parts, metadata))
    }
}
