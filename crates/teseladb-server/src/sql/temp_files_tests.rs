use std::path::Path;
use std::sync::{Mutex, PoisonError};

use teseladb_crypto::at_rest::CipherMode;
use teseladb_mql::MqlError;
use teseladb_raftlog::MemDisk;

use super::*;
use crate::spill::Space;

/// One disk in memory behind every handle.
#[derive(Debug, Clone)]
struct Shared(Arc<Mutex<MemDisk>>);

impl Shared {
    fn new() -> Shared {
        Shared(Arc::new(Mutex::new(MemDisk::new())))
    }

    fn names(&self) -> Vec<PathBuf> {
        self.clone().list(Path::new("")).unwrap_or_default()
    }
}

impl Disk for Shared {
    fn list(&mut self, dir: &Path) -> Result<Vec<PathBuf>, IoErrno> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).list(dir)
    }

    fn read_all(&mut self, path: &Path) -> Result<Vec<u8>, IoErrno> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).read_all(path)
    }

    fn execute(&mut self, op: IoOp) -> IoDone {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).execute(op)
    }
}

impl SpillDisk for Shared {
    fn disk(&self) -> Result<Box<dyn Disk>, MqlError> {
        Ok(Box::new(self.clone()))
    }
}

fn store(mode: Option<CipherMode>) -> Arc<TempStore> {
    let ring = mode.map(|m| crate::at_rest::ring(&[7; crate::at_rest::KEY_LEN], m));
    let temp = TempStore::new(PathBuf::from("tmp"), PathBuf::from("."), ring);
    // A large empty volume, so that nothing depends on that of the machine.
    temp.measured(Space { free: 1 << 40, total: 1 << 40 });
    Arc::new(temp)
}

fn on(disk: &Shared, temp: &Arc<TempStore>) -> NodeDisk<Shared> {
    NodeDisk { can_wait: || true, ..NodeDisk::new(disk.clone(), temp.clone()) }
}

fn bytes(seed: usize, len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 7 + seed) % 251) as u8).collect()
}

#[test]
fn what_is_written_at_a_place_is_read_there_and_the_file_goes_when_it_is_dropped() {
    for mode in [None, Some(CipherMode::Cbc), Some(CipherMode::Gcm)] {
        let (disk, temp) = (Shared::new(), store(mode));
        let mut file = on(&disk, &temp).create().unwrap();
        let block = BLOCK as u64;
        // One block, several of which the last one is short, and one again with other bytes and another length.
        let (one, some) = (bytes(1, BLOCK), bytes(2, 3 * BLOCK + 17));
        file.write(0, &one).unwrap();
        file.write(4 * block, &some).unwrap();
        file.write(block, &bytes(3, 100)).unwrap();
        file.write(block, &bytes(4, 250)).unwrap();
        for (at, wanted) in [(0, one), (4 * block, some.clone()), (block, bytes(4, 250))] {
            let mut read = vec![0; wanted.len()];
            file.read(at, &mut read).unwrap();
            assert_eq!(read, wanted, "{mode:?} at {at}");
        }
        let mut middle = vec![0; BLOCK];
        file.read(5 * block, &mut middle).unwrap();
        assert_eq!(middle, some[BLOCK..2 * BLOCK]);
        assert!(file.read(9 * block, &mut middle).is_err(), "past the end");
        assert!(file.read(1, &mut middle).is_err(), "not the start of a block");
        let [name] = &disk.names()[..] else { panic!("{:?}", disk.names()) };
        let held = disk.clone().read_all(name).unwrap();
        assert_eq!(temp.held(), held.len() as u64);
        let is_clear = held.windows(64).any(|w| w == &some[..64]);
        assert_eq!(is_clear, mode.is_none(), "{mode:?}");
        drop(file);
        assert!(disk.names().is_empty());
        assert_eq!(temp.held(), 0);
    }
}

#[test]
fn a_volume_without_room_ends_the_statement() {
    let (disk, temp) = (Shared::new(), store(None));
    temp.measured(Space { free: 16 << 10, total: 100 << 10 });
    let mut file = on(&disk, &temp).create().unwrap();
    let e = file.write(0, &bytes(0, BLOCK)).unwrap_err();
    assert_eq!(e.code, states::DISK_FULL, "{e:?}");
    assert_eq!(temp.held(), 0);
}
