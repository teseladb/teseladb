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
//! and when its cursor lets it go: `killCursors`, the cursor timeout of an idle cursor, a session that ends, an error
//! of a `getMore` — the last handle of the statement ([`Live`]) drops and its thread sees that no ask can come.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use teseladb_bson::Document;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_io::engine::answer;
use teseladb_sqlexec::operator::Batch;
use teseladb_sqlplan::common::SqlError;
use teseladb_wire::commands::sql::{
    Opened, Runner, SqlAnswer, SqlJob, SqlLimits, SqlPart, SqlRows, SqlStream, SqlWant,
    arrow_documents, arrow_schema, arrow_schema_document, columns_of, command_error, open_job,
    rows_of,
};
use teseladb_wire::error::{CommandError, INTERNAL_ERROR};

use super::admission::{self, Permit};
use super::driver::{Control, Drive, StepOptions};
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
        let sent = self.asks.lock().unwrap_or_else(PoisonError::into_inner).send(Ask {
            want,
            limits,
            reply,
        });
        if sent.is_err() {
            return Err(ended());
        }
        answered.recv().unwrap_or_else(|_| Err(ended()))
    }
}

/// The rows of a statement, as its plan left them.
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
    /// statement ended.
    fn end(self, error: Option<&SqlError>) {
        match self {
            Rows::Tree(Some(drive)) => drive.clear_here(),
            Rows::Spread(run) => (*run).finish(error),
            Rows::Tree(None) | Rows::Batches(_) | Rows::Documents(..) => {}
        }
    }
}

/// The columns of the ports' converter for the columns of a whole answer.
fn port_columns(columns: &[(String, String)]) -> Vec<Column> {
    columns.iter().map(|(name, ty)| Column { name: name.clone(), type_text: ty.clone() }).collect()
}

/// The rows of `opened` and their columns and Arrow schema, or the answer it gives whole.
fn rows_of_plan(
    opened: Opened,
    temp: Option<Arc<TempStore>>,
) -> Result<Result<(Vec<(String, String)>, SchemaRef, Rows), SqlAnswer>, CommandError> {
    let shaped = |schema: &SchemaRef| {
        let columns = columns_of(schema);
        let arrow = arrow_schema(schema, &columns);
        (columns, arrow)
    };
    Ok(Ok(match opened {
        Opened::Answer(answer) if answer.explained.is_some() => return Ok(Err(answer)),
        Opened::Answer(answer) => {
            // Rows made as documents while the plan was made: in Arrow they take the types the ports announce.
            let columns = port_columns(&answer.columns);
            let arrow = ports::arrow_schema(&columns);
            (answer.columns, arrow, Rows::Documents(answer.rows.into(), columns))
        }
        Opened::Batches { schema, batches } => {
            let (columns, arrow) = shaped(&schema);
            (columns, arrow, Rows::Batches(batches.into()))
        }
        Opened::Tree { root, env } => {
            let drive = Drive::in_temp(root, env, temp).map_err(|e| command_error(&e))?;
            let (columns, arrow) = shaped(&drive.schema());
            (columns, arrow, Rows::Tree(Some(drive)))
        }
        Opened::Running { schema, rows } => {
            let run = rows.downcast::<SpreadRun>().map_err(|_| {
                CommandError::new(INTERNAL_ERROR, "a statement opened by another runner")
            })?;
            let (columns, arrow) = shaped(&schema);
            (columns, arrow, Rows::Spread(run))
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
    let Serving { permit, limit, options, temp } = serving;
    let planned = open_job(job, runner).and_then(|opened| rows_of_plan(opened, temp));
    let (columns, arrow, rows) = match planned {
        Err(e) => {
            metrics::finished(metrics::Port::Wire, false);
            let _ = head.send(Err(e));
            return;
        }
        Ok(Err(answer)) => {
            metrics::finished(metrics::Port::Wire, true);
            let _ = head.send(Ok(Head::Whole(answer)));
            return;
        }
        Ok(Ok(planned)) => planned,
    };
    OPEN.fetch_add(1, Ordering::Relaxed);
    let mut statement = Statement { rows, columns, arrow, schema_given: false, options };
    let failed = if head.send(Ok(Head::Stream { columns: statement.columns.clone() })).is_err() {
        None
    } else {
        statement.answer_asks(asks, permit, limit)
    };
    statement.rows.end(failed.as_ref());
    OPEN.fetch_sub(1, Ordering::Relaxed);
    metrics::finished(metrics::Port::Wire, failed.is_none());
}

/// A statement whose thread answers its cursor's asks.
struct Statement {
    rows: Rows,
    columns: Vec<(String, String)>,
    arrow: SchemaRef,
    /// Whether the schema's message went with an ask for Arrow.
    schema_given: bool,
    options: StepOptions,
}

impl Statement {
    /// Answers the asks until the rows end, a step fails (its error) or no ask can come.
    fn answer_asks(
        &mut self,
        asks: &answer::Receiver<Ask>,
        permit: Permit,
        limit: usize,
    ) -> Option<SqlError> {
        let mut permit = Some(permit);
        // Without a sender left the cursor let the statement go: it ends here.
        while let Ok(ask) = asks.recv() {
            let control = Control::with_killer(
                ask.limits.deadline,
                ask.limits.interrupt.clone().unwrap_or_default(),
            );
            let placed = match (permit.take(), ask.want.empty) {
                (Some(p), _) => Ok(Some(p)),
                // An ask that takes nothing needs no place.
                (None, true) => Ok(None),
                (None, false) => admission::acquire(limit, ask.limits.deadline).map(Some),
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
                        return None;
                    }
                }
                Err(e) => {
                    let _ = ask.reply.send(Err(command_error(&e)));
                    return Some(e);
                }
            }
        }
        None
    }

    /// The answer to one ask: the next batch as rows or as Arrow messages, the schema's message first at the first
    /// ask for Arrow.
    fn part(&mut self, want: SqlWant, control: &Control) -> Result<SqlPart, SqlError> {
        if want.empty {
            return Ok(SqlPart::default());
        }
        control.check()?;
        let (given, done) = self.rows.next(control, self.options)?;
        let mut documents = Vec::new();
        if want.arrow && !self.schema_given {
            documents.push(arrow_schema_document(&self.arrow).map_err(sql_error)?);
            self.schema_given = true;
        }
        match given {
            None => {}
            Some(Given::Batch(batch)) => {
                ROWS_PRODUCED.fetch_add(batch.num_rows() as u64, Ordering::Relaxed);
                let made = if want.arrow {
                    arrow_documents(&batch, &self.arrow)
                } else {
                    rows_of(&batch, &self.columns)
                };
                documents.extend(made.map_err(sql_error)?);
            }
            Some(Given::Documents(rows, columns)) => {
                ROWS_PRODUCED.fetch_add(rows.len() as u64, Ordering::Relaxed);
                if want.arrow {
                    let batch = ports::arrow_batch(&columns, &rows)
                        .map_err(|e| SqlError::Internal(e.to_string()))?;
                    documents.extend(arrow_documents(&batch, &self.arrow).map_err(sql_error)?);
                } else {
                    documents.extend(rows);
                }
            }
        }
        Ok(SqlPart { documents, done })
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
