//! The store of a `file://` archive URL (025 FR-063): the object store's operations on a folder
//! of the node's file system, for a node without an object store and for the tests. Each
//! operation is one [`FileAction`] the caller runs with the node's I/O and whose result it hands
//! back, so this module touches no file itself (025 FR-006).
//!
//! An object is the file of its key under the folder. A file is written whole under a temporary
//! name and renamed, so a reader never sees half of one. The parts of an upload and the temporary
//! files live under [`WORK`], which no key may start with and no listing shows.

use crate::client::{ObjError, Op, Reply};

/// The folder of the parts of uploads and of the files being written, under the store's folder.
pub const WORK: &str = ".uploads";

/// What the caller does on the file system for an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileAction {
    /// Nothing: the operation's reply is this.
    Answer(Reply),
    /// Writes `bytes` to `temp`, syncs it and renames it to `path`, creating the folders of both.
    Write {
        /// The file.
        path: String,
        /// Where it is written first.
        temp: String,
        /// Its bytes.
        bytes: Vec<u8>,
    },
    /// Reads `path`, or its bytes `[start, end)` that exist.
    Read {
        /// The file.
        path: String,
        /// The bytes asked for.
        range: Option<(u64, u64)>,
    },
    /// The size of `path`.
    Stat {
        /// The file.
        path: String,
    },
    /// Every file under `root`, at any depth, whose path relative to `root` starts with
    /// `prefix`, with its size.
    List {
        /// The store's folder.
        root: String,
        /// The prefix of the relative paths.
        prefix: String,
    },
    /// Removes the file `path`.
    Remove {
        /// The file.
        path: String,
    },
    /// Removes the folder `path` and all it holds.
    RemoveAll {
        /// The folder.
        path: String,
    },
    /// Writes the files `parts`, one after the other, to `temp`, syncs it, renames it to `path`
    /// and removes the folder `upload` of the parts.
    Concat {
        /// The parts, in order.
        parts: Vec<String>,
        /// The file.
        path: String,
        /// Where it is written first.
        temp: String,
        /// The folder of the upload's parts.
        upload: String,
    },
}

/// What a file action gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileResult {
    /// It was done.
    Done,
    /// The bytes read.
    Bytes(Vec<u8>),
    /// The file's size.
    Size(u64),
    /// The files listed, by path relative to the folder, with their sizes.
    Entries(Vec<(String, u64)>),
    /// The file is not there.
    NotFound,
    /// It failed, with why.
    Failed(String),
}

/// A store on a folder.
#[derive(Clone, Debug)]
pub struct LocalStore {
    root: String,
    /// The number of this writer of the folder, which its temporary files and uploads carry:
    /// several nodes (and several stores of one node) write to one shared folder, and two that
    /// counted from 1 alike wrote the same `tmp-1` and moved each other's bytes into their
    /// objects. `None`: the names carry the count alone (a store with one writer).
    writer: Option<u64>,
    /// The next number of an upload or of a temporary file.
    next: u64,
}

fn config<T>(why: impl Into<String>) -> Result<T, ObjError> {
    Err(ObjError::Config { status: 400, code: "InvalidKey".into(), message: why.into() })
}

/// The tag of an object of `bytes`: their CRC-32 and length.
fn tag(bytes: &[u8]) -> String {
    format!("\"{:08x}-{}\"", teseladb_hash::crc32(bytes), bytes.len())
}

impl LocalStore {
    /// The store on folder `root`, an absolute path.
    #[must_use]
    pub fn new(root: &str) -> LocalStore {
        LocalStore { root: root.trim_end_matches('/').to_owned(), writer: None, next: 0 }
    }

    /// The store on folder `root` for writer `writer`, a number no other writer of the folder
    /// uses: its temporary files and uploads are named after it, so writers that share the
    /// folder never take each other's.
    #[must_use]
    pub fn for_writer(root: &str, writer: u64) -> LocalStore {
        LocalStore { writer: Some(writer), ..LocalStore::new(root) }
    }

    /// The next number of an upload or a temporary file, with the writer's number before it.
    fn next_name(&mut self) -> String {
        self.next += 1;
        match self.writer {
            // Digits only, as an upload's identifier is: the writer's number has a fixed width.
            Some(w) => format!("{w:020}{}", self.next),
            None => self.next.to_string(),
        }
    }

    /// Its folder: a store whose folder is not there does not answer (an object missing from a
    /// folder that is there is lost).
    #[must_use]
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The file of `key`, when the key stays inside the folder: segments that are not empty,
    /// `.` or `..`, and not under [`WORK`].
    fn path(&self, key: &str) -> Result<String, ObjError> {
        let fine = !key.is_empty()
            && key.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
            && key.split('/').next() != Some(WORK);
        if !fine {
            return config(format!("key {key:?} leaves the archive folder"));
        }
        Ok(format!("{}/{key}", self.root))
    }

    fn temp(&mut self) -> String {
        let name = self.next_name();
        format!("{}/{WORK}/tmp-{name}", self.root)
    }

    fn upload_dir(&self, upload_id: &str) -> Result<String, ObjError> {
        if upload_id.is_empty() || !upload_id.bytes().all(|b| b.is_ascii_digit()) {
            return config(format!("upload {upload_id:?}"));
        }
        Ok(format!("{}/{WORK}/{upload_id}", self.root))
    }

    /// The file action of `op`.
    ///
    /// # Errors
    ///
    /// [`ObjError::Config`] for a key that leaves the folder or an upload that is not one of
    /// this store's.
    pub fn action(&mut self, op: &Op) -> Result<FileAction, ObjError> {
        Ok(match op {
            Op::Put { key, body } => {
                FileAction::Write { path: self.path(key)?, temp: self.temp(), bytes: body.clone() }
            }
            Op::Get { key, range } => FileAction::Read { path: self.path(key)?, range: *range },
            Op::Head { key } => FileAction::Stat { path: self.path(key)? },
            Op::List { prefix, .. } => {
                FileAction::List { root: self.root.clone(), prefix: prefix.clone() }
            }
            Op::Delete { key } => FileAction::Remove { path: self.path(key)? },
            Op::CreateUpload { key } => {
                self.path(key)?;
                FileAction::Answer(Reply::Upload { upload_id: self.next_name() })
            }
            Op::UploadPart { key, upload_id, part, body } => {
                self.path(key)?;
                let path = format!("{}/{part}", self.upload_dir(upload_id)?);
                FileAction::Write { path, temp: self.temp(), bytes: body.clone() }
            }
            Op::CompleteUpload { key, upload_id, parts } => {
                let dir = self.upload_dir(upload_id)?;
                let parts = parts.iter().map(|(n, _)| format!("{dir}/{n}")).collect();
                FileAction::Concat { parts, path: self.path(key)?, temp: self.temp(), upload: dir }
            }
            Op::AbortUpload { key, upload_id } => {
                self.path(key)?;
                FileAction::RemoveAll { path: self.upload_dir(upload_id)? }
            }
        })
    }

    /// The reply of `op` whose file action gave `result`.
    ///
    /// # Errors
    ///
    /// [`ObjError::Transient`] when the action failed, or gave what does not answer `op`.
    pub fn reply(&self, op: &Op, result: FileResult) -> Result<Reply, ObjError> {
        let unexpected = |r: &FileResult| ObjError::Transient(format!("{r:?} for {op:?}"));
        match (op, result) {
            (_, FileResult::Failed(why)) => Err(ObjError::Transient(why)),
            (Op::Put { body, .. }, FileResult::Done) => Ok(Reply::Stored { etag: tag(body) }),
            (Op::UploadPart { body, .. }, FileResult::Done) => Ok(Reply::Part { etag: tag(body) }),
            (Op::CompleteUpload { parts, .. }, FileResult::Done) => {
                let tags: String = parts.iter().map(|(_, t)| t.as_str()).collect();
                Ok(Reply::Stored { etag: tag(tags.as_bytes()) })
            }
            (Op::Get { .. }, FileResult::Bytes(b)) => Ok(Reply::Bytes(b)),
            (Op::Get { .. } | Op::Head { .. }, FileResult::NotFound) => Ok(Reply::Missing),
            (Op::Head { .. }, FileResult::Size(size)) => {
                Ok(Reply::Head { size, etag: String::new() })
            }
            (
                Op::Delete { .. } | Op::AbortUpload { .. },
                FileResult::Done | FileResult::NotFound,
            ) => Ok(Reply::Deleted),
            (Op::List { .. }, FileResult::Entries(mut found)) => {
                found.retain(|(k, _)| k.split('/').next() != Some(WORK));
                found.sort();
                Ok(Reply::Listing { objects: found, next: None })
            }
            (_, r) => Err(unexpected(&r)),
        }
    }
}
