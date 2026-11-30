//! The spill of a statement on a node (025 T067, FR-034, FR-035): its operators' files go to `<data>/tmp` through the
//! engine's disk executor of the shard, sealed when the node encrypts at rest, and are gone when the statement ends,
//! however it ends, and when the node starts; the spill stops with `OutOfDiskSpace` (14031) before the volume runs
//! short; and the statements of a shard hold their memory in the shard's share, which reserves nothing at rest and has
//! a ceiling.
//!
//! One engine per process (D4): a program with its own `main` that runs the cases one after another in an engine of
//! two shards. The aggregations' runs, which the same store holds, are sealed too (`teseladb_server::spill` tests).

#[cfg(target_os = "linux")]
mod cases {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use teseladb::engine::core::reactor::internal_misc::run_in_background;
    use teseladb::engine::core::thread::async_ as in_thread;
    use teseladb_columns::array::{Int64Array, RecordBatch};
    use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
    use teseladb_crypto::at_rest::CipherMode;
    use teseladb_io::engine::{EngineConfig, NodeEngine, wait};
    use teseladb_server::spill::{Space, TempStore};
    use teseladb_server::sql::driver::{self, Control, StepOptions};
    use teseladb_server::sql::memory;
    use teseladb_sqlexec::budget::Budget;
    use teseladb_sqlexec::driver::Node;
    use teseladb_sqlexec::error::{INTERNAL_ERROR, OUT_OF_DISK_SPACE, code_of};
    use teseladb_sqlexec::operator::{
        Batch, Inputs, IoRequest, IoResult, Operator, SpillFile, StatementEnv, Step,
    };
    use teseladb_sqlexec::spill::io_failure;
    use teseladb_wire::commands::server_params::SqlParams;

    /// How long a case may take before it is taken for stuck.
    const LIMIT: Duration = Duration::from_secs(30);
    /// The shares the cases make the SQL's group with.
    const SHARES: f32 = 100.0;
    /// What the operator spills: no byte of it may be on disk in clear when the node encrypts.
    const SECRET: &[u8] = b"a value of a row that only the statement may read back";
    /// What the operator charges to its statement's account while it runs.
    const HELD: usize = 64 << 10;

    type Case = fn(&Path);

    pub fn run() {
        let engine = NodeEngine::start(&EngineConfig { shards: 2, ..EngineConfig::default() })
            .expect("an engine");
        let base = std::env::temp_dir().join(format!("teseladb-sql-spill-{}", std::process::id()));
        let cases: &[(&str, Case)] = &[
            ("a_statement_spills_to_files_of_the_temporary_store_that_go_when_it_ends", in_clear),
            ("a_node_that_encrypts_at_rest_seals_the_files_of_its_statements", sealed),
            ("a_statement_that_fails_leaves_no_file_behind", failed_statement),
            ("the_spill_stops_with_out_of_disk_space_before_the_volume_runs_short", volume_short),
            ("the_files_a_previous_process_left_go_when_the_node_starts", left_at_start),
            ("the_statements_memory_is_in_the_shards_share_with_its_ceiling", share),
        ];
        for (i, (name, case)) in cases.iter().enumerate() {
            let dir = base.join(format!("case-{i}"));
            std::fs::create_dir_all(dir.join("tmp")).expect("the case's data directory");
            let at = Instant::now();
            case(&dir);
            println!("test {name} ... ok ({:?})", at.elapsed());
        }
        engine.stop();
        drop(std::fs::remove_dir_all(&base));
        println!("test result: ok. {} passed", cases.len());
    }

    /// Runs `f` in an engine thread of `shard` and gives its result to the test's thread.
    fn on_shard<T: Send + 'static>(shard: u32, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(
            wait::post(
                shard,
                Box::new(move || {
                    run_in_background(in_thread(move || {
                        drop(tx.send(f()));
                    }));
                })
            ),
            "the engine runs"
        );
        match rx.recv_timeout(LIMIT) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("FAILED: shard {shard} did not answer within {LIMIT:?} ({e})");
                std::process::exit(1);
            }
        }
    }

    fn schema() -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]))
    }

    fn one_row() -> Batch {
        RecordBatch::try_new(schema(), vec![Rc::new(Int64Array::from(vec![1_i64]))])
            .expect("a batch")
    }

    /// The names and the bytes of the files of `dir`.
    fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        (name, std::fs::read(e.path()).unwrap_or_default())
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }

    /// What the operator saw while the statement ran.
    #[derive(Debug, Default, Clone)]
    struct Seen {
        /// The files of the temporary store once both chunks were written.
        files: Vec<(String, Vec<u8>)>,
        /// What the shard's share held then.
        held: u64,
    }

    /// An operator that writes [`SECRET`] to two files, looks at the store, reads the first back, removes it, gives one
    /// row and ends: the second file is left for the driver to remove. With `fail`, it fails after looking.
    #[derive(Debug)]
    struct Spiller {
        stage: u32,
        dir: PathBuf,
        fail: bool,
        seen: Rc<RefCell<Seen>>,
    }

    impl Operator for Spiller {
        fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
            let result = input.take_io();
            self.stage += 1;
            budget.charge(1, 0);
            let write =
                |file| IoRequest::SpillWrite { file: SpillFile(file), chunk: SECRET.to_vec() };
            match (self.stage, result) {
                (1, None) => {
                    env.memory.add(HELD);
                    Step::NeedIo(write(0))
                }
                (2, Some(IoResult::Written { .. })) => Step::NeedIo(write(1)),
                (3, Some(IoResult::Written { .. })) => {
                    *self.seen.borrow_mut() =
                        Seen { files: files(&self.dir), held: memory::held() };
                    if self.fail {
                        env.memory.sub(HELD);
                        return Step::Failed(io_failure(IoResult::Failed {
                            code: 2,
                            message: "the operator gives up".to_owned(),
                        }));
                    }
                    Step::NeedIo(IoRequest::SpillRead { file: SpillFile(0), chunk: 0 })
                }
                (4, Some(IoResult::Bytes(bytes))) if bytes == SECRET => {
                    Step::NeedIo(IoRequest::SpillDelete { file: SpillFile(0) })
                }
                (5, Some(IoResult::Deleted)) => {
                    env.memory.sub(HELD);
                    Step::Output(one_row())
                }
                (6, None) => Step::Done,
                (_, Some(failed @ IoResult::Failed { .. })) => {
                    env.memory.sub(HELD);
                    Step::Failed(io_failure(failed))
                }
                (stage, other) => Step::Failed(io_failure(IoResult::Failed {
                    code: 1,
                    message: format!("stage {stage} got {other:?}"),
                })),
            }
        }

        fn schema(&self) -> SchemaRef {
            schema()
        }

        fn inputs(&self) -> usize {
            0
        }

        fn name(&self) -> &'static str {
            "spiller"
        }
    }

    /// How a case runs its statement.
    #[derive(Clone)]
    struct Run {
        dir: PathBuf,
        ring: Option<CipherMode>,
        space: Option<Space>,
        fail: bool,
    }

    impl Run {
        fn of(dir: &Path) -> Run {
            Run { dir: dir.to_path_buf(), ring: None, space: None, fail: false }
        }
    }

    /// Runs the [`Spiller`] as a statement on shard 1 with the node's temporary store of `run`, and gives its rows or
    /// its error's code with what the operator saw.
    fn statement(run: Run) -> (Result<usize, Option<i32>>, Seen) {
        on_shard(1, move || {
            let tmp = run.dir.join("tmp");
            let ring = run.ring.map(|mode| {
                teseladb_server::at_rest::ring(&[5; teseladb_server::at_rest::KEY_LEN], mode)
            });
            let temp = Arc::new(TempStore::new(tmp.clone(), run.dir.clone(), ring));
            if let Some(space) = run.space {
                temp.measured(space);
            }
            driver::in_sql_group(SHARES, move || {
                let seen = Rc::new(RefCell::new(Seen::default()));
                let op = Spiller { stage: 0, dir: tmp, fail: run.fail, seen: Rc::clone(&seen) };
                let account = memory::account(usize::MAX, 1 << 30);
                let env = Rc::new(StatementEnv::new(1_700_000_000_000_000, 7, account));
                let options = StepOptions::of(&SqlParams::default());
                let rows = driver::drive_here_in(
                    Node::leaf(Box::new(op)),
                    env,
                    (Control::new(None), options),
                    Some(temp),
                )
                .map(|batches| batches.iter().map(RecordBatch::num_rows).sum())
                .map_err(|e| code_of(&e));
                let seen = seen.borrow().clone();
                (rows, seen)
            })
            .get()
            .expect("the statement's thread")
        })
    }

    fn in_clear(dir: &Path) {
        let (rows, seen) = statement(Run::of(dir));
        assert_eq!(rows, Ok(1));
        assert_eq!(seen.files.len(), 2, "two files while it ran: {:?}", seen.files);
        for (name, bytes) in &seen.files {
            assert!(name.starts_with("sql-") && name.ends_with(".run"), "{name}");
            assert_eq!(bytes.as_slice(), SECRET, "in clear on a node that does not encrypt");
        }
        assert!(files(&dir.join("tmp")).is_empty(), "every file went with the statement");
    }

    fn sealed(dir: &Path) {
        for mode in [CipherMode::Cbc, CipherMode::Gcm] {
            let (rows, seen) = statement(Run { ring: Some(mode), ..Run::of(dir) });
            assert_eq!(rows, Ok(1), "{mode:?}: read back through its key");
            assert_eq!(seen.files.len(), 2);
            for (name, bytes) in &seen.files {
                assert!(bytes.len() > SECRET.len(), "{name}: its wrapped key and its trailer");
                assert!(
                    !bytes.windows(16).any(|w| SECRET.windows(16).any(|s| s == w)),
                    "{mode:?} {name}: no piece of the row on disk"
                );
            }
            assert!(files(&dir.join("tmp")).is_empty());
        }
    }

    fn failed_statement(dir: &Path) {
        let (rows, seen) = statement(Run { fail: true, ..Run::of(dir) });
        assert_eq!(rows, Err(Some(INTERNAL_ERROR)), "the operator's error");
        assert_eq!(seen.files.len(), 2);
        assert!(files(&dir.join("tmp")).is_empty(), "its files went even so");
    }

    fn volume_short(dir: &Path) {
        // 15 % free and not a byte more: the first chunk would leave less.
        let floor = Space { free: 150 << 20, total: 1000 << 20 };
        let (rows, seen) = statement(Run { space: Some(floor), ..Run::of(dir) });
        assert_eq!(rows, Err(Some(OUT_OF_DISK_SPACE)));
        assert!(seen.files.is_empty(), "nothing was written");
        // A quarter of the volume in temporary files: the second file does not fit.
        let quarter = Space { free: 1 << 30, total: 4 * SECRET.len() as u64 + 8 };
        let (rows, _) = statement(Run { space: Some(quarter), ..Run::of(dir) });
        assert_eq!(rows, Err(Some(OUT_OF_DISK_SPACE)));
        assert!(files(&dir.join("tmp")).is_empty(), "what it wrote went");
    }

    fn left_at_start(dir: &Path) {
        let tmp = dir.join("tmp");
        std::fs::write(tmp.join("sql-2147483650.run"), SECRET).expect("a file left behind");
        std::fs::write(tmp.join("spill-3.bson"), SECRET).expect("a run left behind");
        // What the node does at its start, before its engine runs.
        let mut disk = teseladb_io::files::BlockingDisk::open(tmp.clone()).expect("the store");
        teseladb_server::spill::clear(&mut disk).expect("cleared");
        assert!(files(&tmp).is_empty());
    }

    fn share(dir: &Path) {
        let (fresh, during, after, ceiling) = on_shard(0, || {
            let fresh = memory::shard_memory();
            let account = memory::account(usize::MAX, 4 * HELD);
            account.add(HELD);
            let during = memory::held();
            account.add(4 * HELD);
            let ceiling = account.check().map_err(|e| e.asks_to_spill());
            account.sub(5 * HELD);
            (fresh, during, memory::held(), ceiling)
        });
        assert_eq!(fresh, None, "a shard without statements reserves nothing");
        assert_eq!(during, HELD as u64);
        assert_eq!(ceiling, Err(true), "at its ceiling the share asks the operators to spill");
        assert_eq!(after, 0, "freed, the block cache takes it back");
        let (rows, seen) = statement(Run::of(dir));
        assert_eq!(rows, Ok(1));
        // The share also counts the buffers the step reserved meanwhile (every buffer reserved during a step is
        // charged to the statement's account), a few bytes over what the operator added.
        assert!(
            seen.held >= HELD as u64,
            "the statement's memory is in its shard's share: {} of {HELD}",
            seen.held
        );
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    cases::run();
}
