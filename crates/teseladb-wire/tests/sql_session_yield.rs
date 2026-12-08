//! The SQL sessions of a shard while a statement of one of them gives the core back (probador F001): a statement that
//! waits inside `embed()` (the node's models are read from Group 0, a text of level 2 waits for the inference threads)
//! lets other commands of the shard run meanwhile. Those commands read and run the other sessions of the shard: the
//! sessions of the shard must not stay borrowed while a statement runs, or the node aborts with «RefCell already
//! borrowed».
//!
//! The wait is played here without timing: the statement's embedder runs the other commands inside its own call, on
//! the same thread, as the engine would run them while the statement is parked.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_bson::Value;
use teseladb_sql::embed::{EmbedMode, SqlEmbedder, SqlModel};
use teseladb_sql::vars::{VECTOR_READ_AT, VECTOR_READ_AT_INDEXED};
use teseladb_sqlplan::common::{Result as PlanResult, SqlError};
use teseladb_wire::commands::sql::{
    PlainRunner, SqlAnswer, SqlJob, run_job, scan::Snapshot, session_var,
};
use teseladb_wire::error::{CONFLICTING_OPERATION_IN_PROGRESS, CommandError};

/// A model of level 1 of three dimensions.
const NEAR: &str = "acme/near";

/// What the other commands saw while the statement was parked, once.
#[derive(Debug, Default)]
struct Seen {
    /// `vector_read_at` of the other session.
    other_read_at: Option<Option<String>>,
    /// `SHOW vector_read_at` of the other session, run while the statement was parked.
    other_show: Option<Result<SqlAnswer, CommandError>>,
    /// `application_name` of the parked statement's own session.
    own_name: Option<Option<String>>,
    /// A second statement of the parked statement's own session.
    own_again: Option<Result<SqlAnswer, CommandError>>,
}

/// The models of the parked statement: resolving one runs the other commands of the shard first, as the engine does
/// while the statement waits for Group 0.
struct Parking {
    own: Vec<u8>,
    other: Vec<u8>,
    seen: Rc<RefCell<Option<Seen>>>,
}

impl Parking {
    /// The other commands of the shard, run once.
    fn others_run(&self) {
        if self.seen.borrow().is_some() {
            return;
        }
        let other_read_at = session_var(&self.other, VECTOR_READ_AT);
        let other_show = run_job(job("SHOW vector_read_at", Some(&self.other)), &mut PlainRunner);
        let own_name = session_var(&self.own, "application_name");
        let own_again = run_job(job("SHOW application_name", Some(&self.own)), &mut PlainRunner);
        *self.seen.borrow_mut() = Some(Seen {
            other_read_at: Some(other_read_at),
            other_show: Some(other_show),
            own_name: Some(own_name),
            own_again: Some(own_again),
        });
    }
}

impl SqlEmbedder for Parking {
    fn model(&mut self, name: &str) -> PlanResult<SqlModel> {
        self.others_run();
        match name {
            NEAR => Ok(SqlModel { dimensions: 3, at_planning: true, rows_per_statement: None }),
            other => Err(SqlError::Plan(format!("embedding model not found: {other}"))),
        }
    }

    fn embed(
        &mut self,
        _name: &str,
        _mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> PlanResult<()> {
        self.others_run();
        for text in texts {
            out.extend([text.chars().count() as f32, 1.0, 1.0]);
        }
        Ok(())
    }
}

/// A statement of `sql` in the session of `lsid`, with nothing to read.
fn job(sql: &str, lsid: Option<&[u8]>) -> SqlJob {
    SqlJob {
        statement: teseladb_sql::statement::Analysed::parse_all(sql).unwrap().remove(0),
        database: "db".to_owned(),
        session: lsid.map(<[u8]>::to_vec),
        parameters: Vec::new(),
        tables: Vec::new(),
        now_micros: 0,
        seed: 0,
        params: teseladb_wire::commands::server_params::SqlParams::default(),
        user: None,
        concern: teseladb_range::read::ReadConcern::Local,
        after_cluster_time: None,
        parameter_types: false,
        reader: Box::new(Snapshot::default()),
        explain: None,
        introspection: None,
        interrupt: None,
        searcher: None,
        passages: None,
        embedder: None,
    }
}

/// The value of the only row of the `SHOW` of a variable `answer` is: its last column, after the variable's name.
fn single(answer: &SqlAnswer) -> Value {
    assert_eq!(answer.rows.len(), 1, "one row: {answer:?}");
    answer.rows[0].iter().last().map(|(_, v)| v.clone()).expect("a column")
}

#[test]
fn other_sessions_of_the_shard_run_while_a_statement_waits_inside_embed() {
    let own = vec![1_u8; 16];
    let other = vec![2_u8; 16];
    run_job(job("SET vector_read_at = 'indexed'", Some(&other)), &mut PlainRunner).unwrap();
    run_job(job("SET application_name = 'parked'", Some(&own)), &mut PlainRunner).unwrap();

    let seen = Rc::new(RefCell::new(None));
    let parking = Parking { own: own.clone(), other: other.clone(), seen: Rc::clone(&seen) };
    let parked = SqlJob {
        embedder: Some(Box::new(parking)),
        ..job("SELECT embed('acme/near', 'river 1 stone') AS v", Some(&own))
    };
    let answer = run_job(parked, &mut PlainRunner).expect("the parked statement answers");
    assert_eq!(answer.rows.len(), 1);

    let seen = seen.borrow_mut().take().expect("the other commands ran while the statement waited");
    // The other session reads and runs as it was left.
    assert_eq!(seen.other_read_at, Some(Some(VECTOR_READ_AT_INDEXED.to_owned())));
    let shown = seen.other_show.expect("ran").expect("the other session runs its statement");
    assert_eq!(single(&shown), Value::String(VECTOR_READ_AT_INDEXED.to_owned()));
    // The parked session's variables read as its last statement left them.
    assert_eq!(seen.own_name, Some(Some("parked".to_owned())));
    // A second statement of the parked session itself is refused while the first runs, not run over it.
    let again = seen.own_again.expect("ran").expect_err("the session runs a statement already");
    assert_eq!(again.code, CONFLICTING_OPERATION_IN_PROGRESS);

    // Once the statement answered, its session is back with what it held.
    assert_eq!(session_var(&own, "application_name"), Some("parked".to_owned()));
    let shown = run_job(job("SHOW application_name", Some(&own)), &mut PlainRunner).unwrap();
    assert_eq!(single(&shown), Value::String("parked".to_owned()));
}

#[test]
fn a_statement_that_fails_gives_its_session_back() {
    let own = vec![3_u8; 16];
    run_job(job("SET application_name = 'kept'", Some(&own)), &mut PlainRunner).unwrap();
    let failing = run_job(job("SELECT embed('acme/none', 'x')", Some(&own)), &mut PlainRunner);
    assert!(failing.is_err(), "a statement without models refuses embed()");
    let shown = run_job(job("SHOW application_name", Some(&own)), &mut PlainRunner).unwrap();
    assert_eq!(single(&shown), Value::String("kept".to_owned()));
}
