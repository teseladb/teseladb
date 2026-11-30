//! The statements that the `sql` command's cursors read (025 T229, FR-025, FR-038, FR-074, FR-076).
//!
//! A statement's engine thread does not end with its plan: it stays in its shard, in the SQL's scheduling group, with
//! the statement's operators, their memory account and their spill files, parked on the asks of its cursor. Each ask
//! (the `sql` command's first batch, each `getMore`, wherever its connection runs) steps the operators until they give
//! their next batch, with the asking command's deadline and `killOp` flag, and answers it as rows, or as the messages
//! of the Arrow stream with the types the statement gave them. While it waits for the next ask the statement holds no
//! place of the node's queue: it takes one again for each ask (FR-038).
//!
//! The statement ends, and lets go of its operators, its memory and its files, when its rows end, when a step fails,
//! when the GC threshold of a range it reads passed its mark (`SnapshotTooOld`, 239, at the next ask: an open cursor
//! does not hold the history back, [`super::horizon`]), and when its cursor lets it go: `killCursors`, the cursor timeout of an idle cursor, a session that ends, an error
//! of a `getMore` — the last handle of the statement ([`Live`]) drops and its thread sees that no ask can come.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use teseladb_bson::Document;
use teseladb_io::engine::answer;
use teseladb_sqlexec::operator::Batch;
use teseladb_sqlplan::common::SqlError;
use teseladb_wire::commands::sql::{
    Opened, Runner, SqlAnswer, SqlJob, SqlLimits, SqlPart, SqlRows, SqlShape, SqlStream, SqlWant,
    command_error, open_job,
};
use teseladb_wire::error::{CommandError, INTERNAL_ERROR};

use super::admission::{self, Permit};
use super::driver::{Control, Drive, StepOptions};
use super::horizon::Horizon;
use super::metrics;
use super::ports::{self, Column};
use crate::spill::TempStore;
use crate::sql_dist::SpreadRun;

/// Rows the roots of the statements of the cursors gave since the process started.
static ROWS_PRODUCED: AtomicU64 = AtomicU64::new(0);
/// Statements opened for a cursor whose thread still holds them.
static OPEN: AtomicU64 = AtomicU64::new(0);

/// The rows the statements of the cursors made since the process started: what their operators computed, which a
/// cursor that is not read further does not grow.
#[must_use]
pub fn rows_produced() -> u64 {
    ROWS_PRODUCED.load(Ordering::Relaxed)
}

/// The statements whose operators wait in their shard for their cursor, or run for one of its asks.
#[must_use]
pub fn open_statements() -> u64 {
    OPEN.load(Ordering::Relaxed)
}

/// One ask of a cursor to its statement.
pub struct Ask {
    want: SqlWant,
    limits: SqlLimits,
    /// The deadline of the asking command, taken from its time left when it asked.
    deadline: Option<std::time::Instant>,
    reply: answer::Sender<Result<SqlPart, CommandError>>,
}

/// What the statement's thread answers once it planned the statement.
#[derive(Debug)]
pub enum Head {
    /// The whole answer: the `explain` command's document.
    Whole(SqlAnswer),
    /// Its rows come as the cursor asks; its columns.
    Stream {
        /// The names, made unique, and the types of its columns.
        columns: Vec<(String, String)>,
    },
}

/// What the statement's thread holds besides its plan.
pub struct Serving {
    /// Its place in the node's queue, held until its first ask is answered.
    pub permit: Permit,
    /// The places of the queue (`sqlMaxConcurrentStatements`), to take one again for each later ask.
    pub limit: usize,
    /// The budget of each step.
    pub options: StepOptions,
    /// The node's temporary store its operators spill to; in memory without one.
    pub temp: Option<Arc<TempStore>>,
    /// The statement's mark and its ranges, which each ask checks the ranges still keep (FR-023).
    pub horizon: Horizon,
    /// The port the statement came by, which counts how it ended (`teseladb_sql_statements_total{port}`).
    pub port: metrics::Port,
}

/// The handle of a statement that a cursor holds: its asks go to the statement's thread, on its shard, from any
/// thread. Dropping the last one ends the statement.
#[derive(Debug)]
pub struct Live {
    asks: Mutex<answer::Sender<Ask>>,
}

impl Live {
    /// The cursor's handle of the statement whose thread receives `asks`.
    #[must_use]
    pub fn rows(asks: answer::Sender<Ask>) -> SqlRows {
        SqlRows(Arc::new(Live { asks: Mutex::new(asks) }))
    }
}

fn ended() -> CommandError {
    CommandError::new(INTERNAL_ERROR, "the statement of the cursor has ended")
}

impl SqlStream for Live {
    fn more(&self, want: SqlWant, limits: SqlLimits) -> Result<SqlPart, CommandError> {
        // The answer comes back to this thread's shard, where this engine thread waits parked.
        let (reply, answered) = answer::channel::<Result<SqlPart, CommandError>>();
        let deadline = limits.time_left.map(|left| std::time::Instant::now() + left);
        let sent = self.asks.lock().unwrap_or_else(PoisonError::into_inner).send(Ask {
            want,
            limits,
            deadline,
            reply,
        });
        if sent.is_err() {
            return Err(ended());
        }
        answered.recv().unwrap_or_else(|_| Err(ended()))
    }
}

/// The rows of a statement, as its plan left them.
#[expect(
    clippy::large_enum_variant,
    reason = "one value per open statement, and the tree of operators is the common case"
)]
enum Rows {
    /// Its tree of operators on this shard.
    Tree(Option<Drive>),
    /// Its plan spread over ranges, with the exchanges that gather its fragments.
    Spread(Box<SpreadRun>),
    /// Batches computed with the plan.
    Batches(VecDeque<Batch>),
    /// Rows the plan answered as documents (`SHOW TABLES`, `SHOW COLUMNS`, `EXPLAIN`), with their columns.
    Documents(VecDeque<Document>, Vec<Column>),
}

/// What a statement's batch becomes for an ask.
enum Given {
    Batch(Batch),
    Documents(Vec<Document>, Vec<Column>),
}

impl Rows {
    /// The next batch, stepping the operators with `control`; `true` once nothing follows it.
    fn next(
        &mut self,
        control: &Control,
        options: StepOptions,
    ) -> Result<(Option<Given>, bool), SqlError> {
        match self {
            Rows::Tree(slot) => loop {
                let Some(drive) = slot.take() else { return Ok((None, true)) };
                let (back, given) = drive.next_here(control.clone(), options);
                *slot = back;
                match given? {
                    Some(batch) if batch.num_rows() == 0 => {}
                    Some(batch) => return Ok((Some(Given::Batch(batch)), false)),
                    None => return Ok((None, true)),
                }
            },
            Rows::Spread(run) => loop {
                match run.next_batch(control, options)? {
                    Some(batch) if batch.num_rows() == 0 => {}
                    Some(batch) => return Ok((Some(Given::Batch(batch)), false)),
                    None => return Ok((None, true)),
                }
            },
            Rows::Batches(batches) => {
                let batch = batches.pop_front().map(Given::Batch);
                Ok((batch, batches.is_empty()))
            }
            Rows::Documents(documents, columns) => {
                let all: Vec<Document> = documents.drain(..).collect();
                let given = (!all.is_empty()).then(|| Given::Documents(all, columns.clone()));
                Ok((given, true))
            }
        }
    }

    /// Lets go of the operators, their memory and their spill files; the fragments of a spread plan learn how the
    /// statement ended: done, failed, or let go by its cursor (cancelled).
    fn end(self, ended: &Ended) {
        match self {
            Rows::Tree(Some(drive)) => drive.clear_here(),
            Rows::Spread(run) => match ended {
                Ended::Done => (*run).finish(None),
                Ended::Failed(error) => (*run).finish(Some(error)),
                // Dropped before its end, it ends its fragments as cancelled.
                Ended::Released => drop(run),
            },
            Rows::Tree(None) | Rows::Batches(_) | Rows::Documents(..) => {}
        }
    }
}

/// How the statement of a cursor ended.
enum Ended {
    /// Its rows ended.
    Done,
    /// A step failed with this error.
    Failed(SqlError),
    /// Its cursor let it go before its rows ended: `killCursors`, the cursor timeout, a session or a client that went,
    /// a node that stops.
    Released,
}

/// The columns of the ports' converter for the columns of a whole answer.
fn port_columns(columns: &[(String, String)]) -> Vec<Column> {
    columns.iter().map(|(name, ty)| Column { name: name.clone(), type_text: ty.clone() }).collect()
}

/// The rows of `opened` and their columns and Arrow schema, or the answer it gives whole.
fn rows_of_plan(
    opened: Opened,
    temp: Option<Arc<TempStore>>,
) -> Result<Result<(SqlShape, Rows), SqlAnswer>, CommandError> {
    Ok(Ok(match opened {
        Opened::Answer(answer) if answer.explained.is_some() => return Ok(Err(answer)),
        Opened::Answer(answer) => {
            // Rows made as documents while the plan was made: in Arrow they take the types the ports announce.
            let columns = port_columns(&answer.columns);
            let shape = SqlShape::with(answer.columns, ports::columns_schema(&columns));
            (shape, Rows::Documents(answer.rows.into(), columns))
        }
        Opened::Batches { schema, batches } => {
            (SqlShape::of(&schema), Rows::Batches(batches.into()))
        }
        Opened::Tree { root, env } => {
            let drive = Drive::in_temp(root, env, temp).map_err(|e| command_error(&e))?;
            (SqlShape::of(&drive.schema()), Rows::Tree(Some(drive)))
        }
        Opened::Running { schema, rows } => {
            let run = rows.downcast::<SpreadRun>().map_err(|_| {
                CommandError::new(INTERNAL_ERROR, "a statement opened by another runner")
            })?;
            (SqlShape::of(&schema), Rows::Spread(run))
        }
    }))
}

/// Plans `job` with `runner` in this engine thread (the statement's, in the SQL's group), answers `head` with its
/// columns, then serves the asks of its cursor from `asks` until its rows end, a step fails or the cursor lets it go.
pub fn serve(
    job: SqlJob,
    runner: &mut dyn Runner,
    serving: Serving,
    head: &answer::Sender<Result<Head, CommandError>>,
    asks: &answer::Receiver<Ask>,
) {
    let Serving { permit, limit, options, temp, horizon, port } = serving;
    // Each `send` whose result is dropped below answers a receiver that may be gone (the command that asked was
    // interrupted, or its connection ended): a send fails only then, nobody waits for that answer any more, and the
    // statement's own end is counted in the metrics either way.
    let planned = open_job(job, runner).and_then(|opened| rows_of_plan(opened, temp));
    let (shape, rows) = match planned {
        Err(e) => {
            metrics::finished(port, false);
            let _ = head.send(Err(e));
            return;
        }
        Ok(Err(answer)) => {
            metrics::finished(port, true);
            let _ = head.send(Ok(Head::Whole(answer)));
            return;
        }
        Ok(Ok(planned)) => planned,
    };
    OPEN.fetch_add(1, Ordering::Relaxed);
    let mut statement = Statement { rows, shape, options, horizon };
    let columns = statement.shape.columns.clone();
    let ended = if head.send(Ok(Head::Stream { columns })).is_err() {
        // Nobody took the cursor.
        Ended::Released
    } else {
        statement.answer_asks(asks, permit, limit)
    };
    let Statement { rows, .. } = statement;
    rows.end(&ended);
    OPEN.fetch_sub(1, Ordering::Relaxed);
    match ended {
        Ended::Done => metrics::finished(port, true),
        Ended::Failed(_) => metrics::finished(port, false),
        Ended::Released => metrics::killed(port),
    }
}

/// A statement whose thread answers its cursor's asks.
struct Statement {
    rows: Rows,
    shape: SqlShape,
    options: StepOptions,
    horizon: Horizon,
}

impl Statement {
    /// Answers the asks until the rows end, a step fails (its error) or no ask can come (released).
    fn answer_asks(&mut self, asks: &answer::Receiver<Ask>, permit: Permit, limit: usize) -> Ended {
        let mut permit = Some(permit);
        // Without a sender left the cursor let the statement go: it ends here.
        while let Ok(ask) = asks.recv() {
            let control = Control::with_killer(
                ask.deadline,
                ask.limits.interrupt.clone().unwrap_or_default(),
            );
            // A mark the GC threshold of a range passed ends the statement, whatever its next rows read (FR-023):
            // an open cursor does not hold the history back.
            if !ask.want.empty
                && let Err(e) = self.horizon.check(ask.deadline)
            {
                let _ = ask.reply.send(Err(e.clone()));
                return Ended::Failed(sql_error(e));
            }
            let placed = match (permit.take(), ask.want.empty) {
                (Some(p), _) => Ok(Some(p)),
                // An ask that takes nothing needs no place.
                (None, true) => Ok(None),
                (None, false) => admission::acquire(limit, ask.deadline).map(Some),
            };
            let part = placed.and_then(|p| {
                let part = self.part(ask.want, &control);
                // Between two asks the statement holds no place (FR-038).
                drop(p);
                part
            });
            match part {
                Ok(part) => {
                    let done = part.done;
                    let _ = ask.reply.send(Ok(part));
                    if done {
                        return Ended::Done;
                    }
                }
                Err(e) => {
                    let _ = ask.reply.send(Err(command_error(&e)));
                    return Ended::Failed(e);
                }
            }
        }
        Ended::Released
    }

    /// The answer to one ask: the next batch as rows or as Arrow messages, the schema's message first at the first
    /// ask for Arrow.
    fn part(&mut self, want: SqlWant, control: &Control) -> Result<SqlPart, SqlError> {
        if want.empty {
            return Ok(SqlPart::default());
        }
        control.check()?;
        let (given, done) = self.rows.next(control, self.options)?;
        match given {
            None => self.shape.part(want, None, done).map_err(sql_error),
            Some(Given::Batch(batch)) => {
                ROWS_PRODUCED.fetch_add(batch.num_rows() as u64, Ordering::Relaxed);
                self.shape.part(want, Some(&batch), done).map_err(sql_error)
            }
            Some(Given::Documents(rows, columns)) => {
                ROWS_PRODUCED.fetch_add(rows.len() as u64, Ordering::Relaxed);
                if want.arrow {
                    let batch = ports::arrow_batch(&columns, &rows)
                        .map_err(|e| SqlError::Internal(e.to_string()))?;
                    return self.shape.part(want, Some(&batch), done).map_err(sql_error);
                }
                let mut part = self.shape.part(want, None, done).map_err(sql_error)?;
                part.documents.extend(rows);
                Ok(part)
            }
        }
    }
}

/// A command's error carried as the statement's, keeping its code for the cursor's answer.
fn sql_error(e: CommandError) -> SqlError {
    let coded = teseladb_sqlexec::error::CodedError {
        code: e.code.code,
        name: e.code.name,
        message: e.errmsg,
        retryable: false,
    };
    SqlError::External(Box::new(coded))
}
