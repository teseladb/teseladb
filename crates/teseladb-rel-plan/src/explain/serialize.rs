//! Turns the rows into what the client would get, and counts it. Translated from commands/explain_dr.c of the reference (see
//! NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::{get_type_binary_output_info, get_type_output_info};
use teseladb_rel_core::fmgr::{FnCall, FnInfo, FnState};
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Oid, Row, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::pipeline::Dest;

use super::format::Output;
use super::state::{Options, Serialize};
use super::usage::{buffers, has_buffers, kilobytes, millis};

/// What a row takes in a message before its columns: how many there are.
const ROW: u64 = 2;
/// What a column takes before its value: its length.
const COLUMN: u64 = 4;

/// What it took.
#[derive(Clone, Copy, Default)]
pub(super) struct Metrics {
    bytes: u64,
    time: u64,
    usage: Usage,
}

/// The function that writes the values of a column, with what it keeps between two calls.
struct Writes {
    info: Rc<FnInfo>,
    state: FnState,
}

/// Takes the rows of a plan.
pub(super) struct Serializer {
    kind: Serialize,
    timing: bool,
    buffers: bool,
    columns: Vec<Writes>,
    pub metrics: Metrics,
}

impl Serializer {
    pub fn new(o: &Options) -> Serializer {
        Serializer {
            kind: o.serialize,
            timing: o.timing,
            buffers: o.buffers,
            columns: Vec::new(),
            metrics: Metrics::default(),
        }
    }

    fn write(&mut self, s: &mut Session, row: &Row) -> SqlResult<()> {
        let mut bytes = ROW;
        for (value, column) in row.0.iter().zip(&mut self.columns) {
            bytes += COLUMN;
            let Some(value) = value else { continue };
            let args = &[Some(value.clone())];
            let Writes { info, state } = column;
            let call = &mut FnCall { args, collation: Oid::INVALID, info, state };
            if let Some(text) = s.invoke(call)? {
                // The value of the function has its length before it, as that of any text.
                bytes += text.as_bytes()?.len() as u64;
            }
        }
        self.metrics.bytes += bytes;
        Ok(())
    }
}

impl Dest for Serializer {
    fn start(&mut self, s: &mut Session, desc: &Rc<TupleDesc>) -> SqlResult<()> {
        self.columns = Vec::with_capacity(desc.len());
        for column in &desc.attributes {
            let function = if self.kind == Serialize::Binary {
                get_type_binary_output_info(s, column.type_oid)?.0
            } else {
                get_type_output_info(s, column.type_oid)?.0
            };
            self.columns.push(Writes { info: s.function(function)?, state: FnState::default() });
        }
        Ok(())
    }

    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        let env = s.env();
        let start = if self.timing { env.now() } else { 0 };
        let before = *s.slot::<Usage>();
        self.write(s, row)?;
        if self.timing {
            self.metrics.time += env.now().saturating_sub(start).unsigned_abs();
        }
        if self.buffers {
            let usage = s.slot::<Usage>().since(before);
            self.metrics.usage = self.metrics.usage.plus(usage);
        }
        Ok(true)
    }
}

/// `ExplainPrintSerialize`.
pub(super) fn print(out: &mut Output, o: &Options, metrics: &Metrics, timed_io: bool) {
    let format = if o.serialize == Serialize::Binary { "binary" } else { "text" };
    let (time, volume) = (millis(metrics.time), kilobytes(metrics.bytes));
    out.open("Serialization", Some("Serialization"), true);
    if out.is_text() {
        let time = if o.timing { format!("time={time:.3} ms  ") } else { String::new() };
        out.indent_text();
        out.push(&format!("Serialization: {time}output={volume}kB  format={format}\n"));
        if o.buffers && has_buffers(out, &metrics.usage) {
            out.indent += 1;
            buffers(out, &metrics.usage, timed_io);
            out.indent -= 1;
        }
    } else {
        if o.timing {
            out.float("Time", Some("ms"), time, 3);
        }
        out.number("Output Volume", Some("kB"), volume);
        out.string("Format", format);
        if o.buffers {
            buffers(out, &metrics.usage, timed_io);
        }
    }
    out.close("Serialization", true);
}
