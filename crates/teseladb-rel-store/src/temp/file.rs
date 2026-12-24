//! The files of a statement (`Store::temp_file`), translated from storage/file/buffile.c and the limit of
//! storage/file/fd.c of the reference (see NOTICE).

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_core::services::TempFile;
use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};

use super::disk::{BLOCK, DiskFile, TempDisk, past_the_end};

/// The bytes all the files of the session have in the disk.
#[derive(Default)]
struct Held(Rc<Cell<u64>>);

/// A file. What does not fill a block yet stays in memory, so a short one never reaches the disk.
struct Spilled {
    disk: Rc<dyn TempDisk>,
    file: Option<Box<dyn DiskFile>>,
    /// How many bytes are in the disk: whole blocks.
    flushed: u64,
    /// Those that come after.
    tail: Vec<u8>,
    /// The last block read, by its number.
    last: Option<(u64, Vec<u8>)>,
    held: Rc<Cell<u64>>,
}

/// Makes a file for a statement.
pub(crate) fn open(s: &mut Session, disk: Rc<dyn TempDisk>) -> Box<dyn TempFile> {
    let held = s.slot::<Held>().0.clone();
    Box::new(Spilled { disk, file: None, flushed: 0, tail: Vec::new(), last: None, held })
}

impl Drop for Spilled {
    fn drop(&mut self) {
        self.held.set(self.held.get() - self.flushed);
    }
}

fn count(s: &mut Session, temporary: BlockUsage) {
    let all = s.slot::<Usage>();
    *all = all.plus(Usage { temporary, ..Usage::default() });
}

impl Spilled {
    /// Takes the whole blocks to the disk.
    fn flush(&mut self, s: &mut Session) -> SqlResult<()> {
        let whole = self.tail.len() / BLOCK * BLOCK;
        let limit = s.guc.int("temp_file_limit", -1);
        let held = self.held.get() + whole as u64;
        if u64::try_from(limit).is_ok_and(|limit| held > limit * 1024) {
            return Err(SqlError::new(
                states::CONFIGURATION_LIMIT_EXCEEDED,
                format!("temporary file size exceeds \"temp_file_limit\" ({limit}kB)"),
            ));
        }
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(self.disk.create()?),
        };
        file.write(self.flushed, &self.tail[..whole])?;
        self.tail.drain(..whole);
        self.flushed += whole as u64;
        self.held.set(held);
        count(s, BlockUsage { written: (whole / BLOCK) as u64, ..BlockUsage::default() });
        Ok(())
    }

    /// A block of the disk.
    fn block(&mut self, s: &mut Session, number: u64) -> SqlResult<&[u8]> {
        let known = self.last.take().filter(|(n, _)| *n == number);
        let found = match (known, &mut self.file) {
            (Some(known), _) => known,
            (None, Some(file)) => {
                let mut bytes = vec![0; BLOCK];
                file.read(number * BLOCK as u64, &mut bytes)?;
                count(s, BlockUsage { read: 1, ..BlockUsage::default() });
                (number, bytes)
            }
            (None, None) => return Err(past_the_end()),
        };
        Ok(&self.last.insert(found).1)
    }
}

impl TempFile for Spilled {
    fn append(&mut self, s: &mut Session, bytes: &[u8]) -> SqlResult<u64> {
        let from = self.flushed + self.tail.len() as u64;
        self.tail.extend_from_slice(bytes);
        if self.tail.len() >= BLOCK {
            self.flush(s)?;
        }
        Ok(from)
    }

    fn read(&mut self, s: &mut Session, from: u64, into: &mut [u8]) -> SqlResult<()> {
        let end = self.flushed + self.tail.len() as u64;
        if from.checked_add(into.len() as u64).is_none_or(|to| to > end) {
            return Err(past_the_end());
        }
        let (mut at, mut into) = (from, into);
        while !into.is_empty() {
            let found = match at.checked_sub(self.flushed) {
                Some(place) => &self.tail[place as usize..],
                None => &self.block(s, at / BLOCK as u64)?[at as usize % BLOCK..],
            };
            let len = found.len().min(into.len());
            let (now, later) = into.split_at_mut(len);
            now.copy_from_slice(&found[..len]);
            (at, into) = (at + len as u64, later);
        }
        Ok(())
    }
}
