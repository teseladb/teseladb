//! What a session of the relational layer has around it (036 FR-009): the clock, the turn of the shard, the log of the node
//! and the settings of the cluster. The connections add their client.

use std::rc::Rc;
use std::time::Duration;

use teseladb_io::engine::wait;
use teseladb_rel_core::{Severity, SqlError, SqlResult};
use teseladb_rel_parse::lexer::without_values;
use teseladb_rel_session::channel::{Moment, Port};
use teseladb_rel_session::node::shared;
use teseladb_sqlwire::rel::frame::Message;

use super::side::Side;
use super::{now, random};
use crate::log::{Level, Pending, defer_at, defer_failure, json_string};
use crate::sql_thread;

/// The settings of the cluster at a moment.
pub(super) fn settings(side: &Rc<Side>, at: Moment) -> Vec<(String, String)> {
    match at {
        Moment::Started => side.node.started.get().cloned().unwrap_or_default(),
        Moment::Reloaded => side.node.reloaded.get().to_vec(),
        Moment::Written => shared::settings(&side.cluster(), &side.node.root).unwrap_or_else(|e| {
            defer_failure(Level::Warn, "The settings of the cluster could not be read", &e);
            side.node.reloaded.get().to_vec()
        }),
    }
}

/// How the node calls the severity of a message.
fn level(severity: Severity) -> Level {
    match severity {
        Severity::Debug(_) => Level::Debug,
        Severity::Log | Severity::Info | Severity::Notice => Level::Info,
        Severity::Warning => Level::Warn,
        Severity::Error | Severity::Fatal => Level::Error,
    }
}

/// Writes a message to the log of the node.
pub(super) fn log(message: &SqlError) {
    log_with(message, None);
}

/// Writes a message to the log of the node, with the text of the statement that failed if it is wanted.
pub(super) fn log_with(message: &SqlError, statement: Option<&str>) {
    let mut attr = String::from("{\"code\":");
    json_string(&mut attr, message.code.as_str());
    let fields = &message.fields;
    let context = Some(fields.context.join("\n")).filter(|c| !c.is_empty());
    let detail = message.log_detail();
    let all = [
        ("detail", detail.as_deref()),
        ("hint", fields.hint.as_deref()),
        ("context", context.as_deref()),
        ("statement", statement),
    ];
    for (name, text) in all {
        if let Some(text) = text {
            attr.push_str(",\"");
            attr.push_str(name);
            attr.push_str("\":");
            json_string(&mut attr, text);
        }
    }
    attr.push('}');
    defer_at(level(message.severity), Pending { id: 0, msg: message.message.clone(), attr });
}

/// The surroundings of a session of the shard itself, which has no client.
pub(super) struct CorePort {
    pub(super) side: Rc<Side>,
    /// Whether its work can be long, so that it ends when the node stops.
    pub(super) is_long: bool,
}

impl Port for CorePort {
    fn backend(&self) -> i32 {
        0
    }

    fn send(&self, bytes: &mut Vec<u8>) -> SqlResult<()> {
        bytes.clear();
        Ok(())
    }

    fn receive(&self) -> SqlResult<Option<Message>> {
        Ok(None)
    }

    fn now(&self) -> i64 {
        now()
    }

    fn random(&self) -> u64 {
        u64::from_le_bytes(random())
    }

    fn sleep(&self, micros: u64) {
        wait::sleep(Duration::from_micros(micros));
    }

    fn turn(&self) {
        sql_thread::turn();
    }

    fn is_stopping(&self) -> bool {
        self.is_long && self.side.node.is_stopping()
    }

    fn stack_left(&self) -> usize {
        sql_thread::stack_left()
    }

    fn stack_used(&self) -> Option<usize> {
        sql_thread::stack_used()
    }

    fn log(&self, message: &SqlError) {
        log(message);
    }

    fn settings(&self, at: Moment) -> Vec<(String, String)> {
        settings(&self.side, at)
    }

    fn zone(&self) -> Option<String> {
        self.side.node.zone.get().cloned()
    }

    fn most_sessions(&self) -> Option<usize> {
        Some(self.side.node.max)
    }

    fn settings_version(&self) -> u64 {
        self.side.node.reloaded.version()
    }

    fn alter_system(&self, name: Option<&str>, value: Option<&str>) -> SqlResult<()> {
        shared::alter_settings(&self.side.cluster(), &self.side.node.root, name, value)
    }
}

/// A message without the values of the client: a text of the log has its statement, and a detail may have some of a row.
pub(super) fn hidden(message: &SqlError) -> SqlError {
    let mut message = message.clone();
    if message.severity == Severity::Log {
        message.message = without_values(&message.message);
    }
    message.fields.detail = None;
    message.fields.running.iter_mut().for_each(|(_, text)| *text = without_values(text));
    message
}
