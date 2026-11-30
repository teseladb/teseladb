//! The object store of the simulated cluster (025 FR-063, FR-088): the same operations as the
//! store of an `s3://` or `file://` archive URL, kept in memory, deterministic, with a switch that
//! takes the store down so a run sees the errors worth a retry an outage gives.

use std::collections::BTreeMap;

use teseladb_objstore::client::{ObjError, Op, Reply};

/// Objects a page of a listing holds by default, as the store's API.
pub const PAGE: usize = 1000;

/// The store.
#[derive(Clone, Debug)]
pub struct MemStore {
    objects: BTreeMap<String, Vec<u8>>,
    /// The uploads in parts, by identifier: their key and parts by number.
    uploads: BTreeMap<String, (String, BTreeMap<u32, Vec<u8>>)>,
    next_upload: u64,
    page: usize,
    down: bool,
    /// The operations it answered, failed ones included.
    pub ops: u64,
}

impl Default for MemStore {
    fn default() -> MemStore {
        MemStore::with_page(PAGE)
    }
}

/// The tag of an object of `bytes`.
fn tag(bytes: &[u8]) -> String {
    format!("\"{:08x}-{}\"", teseladb_hash::crc32(bytes), bytes.len())
}

impl MemStore {
    /// An empty store whose listings give `page` objects a page.
    #[must_use]
    pub fn with_page(page: usize) -> MemStore {
        MemStore {
            objects: BTreeMap::new(),
            uploads: BTreeMap::new(),
            next_upload: 0,
            page: page.max(1),
            down: false,
            ops: 0,
        }
    }

    /// Takes the store down (every operation fails with an error worth a retry) or up again.
    pub fn set_down(&mut self, down: bool) {
        self.down = down;
    }

    /// The bytes of `key`, for the checkers.
    #[must_use]
    pub fn object(&self, key: &str) -> Option<&[u8]> {
        self.objects.get(key).map(Vec::as_slice)
    }

    /// The keys stored, in order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.objects.keys().map(String::as_str)
    }

    /// The uploads in parts that are neither complete nor aborted.
    #[must_use]
    pub fn open_uploads(&self) -> usize {
        self.uploads.len()
    }

    /// Runs `op`.
    ///
    /// # Errors
    ///
    /// [`ObjError::Transient`] while the store is down, and [`ObjError::Config`] for an upload it
    /// does not know or a part it lacks, as the store's API answers them.
    pub fn apply(&mut self, op: &Op) -> Result<Reply, ObjError> {
        self.ops += 1;
        if self.down {
            return Err(ObjError::Transient("503 ServiceUnavailable".into()));
        }
        let no_upload = || ObjError::Config {
            status: 404,
            code: "NoSuchUpload".into(),
            message: "the upload is not there".into(),
        };
        Ok(match op {
            Op::Put { key, body } => {
                let etag = tag(body);
                self.objects.insert(key.clone(), body.clone());
                Reply::Stored { etag }
            }
            Op::Get { key, range } => match self.objects.get(key) {
                None => Reply::Missing,
                Some(b) => {
                    let (start, end) = range.unwrap_or((0, b.len() as u64));
                    let end = usize::try_from(end).unwrap_or(usize::MAX).min(b.len());
                    let start = usize::try_from(start).unwrap_or(usize::MAX).min(end);
                    Reply::Bytes(b[start..end].to_vec())
                }
            },
            Op::Head { key } => match self.objects.get(key) {
                None => Reply::Missing,
                Some(b) => Reply::Head { size: b.len() as u64, etag: tag(b) },
            },
            Op::List { prefix, after } => {
                let from = after.clone().unwrap_or_default();
                let mut objects: Vec<(String, u64)> = self
                    .objects
                    .range::<String, _>((
                        std::ops::Bound::Excluded(&from),
                        std::ops::Bound::Unbounded,
                    ))
                    .filter(|(k, _)| k.starts_with(prefix.as_str()))
                    .take(self.page + 1)
                    .map(|(k, v)| (k.clone(), v.len() as u64))
                    .collect();
                let next = (objects.len() > self.page).then(|| {
                    objects.pop();
                    objects.last().map(|(k, _)| k.clone()).unwrap_or_default()
                });
                Reply::Listing { objects, next }
            }
            Op::Delete { key } => {
                self.objects.remove(key);
                Reply::Deleted
            }
            Op::CreateUpload { key } => {
                self.next_upload += 1;
                let id = self.next_upload.to_string();
                self.uploads.insert(id.clone(), (key.clone(), BTreeMap::new()));
                Reply::Upload { upload_id: id }
            }
            Op::UploadPart { upload_id, part, body, .. } => {
                let (_, parts) = self.uploads.get_mut(upload_id).ok_or_else(no_upload)?;
                parts.insert(*part, body.clone());
                Reply::Part { etag: tag(body) }
            }
            Op::CompleteUpload { upload_id, parts, .. } => {
                let (key, stored) = self.uploads.get(upload_id).ok_or_else(no_upload)?;
                let mut all = Vec::new();
                for (n, _) in parts {
                    let part = stored.get(n).ok_or_else(|| ObjError::Config {
                        status: 400,
                        code: "InvalidPart".into(),
                        message: format!("part {n} is not there"),
                    })?;
                    all.extend_from_slice(part);
                }
                let key = key.clone();
                self.uploads.remove(upload_id);
                let etag = tag(&all);
                self.objects.insert(key, all);
                Reply::Stored { etag }
            }
            Op::AbortUpload { upload_id, .. } => {
                self.uploads.remove(upload_id);
                Reply::Deleted
            }
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_objstore::multipart::{MIN_PART_BYTES, Upload};

    use super::*;

    #[test]
    fn the_store_keeps_reads_lists_and_deletes_objects() {
        let mut s = MemStore::with_page(2);
        for k in ["a/1", "a/2", "a/3", "b/1"] {
            s.apply(&Op::Put { key: k.into(), body: k.as_bytes().to_vec() }).unwrap();
        }
        let get = Op::Get { key: "a/2".into(), range: Some((1, 3)) };
        assert_eq!(s.apply(&get), Ok(Reply::Bytes(b"/2".to_vec())));
        assert!(matches!(
            s.apply(&Op::Head { key: "a/3".into() }),
            Ok(Reply::Head { size: 3, .. })
        ));
        // A listing goes page by page.
        let first = s.apply(&Op::List { prefix: "a/".into(), after: None }).unwrap();
        let Reply::Listing { objects, next: Some(next) } = first else { panic!("{first:?}") };
        assert_eq!(objects.len(), 2);
        let second = s.apply(&Op::List { prefix: "a/".into(), after: Some(next) }).unwrap();
        assert_eq!(second, Reply::Listing { objects: vec![("a/3".into(), 3)], next: None });
        assert_eq!(s.apply(&Op::Delete { key: "a/1".into() }), Ok(Reply::Deleted));
        assert_eq!(s.apply(&Op::Get { key: "a/1".into(), range: None }), Ok(Reply::Missing));
        assert_eq!(s.keys().collect::<Vec<_>>(), ["a/2", "a/3", "b/1"]);
    }

    #[test]
    fn an_upload_in_parts_ends_as_one_object_and_an_outage_fails_every_operation() {
        let mut s = MemStore::default();
        let mut up = Upload::new("k".into(), MIN_PART_BYTES).unwrap();
        let bytes: Vec<u8> = (0..MIN_PART_BYTES + 7).map(|i| (i % 13) as u8).collect();
        up.push(&bytes);
        up.close();
        while let Some(op) = up.next_op() {
            up.done(s.apply(&op).unwrap()).unwrap();
        }
        assert_eq!(s.object("k"), Some(bytes.as_slice()));
        assert_eq!(s.open_uploads(), 0);
        s.set_down(true);
        let got = s.apply(&Op::Head { key: "k".into() });
        assert!(matches!(got, Err(ObjError::Transient(_))), "{got:?}");
        s.set_down(false);
        let unknown =
            Op::UploadPart { key: "k".into(), upload_id: "9".into(), part: 1, body: Vec::new() };
        assert!(matches!(s.apply(&unknown), Err(ObjError::Config { .. })));
        // Create, two parts, complete, the head while down and the unknown part.
        assert_eq!(s.ops, 6);
    }
}
