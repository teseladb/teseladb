//! A node whose answers a test writes, which records what it is asked for.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::collections::VecDeque;

use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_rest::api::Executor;
use teseladb_rest::error::{BAD_VALUE, CommandError};
use teseladb_rest::statement::{Ask, Batch, Column};

const TEXT: u32 = 25;
const INT4: u32 = 23;

/// What a node was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Run(String, Ask),
    Next(i64, usize),
    Kill(i64),
}

/// The node 7.
#[derive(Default)]
pub struct Fake {
    pub answers: VecDeque<Result<Batch, CommandError>>,
    pub asked: Vec<Asked>,
    pub forwarded: Vec<u64>,
    /// What runs while a statement does.
    pub meanwhile: Option<Box<dyn FnMut()>>,
}

/// The rows `(n, 't<n>')` of some numbers, with the cursor of the next ones. That of 2 has a null.
pub fn batch(numbers: std::ops::RangeInclusive<i32>, cursor: i64) -> Batch {
    let column = |name: &str, kind, type_name: &str| Column {
        name: name.into(),
        kind,
        type_name: type_name.into(),
    };
    let row = |n: i32| {
        vec![Some(n.to_string().into_bytes()), (n != 2).then(|| format!("t{n}").into_bytes())]
    };
    Batch {
        columns: vec![column("n", INT4, "integer"), column("t", TEXT, "text")],
        rows: numbers.map(row).collect(),
        cursor,
    }
}

pub fn refusal(text: &str) -> CommandError {
    CommandError::new(BAD_VALUE, text)
}

impl Fake {
    pub fn with(answers: impl IntoIterator<Item = Result<Batch, CommandError>>) -> Fake {
        Fake { answers: answers.into_iter().collect(), ..Fake::default() }
    }

    fn answer(&mut self) -> Result<Batch, CommandError> {
        if let Some(act) = self.meanwhile.as_mut() {
            act();
        }
        self.answers.pop_front().unwrap_or_else(|| Ok(batch(1..=1, 0)))
    }
}

impl Executor for Fake {
    fn run(&mut self, database: &str, ask: Ask) -> Result<Batch, CommandError> {
        self.asked.push(Asked::Run(database.to_owned(), ask));
        self.answer()
    }

    fn next(&mut self, id: i64, rows: usize) -> Result<Batch, CommandError> {
        self.asked.push(Asked::Next(id, rows));
        self.answer()
    }

    fn kill(&mut self, id: i64) -> Result<(), CommandError> {
        self.asked.push(Asked::Kill(id));
        Ok(())
    }

    fn node(&self) -> u64 {
        7
    }

    fn forward(&mut self, node: u64, _: &Request) -> Option<Response> {
        self.forwarded.push(node);
        None
    }
}
