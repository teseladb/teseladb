//! The files of a session of the relational SQL (032 FR-015): what its temporary tables and its statements cannot hold in
//! memory goes to files `sql-<n>.tmp` of the node's temporary store, with those of the other SQL ([`super::spill`]) and
//! under the same limits. The disk executor of the shard the session runs on works on them while the thread of the session
//! waits, so the shard goes on.
//!
//! When the node encrypts at rest a file has a data key of its own, wrapped at its head, and each block is sealed bound to
//! the name of the file and its number. The store writes from the start of a block and reads what it wrote together, so each
//! block has its place whether it is whole or the last one of a write.

use std::path::PathBuf;
use std::sync::Arc;

use teseladb_crypto::at_rest::FileKey;
use teseladb_io::engine::wait::{in_engine_thread, off_shard};
use teseladb_raftlog::{Disk, FileId, IoDone, IoErrno, IoOp};
use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_store::temp::disk::BLOCK;
use teseladb_rel_store::temp::{DiskFile, TempDisk};
use teseladb_types::Bytes;

use crate::spill::{self, SpillDisk, TempStore};

/// The disk of a node for the sessions of one of its shards.
#[derive(Debug)]
pub struct NodeDisk<S> {
    disks: S,
    temp: Arc<TempStore>,
    /// Whether the thread that asks can wait for the disk.
    can_wait: fn() -> bool,
}

impl<S: SpillDisk> NodeDisk<S> {
    /// The files of a temporary store, on the disk that is given where a session runs.
    pub fn new(disks: S, temp: Arc<TempStore>) -> NodeDisk<S> {
        NodeDisk { disks, temp, can_wait: in_engine_thread }
    }
}

struct NodeFile {
    disk: Box<dyn Disk>,
    temp: Arc<TempStore>,
    id: FileId,
    name: String,
    key: Option<FileKey>,
    /// Where the first block is.
    base: u64,
    /// The end of the last block, which is what the file counts in the store.
    end: u64,
    can_wait: fn() -> bool,
}

fn internal(what: &str, e: impl std::fmt::Display) -> SqlError {
    SqlError::internal(format!("could not {what} a temporary file: {e}"))
}

fn full(reason: impl std::fmt::Display) -> SqlError {
    SqlError::new(states::DISK_FULL, format!("could not write a temporary file: {reason}"))
}

fn failed(what: &str, errno: IoErrno) -> SqlError {
    match errno {
        IoErrno::NoSpace => full("No space left on device"),
        IoErrno::Io => SqlError::new(
            states::IO_ERROR,
            format!("could not {what} a temporary file: Input/output error"),
        ),
        other => internal(what, format!("{other:?}")),
    }
}

fn done(done: IoDone, what: &str) -> SqlResult<()> {
    match done {
        IoDone::Ok(_) => Ok(()),
        IoDone::Err { errno, .. } | IoDone::Read { data: Err(errno), .. } => {
            Err(failed(what, errno))
        }
        IoDone::Read { .. } => Err(internal(what, "the disk answered another operation")),
    }
}

impl<S: SpillDisk> TempDisk for NodeDisk<S> {
    fn create(&self) -> SqlResult<Box<dyn DiskFile>> {
        let mut disk = self.disks.disk().map_err(|e| internal("create", e.message))?;
        let n = self.temp.next_file();
        let (key, head) = match self.temp.ring() {
            Some(ring) => {
                let (key, head) = spill::new_key(ring).map_err(|e| internal("seal", e))?;
                (Some(key), head.to_vec())
            }
            None => (None, Vec::new()),
        };
        let (id, name) = (FileId(n), format!("sql-{n}.tmp"));
        let create = IoOp::Create { file: id, path: PathBuf::from(&name), prealloc: 0 };
        done(disk.execute(create), "create")?;
        // From here on its drop removes it.
        let mut file = NodeFile {
            disk,
            temp: self.temp.clone(),
            id,
            name,
            key,
            base: head.len() as u64,
            end: 0,
            can_wait: self.can_wait,
        };
        if !head.is_empty() {
            file.put(0, head)?;
        }
        Ok(Box::new(file))
    }
}

impl NodeFile {
    /// The bytes a whole block takes in the disk.
    fn stride(&self) -> usize {
        self.key.as_ref().map_or(BLOCK, |key| spill::sealed_len(key.mode(), BLOCK))
    }

    /// The number of the block at a place, which the store always asks for by its start.
    fn block(at: u64) -> SqlResult<u64> {
        let block = BLOCK as u64;
        if !at.is_multiple_of(block) {
            return Err(internal("place", format!("{at} is not the start of a block")));
        }
        Ok(at / block)
    }

    /// Writes bytes as they go in the disk, if there is room for what the file grows.
    fn put(&mut self, at: u64, data: Vec<u8>) -> SqlResult<()> {
        let end = at + data.len() as u64;
        let grown = end.saturating_sub(self.end);
        if grown > 0 {
            if self.temp.needs_space() {
                let volume = self.temp.volume().to_path_buf();
                // Without a measure the last one counts.
                if let Ok(Some(space)) = off_shard(move || TempStore::measure(&volume)) {
                    self.temp.measured(space);
                }
            }
            self.temp.check(grown).map_err(full)?;
        }
        let data = Bytes::from(data);
        done(
            self.disk.execute(IoOp::WriteAt { file: self.id, offset: at, data, batch: 0 }),
            "write",
        )?;
        self.temp.add_held(grown);
        self.end += grown;
        Ok(())
    }
}

impl DiskFile for NodeFile {
    fn write(&mut self, at: u64, bytes: &[u8]) -> SqlResult<()> {
        let first = NodeFile::block(at)?;
        let data = match &self.key {
            None => bytes.to_vec(),
            Some(key) => {
                let mut sealed = Vec::with_capacity(bytes.len().div_ceil(BLOCK) * self.stride());
                for (number, block) in (first..).zip(bytes.chunks(BLOCK)) {
                    let bound = spill::block_aad(&self.name, number);
                    sealed
                        .extend(spill::seal(key, &bound, block).map_err(|e| internal("seal", e))?);
                }
                sealed
            }
        };
        self.put(self.base + first * self.stride() as u64, data)
    }

    fn read(&mut self, at: u64, into: &mut [u8]) -> SqlResult<()> {
        let first = NodeFile::block(at)?;
        let stride = self.stride();
        let size: usize = match &self.key {
            None => into.len(),
            Some(key) => {
                into.chunks(BLOCK).map(|block| spill::sealed_len(key.mode(), block.len())).sum()
            }
        };
        let offset = self.base + first * stride as u64;
        let len = u32::try_from(size).map_err(|e| internal("read", e))?;
        let op = IoOp::ReadAt { file: self.id, offset, len, token: 0 };
        let data = match self.disk.execute(op) {
            IoDone::Read { data: Ok(data), .. } if data.len() == size => data,
            IoDone::Read { data: Ok(_), .. } => return Err(internal("read", "it ends before")),
            other => {
                done(other, "read")?;
                return Err(internal("read", "the disk gave no bytes"));
            }
        };
        let Some(key) = &self.key else {
            into.copy_from_slice(&data);
            return Ok(());
        };
        for ((number, block), sealed) in
            (first..).zip(into.chunks_mut(BLOCK)).zip(data.chunks(stride))
        {
            let bound = spill::block_aad(&self.name, number);
            let plain = spill::open(key, &bound, sealed).map_err(|e| internal("open", e))?;
            if plain.len() != block.len() {
                return Err(internal("open", "a block has another length"));
            }
            block.copy_from_slice(&plain);
        }
        Ok(())
    }
}

impl NodeFile {
    /// Closes and removes it.
    fn remove(&mut self) -> Result<(), IoErrno> {
        let _closed = self.disk.execute(IoOp::Close { file: self.id });
        match self.disk.execute(IoOp::Remove { path: PathBuf::from(&self.name) }) {
            IoDone::Err { errno, .. } => Err(errno),
            IoDone::Ok(_) | IoDone::Read { .. } => Ok(()),
        }
    }
}

impl Drop for NodeFile {
    fn drop(&mut self) {
        self.temp.sub_held(self.end);
        // Without a thread that can wait, whose session was lost with it, the file is removed from this one.
        let removed = if (self.can_wait)() {
            self.remove().map_err(|errno| format!("{errno:?}"))
        } else {
            std::fs::remove_file(self.temp.root().join(&self.name)).map_err(|e| e.to_string())
        };
        // One that stays goes at the next start of the node.
        if let Err(e) = removed {
            let what = format!("A temporary file of a session was not removed: {}", self.name);
            crate::log::defer_failure(crate::log::Level::Warn, &what, &e);
        }
    }
}

#[cfg(test)]
#[path = "temp_files_tests.rs"]
mod tests;
