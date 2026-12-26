//! The device log with its writer on shard 0 of the engine (012 FR-035, D-154, 023 FR-013): cores
//! writing at once share its syncs and find their entries again after a restart, on a disk in
//! memory and on the engine's files; the writer counts each part of a sync's wait as its stage;
//! the HLC bound rides in its records. And the same log with its writer on a thread of its own
//! (012 FR-041), over real files, which either writer finds as the other left them.
//!
//! One engine per process (D4): a program with its own `main` that runs the cases one after another
//! in one engine of two shards.

#[cfg(target_os = "linux")]
mod cases {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::thread;

    use teseladb_io::device_log::{DeviceLog, DeviceLogConfig, LogBound, LogDisk};
    use teseladb_io::engine::{EngineConfig, NodeEngine};
    use teseladb_raftlog::format::wal::EntryKind;
    use teseladb_raftlog::{CoreStore, Disk, LogEntry, MemDisk, Part, StorageConfig};
    use teseladb_stages::Stage;
    use teseladb_types::{Bytes, Durability, GroupId, Nanos};

    const G: GroupId = GroupId(5);
    const ENTRIES: u64 = 60;
    const CORES: u16 = 8;
    const LOG: DeviceLogConfig = DeviceLogConfig { file_bytes: 256 << 10 };

    fn entry(core: u16, index: u64) -> LogEntry {
        let data = Bytes::from_vec(format!("{core}:{index}").into_bytes());
        LogEntry { index, term: 1, kind: EntryKind::Normal, data }
    }

    fn cfg() -> StorageConfig {
        StorageConfig {
            wal_segment_size: 1 << 20,
            max_batch_bytes: 64 << 10,
            ..StorageConfig::default()
        }
    }

    fn start(
        e: &NodeEngine,
        disk: LogDisk,
        bound: Arc<LogBound>,
    ) -> (DeviceLog, Vec<teseladb_io::device_log::LogPort>) {
        DeviceLog::start(e, disk, CORES, LOG, bound).expect("the log starts")
    }

    /// Every core writes `ENTRIES` entries at once from a thread of its own; the batches.
    fn write_from_every_core(ports: Vec<teseladb_io::device_log::LogPort>) -> u64 {
        write_from_every_core_with(ports, |_| Vec::new())
    }

    /// [`write_from_every_core`] with entry `i` of each core being `parts(i)` of joint commits.
    fn write_from_every_core_with(
        ports: Vec<teseladb_io::device_log::LogPort>,
        parts: fn(u64) -> Vec<Part>,
    ) -> u64 {
        let writers: Vec<_> = ports
            .into_iter()
            .map(|mut port| {
                thread::spawn(move || {
                    let core = port.core();
                    let mut own = MemDisk::new();
                    let mut disk = port.disk(&mut own);
                    let mut s = CoreStore::recover(&cfg(), core, &mut disk).unwrap().0;
                    s.create_group(G, Bytes::new(), Durability::Strict).unwrap();
                    for i in 1..=ENTRIES {
                        s.append_joint(G, &[entry(core, i)], None, &parts(i)).unwrap();
                        for (_, r) in s.run_io(&mut disk, Nanos::ZERO).tickets {
                            r.unwrap();
                        }
                    }
                    s.metrics().batches
                })
            })
            .collect();
        writers.into_iter().map(|t| t.join().unwrap()).sum()
    }

    /// Every core finds its entries in the log of `ports`.
    fn every_core_finds_its_entries(ports: Vec<teseladb_io::device_log::LogPort>) {
        for mut port in ports {
            let core = port.core();
            let mut own = MemDisk::new();
            let s = CoreStore::recover(&cfg(), core, &mut port.disk(&mut own)).unwrap().0;
            let got = s.entries(G, 1, ENTRIES + 1, u64::MAX).unwrap();
            assert_eq!(got.len() as u64, ENTRIES, "core {core}");
            assert_eq!(got[9], entry(core, 10));
        }
    }

    fn cores_writing_at_once_share_the_syncs_and_find_their_entries_again(e: &NodeEngine) {
        let parts = [Stage::LogQueueWait, Stage::LogTurnWait, Stage::LogWrite, Stage::LogSync];
        let before: Vec<u64> = parts.iter().map(|s| teseladb_stages::count(*s)).collect();
        let (log, ports) = start(e, LogDisk::Memory(Box::new(MemDisk::new())), Arc::default());
        let batches = write_from_every_core(ports);
        let syncs = log.syncs();
        assert!(syncs > 0 && syncs <= batches, "{syncs} syncs for {batches} batches");
        for (stage, was) in parts.iter().zip(before) {
            assert!(teseladb_stages::count(*stage) > was, "{stage:?}");
        }
        let disk = log.stop().expect("the disk in memory comes back");
        let (log, ports) = start(e, LogDisk::Memory(disk), Arc::default());
        every_core_finds_its_entries(ports);
        assert!(log.stop().is_some());
    }

    fn the_log_on_the_engine_s_files_keeps_every_core_s_entries(e: &NodeEngine) {
        let dir = std::env::temp_dir().join(format!("teseladb-devlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (log, ports) = start(e, LogDisk::Files(dir.clone()), Arc::default());
        assert_eq!(log.recovered_files(), 0);
        let batches = write_from_every_core(ports);
        assert!(log.syncs() > 0 && log.syncs() <= batches);
        assert!(log.stop().is_none(), "files give nothing back");
        let (log, ports) = start(e, LogDisk::Files(dir.clone()), Arc::default());
        assert!(log.recovered_files() > 0, "the log's files are there");
        every_core_finds_its_entries(ports);
        drop(log);
        let mut files = teseladb_io::files::BlockingDisk::open(&dir).unwrap();
        let listed = files.list(&PathBuf::from(teseladb_io::device_log::format::DIR)).unwrap();
        assert!(!listed.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The log of the files under `dir` with its writer on a thread of its own.
    fn start_on_thread(
        dir: &Path,
        bound: Arc<LogBound>,
    ) -> (DeviceLog, Vec<teseladb_io::device_log::LogPort>) {
        DeviceLog::start_on_thread(dir.to_path_buf(), CORES, LOG, bound, None)
            .expect("the log starts on its thread")
    }

    /// The writer on a thread of its own (012 FR-041) does what the one on a shard does: cores
    /// writing at once share its syncs, each part of a sync's wait is counted as its stage, its
    /// files roll while it writes, and the cores find their entries again. The files are the
    /// same log: the writer on a shard finds what the one on a thread wrote, and the one on a
    /// thread what both left.
    fn the_log_on_a_thread_of_its_own_keeps_every_core_s_entries(e: &NodeEngine) {
        let parts = [Stage::LogQueueWait, Stage::LogTurnWait, Stage::LogWrite, Stage::LogSync];
        let before: Vec<u64> = parts.iter().map(|s| teseladb_stages::count(*s)).collect();
        let dir =
            std::env::temp_dir().join(format!("teseladb-devlog-thread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cpu_before = teseladb_io::counters::log_thread_cpu_nanos();
        let (log, ports) = start_on_thread(&dir, Arc::default());
        assert_eq!(log.recovered_files(), 0);
        assert!(log.writer_stack_room() >= 1 << 20);
        let batches = write_from_every_core(ports);
        let syncs = log.syncs();
        assert!(syncs > 0 && syncs <= batches, "{syncs} syncs for {batches} batches");
        for (stage, was) in parts.iter().zip(before) {
            assert!(teseladb_stages::count(*stage) > was, "{stage:?}");
        }
        assert!(log.stop().is_none(), "files give nothing back");
        // The CPU its threads used off the shards is counted for the node's metrics.
        assert!(teseladb_io::counters::log_thread_cpu_nanos() > cpu_before);
        let mut files = teseladb_io::files::BlockingDisk::open(&dir).unwrap();
        let log_dir = PathBuf::from(teseladb_io::device_log::format::DIR);
        assert!(files.list(&log_dir).unwrap().len() > 1, "the log rolled its files");
        let (log, ports) = start(e, LogDisk::Files(dir.clone()), Arc::default());
        assert!(log.recovered_files() > 0, "the log's files are there");
        every_core_finds_its_entries(ports);
        assert!(log.stop().is_none());
        let (log, ports) = start_on_thread(&dir, Arc::default());
        assert!(log.recovered_files() > 0);
        every_core_finds_its_entries(ports);
        assert!(log.stop().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Entry `i` of every core is a part of the same commit: each core waits until all of them are durable, one sync makes
    /// them so, whichever writer the log has, and the time that the log held each back is counted (012 FR-047).
    fn the_parts_of_a_commit_take_one_sync(e: &NodeEngine) {
        let part_of = |i: u64| vec![Part { joint: u128::from(i), of: CORES }];
        for on_thread in [false, true] {
            let name = format!("teseladb-devlog-joint-{on_thread}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&dir);
            let open = || match on_thread {
                true => start_on_thread(&dir, Arc::default()),
                false => start(e, LogDisk::Files(dir.clone()), Arc::default()),
            };
            let held = teseladb_stages::count(Stage::LogHeld);
            let (log, ports) = open();
            write_from_every_core_with(ports, part_of);
            // Those of the groups' creation, a file and a directory for each core at most, and one per commit.
            let most = ENTRIES + 2 * u64::from(CORES);
            assert!(log.syncs() <= most, "{} syncs for {ENTRIES} commits", log.syncs());
            assert!(teseladb_stages::count(Stage::LogHeld) > held);
            assert!(log.stop().is_none());
            let (log, ports) = open();
            every_core_finds_its_entries(ports);
            assert!(log.stop().is_none());
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// The bound offered rides in the records the thread's writer writes, too (D-172), and a log
    /// dropped without a stop ends its thread: the next start reads what it left.
    fn an_offered_bound_is_durable_with_the_writes_of_the_thread_and_found_again(_e: &NodeEngine) {
        let dir =
            std::env::temp_dir().join(format!("teseladb-devlog-bound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bound = Arc::new(LogBound::default());
        bound.offer(7_000);
        let (log, mut ports) = start_on_thread(&dir, bound.clone());
        let mut port = ports.remove(0);
        let mut own = MemDisk::new();
        {
            let mut disk = port.disk(&mut own);
            let mut s = CoreStore::recover(&cfg(), 0, &mut disk).unwrap().0;
            s.create_group(G, Bytes::new(), Durability::Strict).unwrap();
            s.append_raft(G, &[entry(0, 1)], None, Durability::Strict).unwrap();
            for (_, r) in s.run_io(&mut disk, Nanos::ZERO).tickets {
                r.unwrap();
            }
        }
        // Answered once durable: the record it went in was written through.
        assert_eq!(bound.durable(), 7_000);
        drop((port, ports));
        assert!(log.stop().is_none());
        let again = Arc::new(LogBound::default());
        let (log, _ports) = start_on_thread(&dir, again.clone());
        assert_eq!(again.durable(), 7_000);
        assert!(log.stop().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The log makes its next files from the files that go (012 FR-035), here over real files:
    /// their renames, the header written over what a file held before, and a start that reads
    /// what the log holds past what its files held in their earlier lives, and removes the files
    /// the log that stopped kept.
    fn the_log_reuses_its_files_on_real_files(_e: &NodeEngine) {
        use teseladb_io::device_log::state::LogState;
        use teseladb_io::files::BlockingDisk;
        use teseladb_raftlog::{FileId, IoDone, IoOp};
        const FILE_BYTES: u64 = 64 << 10;
        let dir =
            std::env::temp_dir().join(format!("teseladb-devlog-reuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut disk = BlockingDisk::open(&dir).unwrap();
        let mut s = LogState::recover(&mut disk, FILE_BYTES).unwrap();
        s.allow_tidying();
        let block: Vec<u8> = (0..8000u32).map(|i| (i % 251) as u8).collect();
        let mut last = 0;
        for w in 1..400u64 {
            s.create(0, w, 0);
            for k in 0..3 {
                s.write(0, w, k * 8000, &block);
                s.sync(0, IoOp::Sync { file: FileId(1), batch: w });
                assert!(s.flush(&mut disk).iter().all(|(_, d)| matches!(d, IoDone::Ok(_))));
                if let Some(job) = s.spare_job() {
                    let seq = job.seq;
                    let made = job.ops.into_iter().try_for_each(|op| match disk.execute(op) {
                        IoDone::Err { errno, .. } => Err(errno),
                        _ => Ok(()),
                    });
                    s.spare_done(seq, made);
                }
            }
            if w > 1 {
                s.remove(0, w - 1);
            }
            last = w;
            if s.stats().files_recycled >= 5 {
                break;
            }
        }
        assert!(s.stats().files_recycled >= 5, "{:?}", s.stats());
        let want = s.read(&mut disk, 0, last).unwrap();
        assert_eq!(want.len(), 24_000);
        drop(s);
        drop(disk);
        let mut disk = BlockingDisk::open(&dir).unwrap();
        let mut again = LogState::recover(&mut disk, FILE_BYTES).unwrap();
        assert_eq!(again.segments_of(0), vec![last]);
        assert_eq!(again.read(&mut disk, 0, last).unwrap(), want);
        let listed = disk.list(&PathBuf::from(teseladb_io::device_log::format::DIR)).unwrap();
        assert!(!listed.iter().any(|p| teseladb_io::device_log::format::is_free(p)), "{listed:?}");
        assert_eq!(listed.len(), again.files());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The HLC bound offered to the log rides in its records (005 FR-003, D-172): it is durable
    /// once a sync of the cores' writes ends, and the next start finds it again.
    fn an_offered_bound_is_durable_with_the_cores_syncs_and_found_again(e: &NodeEngine) {
        let bound = Arc::new(LogBound::default());
        bound.offer(7_000);
        let (log, mut ports) = start(e, LogDisk::Memory(Box::new(MemDisk::new())), bound.clone());
        let mut port = ports.remove(0);
        let mut own = MemDisk::new();
        {
            let mut disk = port.disk(&mut own);
            let mut s = CoreStore::recover(&cfg(), 0, &mut disk).unwrap().0;
            s.create_group(G, Bytes::new(), Durability::Strict).unwrap();
            s.append_raft(G, &[entry(0, 1)], None, Durability::Strict).unwrap();
            for (_, r) in s.run_io(&mut disk, Nanos::ZERO).tickets {
                r.unwrap();
            }
        }
        // Answered once durable: the record it went in was synced.
        assert_eq!(bound.durable(), 7_000);
        drop((port, ports));
        let disk = log.stop().expect("the disk in memory comes back");
        let again = Arc::new(LogBound::default());
        let (log, _ports) = start(e, LogDisk::Memory(disk), again.clone());
        assert_eq!(again.durable(), 7_000);
        drop(log);
    }

    /// The writer runs on a stack of its own with a guard below, not on its engine thread's 128 KiB
    /// of the shard's memory, which has no guard page in a release build and which the writer's
    /// frames went past in a debug one.
    fn the_writer_runs_on_a_deep_stack_of_its_own(e: &NodeEngine) {
        let (log, ports) = start(e, LogDisk::Memory(Box::new(MemDisk::new())), Arc::default());
        let room = log.writer_stack_room();
        drop(ports);
        assert!(log.stop().is_some());
        assert!(room >= 1 << 20, "the writer had {room} bytes of stack below it");
    }

    /// Runs every case in one engine of two shards.
    pub fn run() {
        let e = NodeEngine::start(&EngineConfig { shards: 2, ..EngineConfig::default() })
            .expect("the engine starts");
        let cases: [(&str, fn(&NodeEngine)); 8] = [
            (
                "the_writer_runs_on_a_deep_stack_of_its_own",
                the_writer_runs_on_a_deep_stack_of_its_own,
            ),
            (
                "cores_writing_at_once_share_the_syncs_and_find_their_entries_again",
                cores_writing_at_once_share_the_syncs_and_find_their_entries_again,
            ),
            (
                "the_log_on_the_engine_s_files_keeps_every_core_s_entries",
                the_log_on_the_engine_s_files_keeps_every_core_s_entries,
            ),
            (
                "an_offered_bound_is_durable_with_the_cores_syncs_and_found_again",
                an_offered_bound_is_durable_with_the_cores_syncs_and_found_again,
            ),
            ("the_log_reuses_its_files_on_real_files", the_log_reuses_its_files_on_real_files),
            (
                "the_log_on_a_thread_of_its_own_keeps_every_core_s_entries",
                the_log_on_a_thread_of_its_own_keeps_every_core_s_entries,
            ),
            ("the_parts_of_a_commit_take_one_sync", the_parts_of_a_commit_take_one_sync),
            (
                "an_offered_bound_is_durable_with_the_writes_of_the_thread_and_found_again",
                an_offered_bound_is_durable_with_the_writes_of_the_thread_and_found_again,
            ),
        ];
        for (name, case) in cases {
            eprintln!("test {name} ...");
            case(&e);
            eprintln!("test {name} ... ok");
        }
        e.stop();
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    cases::run();
}
