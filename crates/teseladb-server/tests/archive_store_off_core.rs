//! The reads of the archive's store leave the core (security review R54): a read of a released file from an engine
//! thread of shard 0 whose store is slow (a folder store whose object is a named pipe without a writer, whose open
//! waits as a store that does not answer would) parks its engine thread alone; shard 0 runs other work meanwhile (a
//! closure posted to it, as another statement's step would be), and the read ends once the store answers.
//!
//! One engine per process (D4): a program with its own `main`; a case that does not end within its limit fails the
//! program without stopping the engine.

#[cfg(target_os = "linux")]
mod cases {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use teseladb::engine::core::reactor::internal_misc::run_in_background;
    use teseladb::engine::core::thread::async_ as in_thread;
    use teseladb_io::engine::{EngineConfig, NodeEngine, wait};
    use teseladb_server::archive_job::ArchiveConfig;
    use teseladb_server::archive_reads::{ArchiveFiles, Stored};

    /// How long a case may take before it is taken for stuck.
    const LIMIT: Duration = Duration::from_secs(10);
    /// How long the store stays without answering.
    const SLOW: Duration = Duration::from_millis(500);

    pub fn run() {
        let engine =
            NodeEngine::start(&EngineConfig { shards: 2, ..EngineConfig::default() }).unwrap();
        let start = Instant::now();
        a_slow_store_does_not_hold_the_core();
        println!(
            "test a_read_of_a_slow_store_leaves_its_core_running ... ok ({:?})",
            start.elapsed()
        );
        engine.stop();
        println!("test result: ok. 1 passed");
    }

    /// The answer `rx` gets within [`LIMIT`]; a case that does not answer ends the program.
    fn within<T>(rx: &mpsc::Receiver<T>, what: &str) -> T {
        match rx.recv_timeout(LIMIT) {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "FAILED: {what} did not answer within {LIMIT:?} ({e}): the shard is stuck"
                );
                std::process::exit(1);
            }
        }
    }

    /// A new empty folder for the store.
    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("archive-off-core-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("c/1")).unwrap();
        dir
    }

    fn a_slow_store_does_not_hold_the_core() {
        let dir = scratch();
        let object = "c/1/slow.parquet";
        let pipe = dir.join(object);
        let made = std::process::Command::new("mkfifo").arg(&pipe).status().expect("mkfifo");
        assert!(made.success());
        let url = format!("file://{}", dir.display());
        // `ArchiveFiles::new` gives the files shared already.
        let files = ArchiveFiles::new(ArchiveConfig { url, ..ArchiveConfig::default() });

        // The read, in an engine thread of shard 0, as a SQL fragment's scan or an MQL read makes it.
        let (tx, read) = mpsc::sync_channel(1);
        let reading = Arc::clone(&files);
        assert!(wait::post(
            0,
            Box::new(move || {
                run_in_background(in_thread(move || {
                    assert!(wait::in_engine_thread());
                    let started = Instant::now();
                    let version = Stored { bytes: 4, checksum: 0 };
                    let answer = reading.range(object, (0, 4), version, false).map(|b| b.len());
                    tx.send((answer.map_err(|e| e.code.code), started.elapsed())).unwrap_or(());
                }));
            })
        ));
        std::thread::sleep(SLOW / 5);
        // Another statement's step on the same core while the store does not answer.
        let (other_tx, other) = mpsc::sync_channel(1);
        let asked = Instant::now();
        assert!(wait::post(0, Box::new(move || other_tx.send(Instant::now()).unwrap_or(()))));
        let ran = within(&other, "shard 0 while its engine thread waited for the store");
        assert!(
            ran.duration_since(asked) < SLOW / 2,
            "shard 0 ran other work meanwhile: {:?}",
            ran.duration_since(asked)
        );
        // The store answers: a writer opens the pipe, writes and goes.
        std::thread::sleep(SLOW);
        {
            use std::io::Write;
            let mut writer = std::fs::OpenOptions::new().write(true).open(&pipe).unwrap();
            let _ = writer.write_all(b"PAR1");
        }
        let (_answer, waited) = within(&read, "the read once the store answered");
        assert!(waited >= SLOW, "the read waited for the store: {waited:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    cases::run();
}
