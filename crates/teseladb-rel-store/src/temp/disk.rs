//! The disk of the node, as a session uses it for what does not fit in its memory.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::{SqlError, SqlResult};

/// The bytes that are read and written together.
pub const BLOCK: usize = 8192;

/// A file of the session. It is removed when it is dropped.
pub trait DiskFile {
    /// Writes some bytes at a place, which may be past the end.
    fn write(&mut self, at: u64, bytes: &[u8]) -> SqlResult<()>;
    /// Fills `into` with the bytes at a place that was written.
    fn read(&mut self, at: u64, into: &mut [u8]) -> SqlResult<()>;
}

/// Where the files are. The server gives that of its node.
pub trait TempDisk {
    /// Makes an empty file.
    fn create(&self) -> SqlResult<Box<dyn DiskFile>>;
}

/// Files in memory: those of the tests, and those of a node without a directory of data.
#[derive(Clone, Default)]
pub struct MemoryDisk {
    /// The bytes of the files open.
    held: Rc<RefCell<u64>>,
}

impl MemoryDisk {
    /// How many bytes the files open have.
    pub fn held(&self) -> u64 {
        *self.held.borrow()
    }
}

impl TempDisk for MemoryDisk {
    fn create(&self) -> SqlResult<Box<dyn DiskFile>> {
        Ok(Box::new(MemoryFile { bytes: Vec::new(), held: self.held.clone() }))
    }
}

struct MemoryFile {
    bytes: Vec<u8>,
    held: Rc<RefCell<u64>>,
}

impl Drop for MemoryFile {
    fn drop(&mut self) {
        *self.held.borrow_mut() -= self.bytes.len() as u64;
    }
}

impl DiskFile for MemoryFile {
    fn write(&mut self, at: u64, bytes: &[u8]) -> SqlResult<()> {
        let at = at as usize;
        let end = at + bytes.len();
        if end > self.bytes.len() {
            *self.held.borrow_mut() += (end - self.bytes.len()) as u64;
            self.bytes.resize(end, 0);
        }
        self.bytes[at..end].copy_from_slice(bytes);
        Ok(())
    }

    fn read(&mut self, at: u64, into: &mut [u8]) -> SqlResult<()> {
        let at = at as usize;
        let found = self.bytes.get(at..at + into.len()).ok_or_else(past_the_end)?;
        into.copy_from_slice(found);
        Ok(())
    }
}

#[cold]
pub(super) fn past_the_end() -> SqlError {
    SqlError::internal("a read past the end of a temporary file")
}
