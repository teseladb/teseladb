//! A batch is freed on the shard that reserved it (025 T069, FR-036): with statements running, spilling and reading
//! back through the shard's disk executor, the engine's count of frees of memory no shard owns and of frees of another
//! shard's memory does not grow past what the test's own posting of work costs.
//!
//! One engine per process (D4): a program with its own `main`. The posting of a closure from the test's thread and the
//! probe of the counters free some memory across threads themselves, so the case measures that cost with closures that
//! run nothing first, then the same number of closures that run statements, and compares.

#[cfg(target_os = "linux")]
mod cases {
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use teseladb::engine::core::reactor::internal_misc::run_in_background;
    use teseladb::engine::core::thread::async_ as in_thread;
    use teseladb_columns::array::{Int64Array, RecordBatch};
    use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
    use teseladb_io::engine::stats::{EngineProbe, ShardMemory};
    use teseladb_io::engine::{EngineConfig, NodeEngine, wait};
    use teseladb_server::spill::{Space, TempStore};
    use teseladb_server::sql::driver::{self, Control, StepOptions};
    use teseladb_sqlexec::budget::Budget;
    use teseladb_sqlexec::driver::Node;
    use teseladb_sqlexec::operator::{
        Batch, Inputs, IoRequest, IoResult, Operator, SpillFile, StatementEnv, Step,
    };
    use teseladb_sqlexec::spill::io_failure;
    use teseladb_wire::commands::server_params::SqlParams;

    const LIMIT: Duration = Duration::from_secs(60);
    /// The batches each statement makes, spills and reads back.
    const BATCHES: u64 = 64;
    /// The rows of each batch.
    const ROWS: i64 = 1024;
    /// The rounds of work each measure posts to each shard.
    const ROUNDS: usize = 4;

    /// The data directory of the case, made where it is asked for: a path made on the test's thread and moved into a
    /// statement would be memory of no shard freed on the shard when the statement's temporary store goes, a free of
    /// the test's own and not of the statement's.
    fn data_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("teseladb-sql-frees-{}", std::process::id()))
    }

    pub fn run() {
        let engine = NodeEngine::start(&EngineConfig { shards: 2, ..EngineConfig::default() })
            .expect("an engine");
        let dir = data_dir();
        std::fs::create_dir_all(dir.join("tmp")).expect("a data directory");
        let at = Instant::now();
        statements_free_their_batches_where_they_reserved_them(&engine.probe());
        println!(
            "test statements_free_their_batches_where_they_reserved_them ... ok ({:?})",
            at.elapsed()
        );
        engine.stop();
        drop(std::fs::remove_dir_all(&dir));
        println!("test result: ok. 1 passed");
    }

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

    /// The frees of memory no shard owns and of other shards' memory, over the engine's shards.
    fn foreign(probe: &EngineProbe) -> (u64, u64) {
        probe.memory().iter().fold((0, 0), |(foreign, cross), m: &ShardMemory| {
            (foreign + m.foreign_frees, cross + m.cross_cpu_frees)
        })
    }

    fn schema() -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]))
    }

    /// An operator that makes [`BATCHES`] batches; each is spilled as its values' bytes, read back into a new batch
    /// and given.
    #[derive(Debug, Default)]
    struct Churn {
        made: u64,
        file: u64,
    }

    impl Operator for Churn {
        fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _: &StatementEnv) -> Step {
            budget.charge(1, 0);
            match input.take_io() {
                None if self.made == BATCHES => Step::Done,
                None => {
                    self.made += 1;
                    let values: Vec<u8> = (0..ROWS).flat_map(|n| n.to_le_bytes()).collect();
                    Step::NeedIo(IoRequest::SpillWrite {
                        file: SpillFile(self.file),
                        chunk: values,
                    })
                }
                Some(IoResult::Written { chunk, .. }) => {
                    Step::NeedIo(IoRequest::SpillRead { file: SpillFile(self.file), chunk })
                }
                Some(IoResult::Bytes(bytes)) => {
                    let values: Vec<i64> =
                        bytes.as_chunks::<8>().0.iter().map(|b| i64::from_le_bytes(*b)).collect();
                    let batch: Batch = match RecordBatch::try_new(
                        schema(),
                        vec![Rc::new(Int64Array::from(values))],
                    ) {
                        Ok(batch) => batch,
                        Err(e) => return Step::Failed(e.into()),
                    };
                    self.file += 1;
                    Step::Output(batch)
                }
                Some(other) => Step::Failed(io_failure(other)),
            }
        }

        fn schema(&self) -> SchemaRef {
            schema()
        }

        fn inputs(&self) -> usize {
            0
        }

        fn name(&self) -> &'static str {
            "churn"
        }
    }

    /// Runs one [`Churn`] statement on `shard`, spilling to the temporary store of [`data_dir`]; only its count of rows
    /// leaves the shard, and nothing made off the shard goes in: the closure captures nothing, as the closures that
    /// measure the posting alone.
    fn statement(shard: u32) -> usize {
        on_shard(shard, move || {
            let dir = data_dir();
            let temp = Arc::new(TempStore::new(dir.join("tmp"), dir, None));
            // Measured already: a measure of the volume runs off the shard, which is not the statements' work.
            temp.measured(Space { free: 1 << 40, total: 1 << 41 });
            driver::in_sql_group(100.0, move || {
                let account = teseladb_server::sql::memory::account(usize::MAX, usize::MAX);
                let env = Rc::new(StatementEnv::new(0, 1, account));
                let options = StepOptions::of(&SqlParams::default());
                driver::drive_here_in(
                    Node::leaf(Box::new(Churn::default())),
                    env,
                    (Control::new(None), options),
                    Some(temp),
                )
                .map_or(0, |batches| batches.iter().map(RecordBatch::num_rows).sum())
            })
            .get()
            .unwrap_or(0)
        })
    }

    fn statements_free_their_batches_where_they_reserved_them(probe: &EngineProbe) {
        // Warm both shards up: their SQL group, their executor of the temporary store, their share.
        for shard in 0..2 {
            assert_eq!(statement(shard), (BATCHES as usize) * ROWS as usize);
        }
        let start = foreign(probe);
        for _ in 0..ROUNDS {
            for shard in 0..2 {
                assert_eq!(on_shard(shard, || 0_usize), 0);
            }
        }
        let idle = foreign(probe);
        for _ in 0..ROUNDS {
            for shard in 0..2 {
                assert_eq!(statement(shard), (BATCHES as usize) * ROWS as usize);
            }
        }
        let busy = foreign(probe);
        let cost = (idle.0 - start.0, idle.1 - start.1);
        let with_sql = (busy.0 - idle.0, busy.1 - idle.1);
        assert!(
            with_sql.0 <= cost.0 && with_sql.1 <= cost.1,
            "the statements freed memory of no shard or of another shard: {with_sql:?} against {cost:?} for the \
             posting alone"
        );
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    cases::run();
}
