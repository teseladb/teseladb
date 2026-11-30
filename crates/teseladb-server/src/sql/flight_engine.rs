//! The node as the service of Flight SQL sees it in one call (025 FR-076): its statements run as the `sql` command
//! of the drivers' port with the call's user, their cursors asked for as Arrow, and the catalog read with
//! `listDatabases` and `listCollections`.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_auth::audit_param::Transport;
use teseladb_bson::{Document, Value};
use teseladb_columns::array::RecordBatch;
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef};
use teseladb_http::grpc::{Code, Status};
use teseladb_rest::api::Executor;
use teseladb_sqlwire::flight::service::{Batches, FlightEngine, InfoValue, TableEntry};

use super::flight::CATALOG;
use super::ports::{
    self, ArrowRows, Cursor, Failure, NO_DATABASE, Started, describe_text, is_query,
};
use crate::rest_executor::NodeExecutor;

fn status_of(f: &Failure) -> Status {
    Status::new(f.grpc(), f.message.clone())
}

fn internal(e: impl std::fmt::Display) -> Status {
    Status::new(Code::Internal, e.to_string())
}

/// The node as the service of one call sees it.
pub(super) struct NodeFlight {
    exec: Rc<RefCell<NodeExecutor>>,
    /// The database of the names without one (the call's `database` metadata).
    db: String,
    /// The call's `grpc-timeout`, the statements' `maxTimeMS`.
    max_time_ms: Option<u64>,
    /// A statement that ran to be described, kept for its run in the same call.
    kept: Option<(String, Started)>,
}

impl NodeFlight {
    /// The node for one call signed in on `exec`, with database `db` for the names without one and the call's
    /// `grpc-timeout` as its statements' `maxTimeMS`.
    pub(super) fn new(exec: NodeExecutor, db: String, max_time_ms: Option<u64>) -> NodeFlight {
        NodeFlight { exec: Rc::new(RefCell::new(exec)), db, max_time_ms, kept: None }
    }

    /// Runs `text` with the values of its parameters and its cursor asked for as Arrow (FR-076): the statement's
    /// batches come with its types.
    fn start(&mut self, text: &str, parameters: Vec<Value>) -> Result<Started, Failure> {
        let first = Some(ports::ARROW_FIRST_BATCH);
        self.start_command(ports::arrow_command(text, parameters, first, None))
    }

    /// Runs the `sql` command `command` with the call's `maxTimeMS`, its cursor read a batch at a time.
    fn start_command(&mut self, mut command: Document) -> Result<Started, Failure> {
        if let Some(ms) = self.max_time_ms {
            command.push("maxTimeMS", i64::try_from(ms).unwrap_or(i64::MAX));
        }
        let mut exec = self.exec.borrow_mut();
        let started = ports::start(&mut *exec, &self.db, command)?;
        Ok(Started { cursor: started.cursor.with_batch(ports::ARROW_NEXT_BATCH), ..started })
    }

    fn run_admin(&mut self, db: &str, command: Document) -> Document {
        self.exec.borrow_mut().run(db, command)
    }

    /// The schema of the result of `text`, which takes `parameters`, from the message its cursor gives first,
    /// without reading a table when it is a query: its parameters are NULL there, as the BI port describes one. A
    /// statement that is not a query and takes parameters cannot run without them: its rows are described when it
    /// runs.
    fn schema_of(&mut self, text: &str, parameters: usize) -> Result<SchemaRef, Failure> {
        let unreadable = |e: teseladb_columns::error::ArrowError| Failure {
            code: teseladb_wire::error::INTERNAL_ERROR.code,
            message: e.to_string(),
            sql_state: None,
            labels: Vec::new(),
        };
        if is_query(text)
            && let Ok(mut started) = self.start(&describe_text(text), vec![Value::Null; parameters])
        {
            let schema = ports::arrow_schema_of(&started.cursor);
            started.cursor.close(&mut *self.exec.borrow_mut());
            return schema.map_err(unreadable);
        }
        if parameters > 0 {
            return Ok(Rc::new(Schema::empty()));
        }
        let started = self.start(text, Vec::new())?;
        let schema = ports::arrow_schema_of(&started.cursor);
        self.drop_kept();
        self.kept = Some((text.to_owned(), started));
        schema.map_err(unreadable)
    }

    fn drop_kept(&mut self) {
        if let Some((_, mut started)) = self.kept.take()
            && let Ok(mut exec) = self.exec.try_borrow_mut()
        {
            started.cursor.close(&mut *exec);
        }
    }

    /// The columns of table `name` of database `db`, from a statement of no rows on it; none when it cannot be
    /// described.
    fn table_columns(&mut self, db: &str, name: &str) -> SchemaRef {
        let text = format!("SELECT * FROM {}.{}", quoted(db), quoted(name));
        // A listing goes on past a table it cannot describe (one whose documents give no columns, one the user may
        // list but not read): that table is listed with no columns, and the log at debug says why.
        let described = match self.start(&describe_text(&text), Vec::new()) {
            Ok(mut started) => {
                let schema = ports::arrow_schema_of(&started.cursor);
                started.cursor.close(&mut *self.exec.borrow_mut());
                schema.map_err(|e| e.to_string())
            }
            Err(failure) => Err(format!("{} ({})", failure.message, failure.code)),
        };
        described.unwrap_or_else(|why| {
            crate::log::defer_failure(
                crate::log::Level::Debug,
                "A table of a Flight SQL listing could not be described",
                &why,
            );
            Rc::new(Schema::empty())
        })
    }

    /// The names of the first batch of a listing command's reply.
    fn listed(reply: &Document) -> Vec<Document> {
        let batch = match reply.get("cursor").and_then(Value::as_document) {
            Some(c) => c.get("firstBatch"),
            None => reply.get("databases"),
        };
        match batch {
            Some(Value::Array(items)) => {
                items.iter().filter_map(Value::as_document).cloned().collect()
            }
            _ => Vec::new(),
        }
    }
}

impl Drop for NodeFlight {
    fn drop(&mut self) {
        self.drop_kept();
    }
}

/// The schema announced for the `count` parameters of a statement whose plan gave `planned`: each `$n` of its type,
/// text where the plan gave Null or nothing (the BI port's default), so that a driver binds by the type.
fn announced_parameters(planned: Option<&Schema>, count: usize) -> Schema {
    let fields: Vec<Field> = (0..count)
        .map(|i| {
            let ty = planned
                .and_then(|s| s.fields().get(i))
                .map(|f| f.data_type().clone())
                .filter(|ty| *ty != DataType::Null)
                .unwrap_or(DataType::Utf8);
            Field::new(format!("${}", i + 1), ty, true)
        })
        .collect();
    Schema::new(fields)
}

fn text_of(d: &Document, key: &str) -> String {
    match d.get(key) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// `name` quoted as an identifier.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl FlightEngine for NodeFlight {
    fn describe(&mut self, sql: &str) -> Result<SchemaRef, Status> {
        let parameters = self.parameters(sql)?;
        self.schema_of(sql, parameters).map_err(|f| status_of(&f))
    }

    fn parameters(&self, sql: &str) -> Result<usize, Status> {
        // The count is the highest `$n` of the client's text: checked before anything of its size is made.
        let count = ports::parameter_count(sql);
        teseladb_sqlwire::connection::check_parameters(count)
            .map_err(|e| Status::new(Code::InvalidArgument, e.message))?;
        Ok(count)
    }

    fn parameter_schema(&mut self, sql: &str, count: usize) -> Result<SchemaRef, Status> {
        // The plan's types (`parameterTypes`): no row, a column per parameter. A statement the command cannot plan
        // so, or a type the plan cannot infer (Null), is announced as text, as the BI port does.
        let ask = ports::arrow_command(sql, Vec::new(), Some(ports::ARROW_FIRST_BATCH), None)
            .with(teseladb_wire::commands::sql::PARAMETER_TYPES_FIELD, true);
        let planned = self.start_command(ask).ok().and_then(|mut started| {
            let schema = ports::arrow_schema_of(&started.cursor).ok();
            started.cursor.close(&mut *self.exec.borrow_mut());
            schema
        });
        Ok(Rc::new(announced_parameters(planned.as_deref(), count)))
    }

    fn run(
        &mut self,
        sql: &str,
        parameters: &[teseladb_sqlwire::types::Value],
    ) -> Result<(SchemaRef, Batches), Status> {
        let values = || parameters.iter().map(ports::bson_param).collect::<Vec<_>>();
        let ran = match self.kept.take() {
            Some((text, started)) if text == sql && parameters.is_empty() => Ok(started),
            Some((_, mut started)) => {
                started.cursor.close(&mut *self.exec.borrow_mut());
                self.start(sql, values())
            }
            None => self.start(sql, values()),
        };
        // Each statement goes to the audit log with the port's transport (FR-078).
        let failed = ran.as_ref().err().map(Failure::sqlstate);
        let db = self.db.clone();
        self.exec.borrow_mut().audit_statement(Transport::Flight, &db, sql, failed);
        let mut started = ran.map_err(|f| status_of(&f))?;
        // The stream's schema is the one the statement's cursor gives first, the schema of its batches.
        let schema = match ports::arrow_schema_of(&started.cursor) {
            Ok(schema) => schema,
            Err(e) => {
                started.cursor.close(&mut *self.exec.borrow_mut());
                return Err(internal(e));
            }
        };
        let batches: Batches = Box::new(BatchIter {
            exec: self.exec.clone(),
            rows: ArrowRows::default(),
            cursor: started.cursor,
            ready: std::collections::VecDeque::new(),
            done: false,
        });
        Ok((schema, batches))
    }

    fn catalog(&self) -> String {
        CATALOG.to_owned()
    }

    fn schemas(&mut self) -> Vec<String> {
        let list = Document::new()
            .with("listDatabases", 1)
            .with("nameOnly", true)
            .with("authorizedDatabases", true);
        let reply = self.run_admin(NO_DATABASE, list);
        NodeFlight::listed(&reply)
            .iter()
            .map(|d| text_of(d, "name"))
            .filter(|n| !n.is_empty() && n != "local" && n != "config")
            .collect()
    }

    fn tables(
        &mut self,
        schema: &dyn Fn(&str) -> bool,
        table: &dyn Fn(&TableEntry) -> bool,
        columns: bool,
    ) -> Vec<TableEntry> {
        let mut out = Vec::new();
        // Only the databases and tables the command keeps are listed and, when it asks, described: describing a
        // table plans a statement on it (and may sample its documents).
        for db in self.schemas().into_iter().filter(|db| schema(db.as_str())) {
            let list =
                Document::new().with("listCollections", 1).with("authorizedCollections", true);
            let reply = self.run_admin(&db, list);
            for listed in NodeFlight::listed(&reply) {
                let name = text_of(&listed, "name");
                if name.is_empty() || name.starts_with("system.") {
                    continue;
                }
                let kind = if text_of(&listed, "type") == "view" { "VIEW" } else { "TABLE" };
                let mut entry = TableEntry {
                    schema: db.clone(),
                    name,
                    kind: kind.to_owned(),
                    columns: Rc::new(Schema::empty()),
                };
                if !table(&entry) {
                    continue;
                }
                if columns {
                    entry.columns = self.table_columns(&db, &entry.name);
                }
                out.push(entry);
            }
        }
        out
    }

    fn info(&self) -> Vec<(u32, InfoValue)> {
        super::flight_info::server_info()
    }
}

/// The batches of a statement as it made them (FR-076): read from the Arrow messages of its cursor, the first batch
/// of its cursor and then each `getMore`'s, which make the statement's next batches as the call reads them.
struct BatchIter {
    exec: Rc<RefCell<NodeExecutor>>,
    rows: ArrowRows,
    cursor: Cursor,
    /// Batches read and not given yet.
    ready: std::collections::VecDeque<RecordBatch>,
    done: bool,
}

impl Iterator for BatchIter {
    type Item = Result<RecordBatch, Status>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Some(Ok(batch));
            }
            if self.done {
                return None;
            }
            let documents = {
                let mut exec = self.exec.borrow_mut();
                self.cursor.next_batch(&mut *exec)
            };
            match documents {
                Err(f) => {
                    self.done = true;
                    return Some(Err(status_of(&f)));
                }
                Ok(documents) if documents.is_empty() => self.done = !self.cursor.is_open(),
                Ok(documents) => match self.rows.read(&documents) {
                    Ok(batches) => self.ready.extend(batches),
                    Err(e) => {
                        self.done = true;
                        return Some(Err(internal(e)));
                    }
                },
            }
        }
    }
}

impl Drop for BatchIter {
    fn drop(&mut self) {
        if let Ok(mut exec) = self.exec.try_borrow_mut() {
            self.cursor.close(&mut *exec);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parameter is announced of the type the plan inferred, so that a driver binds it so (`setInt`); text where
    /// the plan gave Null or could not plan, and for a parameter it did not list.
    #[test]
    fn parameters_are_announced_of_their_planned_type_and_text_where_unknown() {
        let planned = Schema::new(vec![
            Field::new("$1", DataType::Int64, true),
            Field::new("$2", DataType::Null, true),
        ]);
        let announced = announced_parameters(Some(&planned), 3);
        let types: Vec<&DataType> = announced.fields().iter().map(|f| f.data_type()).collect();
        assert_eq!(types, [&DataType::Int64, &DataType::Utf8, &DataType::Utf8]);
        let names: Vec<&str> = announced.fields().iter().map(|f| f.name().as_str()).collect();
        assert_eq!(names, ["$1", "$2", "$3"]);
        let unplanned = announced_parameters(None, 2);
        assert!(unplanned.fields().iter().all(|f| f.data_type() == &DataType::Utf8));
    }
}
