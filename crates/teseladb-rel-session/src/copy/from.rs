//! Translated from commands/copyfrom.c and part of commands/copyfromparse.c of the reference (see NOTICE): the rows that
//! come from a client or a file go into a table.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_catalog::typcache::domain_constraints;
use teseladb_rel_core::ids::{pg_class, pg_trigger, pg_type as t};
use teseladb_rel_core::{
    Datum, FnCall, FnInfo, FnState, Oid, Relation, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::pipeline::{MOST_WAITING, Pipeline, RowSink};
use teseladb_rel_nodes::{CopyStmt, Node};
use teseladb_sqlwire::rel::out;

use super::file::Open;
use super::lines::{Field, Give, Lines, Source};
use super::options::{Columns, Format, Header, OnError, Options, Verbosity};
use super::{SIGNATURE, TELL, not_referenced, told};
use crate::node::activity;
use crate::portal::Status;
use crate::{channel, links};

/// `CopyInResponse`.
const COPY_IN: u8 = b'G';
/// The bytes of a value that an error shows.
const MAX_SHOWN: usize = 100;

struct Column {
    /// Its place in the rows of the table.
    at: usize,
    name: Rc<str>,
    function: Rc<FnInfo>,
    state: FnState,
    element: Oid,
    type_mod: i32,
    /// Whether a text that would be a null is one.
    not_null: bool,
    null: bool,
    /// Whether its values are read, or they stay null.
    converted: bool,
    default: Option<Node>,
    /// Whether it is of a domain that may take no null.
    constrained: bool,
}

/// What was being read, for the errors.
#[derive(Default)]
enum Place {
    #[default]
    Line,
    Column(Rc<str>, Option<String>),
    /// A column of a binary row, whose values are not shown.
    Binary(Rc<str>),
}

/// How the file is opened.
type OpenFile = fn(&mut Session, &CopyStmt, &str) -> SqlResult<Open>;

/// Where the rows come from.
pub enum Giver {
    /// From where the command says, with what opens its file.
    Command(OpenFile),
    /// From another server.
    Server(Give),
}

/// Reads the rows.
pub(super) struct Reader {
    relation: Rc<Relation>,
    pub options: Options,
    lines: Lines,
    columns: Vec<Column>,
    /// The other columns that have a default.
    others: Vec<(usize, Node)>,
    /// The rows with an error that was let go.
    errors: u64,
    /// Those that the condition of the command left out.
    excluded: u64,
    place: Place,
    /// The lines of the last rows that went to the table, which may wait there.
    sent: VecDeque<u64>,
}

fn bad_file(message: impl Into<String>) -> SqlError {
    SqlError::new(states::BAD_COPY_FILE_FORMAT, message)
}

/// A value as an error shows it.
fn shown(text: &str) -> String {
    if text.len() <= MAX_SHOWN {
        return text.to_owned();
    }
    let end = (0..=MAX_SHOWN).rev().find(|end| text.is_char_boundary(*end)).unwrap_or_default();
    format!("{}...", &text[..end])
}

/// The names of the options with columns, and what they say of each column of the command.
fn flags(
    relation: &Relation,
    columns: &[usize],
    given: &Columns,
    name: &str,
) -> SqlResult<Vec<bool>> {
    let chosen = super::chosen(&relation.desc, Some(relation), given)?;
    // `*` is every column of the table, also those that the command does not have.
    if *given != Columns::All
        && let Some(at) = chosen.iter().find(|at| !columns.contains(at))
    {
        return Err(not_referenced(name, &relation.desc.attributes[*at].name));
    }
    Ok(columns.iter().map(|at| chosen.contains(at)).collect())
}

fn input_function(s: &mut Session, type_oid: Oid, binary: bool) -> SqlResult<(Rc<FnInfo>, Oid)> {
    let info = s.type_info(type_oid)?;
    let (function, kind) =
        if binary { (info.io[2], "binary input") } else { (info.io[0], "input") };
    if !function.is_valid() {
        let name = format_type_be(s, type_oid)?;
        let message = format!("no {kind} function available for type {name}");
        return Err(SqlError::new(states::UNDEFINED_FUNCTION, message));
    }
    let element = if info.element.is_valid() { info.element } else { type_oid };
    Ok((s.function(function)?, element))
}

fn check_kind(relation: &Relation, has_trigger: bool) -> SqlResult<()> {
    let what = match relation.kind {
        pg_class::RELKIND_RELATION
        | pg_class::RELKIND_FOREIGN_TABLE
        | pg_class::RELKIND_PARTITIONED_TABLE => return Ok(()),
        _ if has_trigger => return Ok(()),
        pg_class::RELKIND_VIEW => "view",
        pg_class::RELKIND_MATVIEW => "materialized view",
        pg_class::RELKIND_SEQUENCE => "sequence",
        _ => "non-table relation",
    };
    let message = format!("cannot copy to {what} \"{}\"", relation.name);
    let error = SqlError::new(states::WRONG_OBJECT_TYPE, message);
    if relation.kind != pg_class::RELKIND_VIEW {
        return Err(error);
    }
    Err(error.hint("To enable copying to a view, provide an INSTEAD OF INSERT trigger."))
}

fn check_freeze(s: &mut Session, relation: &Relation) -> SqlResult<()> {
    let cannot =
        |code, why: &str| Err(SqlError::new(code, format!("cannot perform COPY FREEZE {why}")));
    match relation.kind {
        pg_class::RELKIND_PARTITIONED_TABLE => {
            return cannot(states::FEATURE_NOT_SUPPORTED, "on a partitioned table");
        }
        pg_class::RELKIND_FOREIGN_TABLE => {
            return cannot(states::FEATURE_NOT_SUPPORTED, "on a foreign table");
        }
        _ => {}
    }
    if crate::portal::all(s).iter().any(|p| p.status() == Status::Ready) {
        let why = "because of prior transaction activity";
        return cannot(states::INVALID_TRANSACTION_STATE, why);
    }
    if !(links::of(s).is_new_table)(s, relation)? {
        let why = "because the table was not created or truncated in the current subtransaction";
        return cannot(states::OBJECT_NOT_IN_PREREQUISITE_STATE, why);
    }
    Ok(())
}

impl Reader {
    pub fn new(
        s: &mut Session,
        relation: &Rc<Relation>,
        command: &CopyStmt,
        options: Options,
        from: Giver,
    ) -> SqlResult<Reader> {
        let desc = &relation.desc;
        let places = super::columns(desc, Some(relation), &command.attlist)?;
        let not_null = flags(relation, &places, &options.force_not_null, "FORCE_NOT_NULL")?;
        let null = flags(relation, &places, &options.force_null, "FORCE_NULL")?;
        let converted = match &options.convert_selectively {
            None => vec![true; places.len()],
            Some(names) => {
                let chosen = super::columns_named(desc, Some(relation), names)?;
                if let Some(at) = chosen.iter().find(|at| !places.contains(at)) {
                    let name = &desc.attributes[*at].name;
                    let message = format!("selected column \"{name}\" not referenced by COPY");
                    return Err(SqlError::new(states::INVALID_COLUMN_REFERENCE, message));
                }
                places.iter().map(|at| chosen.contains(at)).collect()
            }
        };
        let binary = options.format == Format::Binary;
        let mut columns = Vec::with_capacity(places.len());
        for (i, at) in places.iter().enumerate() {
            let a = &desc.attributes[*at];
            let (function, element) = input_function(s, a.type_oid, binary)?;
            let default =
                if options.default.is_some() { default_of(s, relation, *at)? } else { None };
            let is_domain = options.on_error == OnError::SetNull
                && s.type_info(a.type_oid)?.kind == t::TYPTYPE_DOMAIN;
            columns.push(Column {
                at: *at,
                name: a.name.clone(),
                function,
                state: FnState::default(),
                element,
                type_mod: a.type_mod,
                not_null: not_null[i],
                null: null[i],
                converted: converted[i],
                default,
                constrained: is_domain && !domain_constraints(s, a.type_oid)?.is_empty(),
            });
        }
        let mut others = Vec::new();
        for (at, a) in desc.attributes.iter().enumerate() {
            if a.dropped || a.generated != 0 || places.contains(&at) {
                continue;
            }
            others.extend(default_of(s, relation, at)?.map(|default| (at, default)));
        }
        let channel = channel::of(s)?;
        let encoding = options.encoding.unwrap_or(channel.encoding());
        let mut total = 0;
        let is_sent = matches!(from, Giver::Server(_));
        let source = match (from, &command.filename) {
            (Giver::Server(give), _) => Source::Server(give),
            (Giver::Command(open), Some(path)) => {
                let file = open(s, command, path)?;
                total = file.size();
                Source::File(file)
            }
            (Giver::Command(_), None) => {
                let format = i16::from(binary);
                channel.write(s, |out| out::copy_response(out, COPY_IN, format, places.len()))?;
                Source::Client(channel)
            }
        };
        super::starts(s, command, relation.oid, total);
        if is_sent {
            activity::progress(s, &[(told::TYPE, told::SENT)]);
        }
        let lines = Lines::new(source, encoding);
        let (relation, place) = (relation.clone(), Place::Line);
        let sent = VecDeque::new();
        let (errors, excluded) = (0, 0);
        Ok(Reader { relation, options, lines, columns, others, errors, excluded, place, sent })
    }

    /// Whether a default can see which rows are written.
    fn sees_rows(&self, s: &mut Session) -> SqlResult<bool> {
        let given = self.columns.iter().filter_map(|c| c.default.as_ref());
        for default in given.chain(self.others.iter().map(|(_, default)| default)) {
            if teseladb_rel_exec::sees_rows(s, default)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Goes back to the line of a row that waited to be written, whose text is no longer there.
    fn go_back(&mut self, sink: &dyn RowSink) {
        let Some(behind) = sink.behind().and_then(|n| usize::try_from(n).ok()) else { return };
        self.lines.valid = false;
        if let Some(line) = self.sent.iter().nth_back(behind) {
            self.lines.number = *line;
        }
    }

    /// Says of an error where the data was being read.
    pub fn within(&self, e: SqlError) -> SqlError {
        let (table, number) = (&self.relation.name, self.lines.number);
        let line = format!("COPY {table}, line {number}");
        e.within(match &self.place {
            Place::Binary(name) => format!("{line}, column {name}"),
            Place::Column(name, Some(value)) => {
                format!("{line}, column {name}: \"{}\"", shown(value))
            }
            Place::Column(name, None) => format!("{line}, column {name}: null input"),
            Place::Line if self.lines.valid => format!("{line}: \"{}\"", shown(self.lines.line())),
            Place::Line => line,
        })
    }

    pub fn binary_header(&mut self, s: &mut Session) -> SqlResult<()> {
        if self.lines.take(s, SIGNATURE.len())? != SIGNATURE {
            return Err(bad_file("COPY file signature not recognized"));
        }
        let missing = |what| bad_file(format!("invalid COPY file header ({what})"));
        let flags = self.number(s)?.ok_or_else(|| missing("missing flags"))?;
        if flags & (1 << 16) != 0 {
            return Err(missing("WITH OIDS"));
        }
        if flags >> 16 != 0 {
            return Err(bad_file("unrecognized critical flags in COPY file header"));
        }
        let length = self.number(s)?.and_then(|n| usize::try_from(n).ok());
        let mut length = length.ok_or_else(|| missing("missing length"))?;
        while length > 0 {
            let read = self.lines.take(s, length.min(8192))?.len();
            if read == 0 {
                return Err(missing("wrong length"));
            }
            length -= read;
        }
        Ok(())
    }

    fn number(&mut self, s: &mut Session) -> SqlResult<Option<i32>> {
        Ok(self.lines.take(s, 4)?.try_into().ok().map(i32::from_be_bytes))
    }

    /// The next row, over the columns of the table; `None` at the end. The row is `None` when an error was let go.
    pub fn next(&mut self, s: &mut Session) -> SqlResult<Option<Option<Row>>> {
        self.place = Place::Line;
        let mut values = vec![None; self.relation.desc.len()];
        let read = match self.options.format {
            Format::Binary => self.binary_row(s, &mut values)?.then_some(true),
            _ => self.text_row(s, &mut values)?,
        };
        self.place = Place::Line;
        let Some(good) = read else { return Ok(None) };
        if !good {
            return Ok(Some(None));
        }
        for (at, default) in &self.others {
            values[*at] = (s.slot::<Pipeline>().evaluate)(s, default, &Row::default())?;
        }
        Ok(Some(Some(Row(values))))
    }

    /// Reads the lines before the rows. `false` when there are no more.
    fn header(&mut self, s: &mut Session) -> SqlResult<bool> {
        let lines = match self.options.header {
            Header::None => return Ok(true),
            Header::Lines(lines) => lines,
            Header::Match => 1,
        };
        let mut done = false;
        for _ in 0..lines {
            self.lines.number += 1;
            done = self.lines.next(s, &self.options)?;
            if done {
                break;
            }
        }
        if self.options.header == Header::Match {
            self.match_names()?;
        }
        Ok(!done)
    }

    fn match_names(&mut self) -> SqlResult<()> {
        let expected = self.columns.len();
        self.lines.split(&self.options, expected)?;
        let fields = self.lines.fields().to_vec();
        if fields.len() != expected {
            return Err(bad_file(format!(
                "wrong number of fields in header line: got {}, expected {expected}",
                fields.len()
            )));
        }
        for (i, (field, column)) in fields.iter().zip(&self.columns).enumerate() {
            let got = match field {
                Field::Null => format!("null value (\"{}\")", self.options.null),
                Field::Default => {
                    self.check_default(column)?;
                    format!("\"{}\"", self.options.default.as_deref().unwrap_or_default())
                }
                Field::Text(from, to) => {
                    let name = self.lines.text(*from, *to)?;
                    if name == &*column.name {
                        continue;
                    }
                    format!("\"{name}\"")
                }
            };
            return Err(bad_file(format!(
                "column name mismatch in header line field {}: got {got}, expected \"{}\"",
                i + 1,
                column.name
            )));
        }
        Ok(())
    }

    fn check_default(&self, column: &Column) -> SqlResult<()> {
        if column.default.is_some() {
            return Ok(());
        }
        Err(bad_file("unexpected default marker in COPY data")
            .detail(format!("Column \"{}\" has no default value.", column.name)))
    }

    /// Reads a line. `None` at the end, and `false` when an error of the row was let go.
    fn text_row(
        &mut self,
        s: &mut Session,
        values: &mut [Option<Datum>],
    ) -> SqlResult<Option<bool>> {
        if self.lines.number == 0 && !self.header(s)? {
            return Ok(None);
        }
        self.lines.number += 1;
        if self.lines.next(s, &self.options)? && self.lines.line().is_empty() {
            return Ok(None);
        }
        let count = self.columns.len();
        self.lines.split(&self.options, count)?;
        let fields = self.lines.fields().to_vec();
        for (field, column) in fields.iter().zip(&self.columns) {
            if *field == Field::Default {
                self.check_default(column)?;
            }
        }
        if count > 0 && fields.len() > count {
            return Err(bad_file("extra data after last expected column"));
        }
        let mut failed = false;
        for i in 0..count {
            let Some(field) = fields.get(i) else {
                let name = &self.columns[i].name;
                return Err(bad_file(format!("missing data for column \"{name}\"")));
            };
            if !self.columns[i].converted {
                continue;
            }
            let (value, good) = self.field(s, i, *field)?;
            self.place = Place::Line;
            values[self.columns[i].at] = value;
            if !good && self.options.on_error == OnError::Ignore {
                self.errors += 1;
                return Ok(Some(false));
            }
            self.errors += u64::from(!good && !failed);
            failed |= !good;
        }
        Ok(Some(true))
    }

    /// The value of a field, and whether it is good.
    fn field(
        &mut self,
        s: &mut Session,
        i: usize,
        field: Field,
    ) -> SqlResult<(Option<Datum>, bool)> {
        let column = &mut self.columns[i];
        let text = match field {
            Field::Null => column.not_null.then(|| self.options.null.clone()),
            Field::Default => self.options.default.clone(),
            Field::Text(from, to) => Some(self.lines.text(from, to)?.to_owned())
                .filter(|text| !(column.null && *text == self.options.null)),
        };
        self.place = Place::Column(column.name.clone(), text.clone());
        if field == Field::Default {
            let default = column.default.clone().unwrap_or(Node::Null);
            let value = (s.slot::<Pipeline>().evaluate)(s, &default, &Row::default())?;
            return Ok((value, true));
        }
        let soft = self.options.on_error != OnError::Stop;
        let given = text.as_deref().map(Datum::text);
        if let Some(value) = convert(s, column, given, soft)? {
            return Ok((value, true));
        }
        if self.options.on_error == OnError::SetNull
            && column.constrained
            && convert(s, column, None, true)?.is_none()
        {
            let (domain, name) = (format_type_be(s, column.element)?, &column.name);
            let error = SqlError::new(
                states::NOT_NULL_VIOLATION,
                format!("domain {domain} does not allow null values"),
            );
            return Err(error.detail(format!(
                "ON_ERROR SET_NULL cannot be applied because column \"{name}\" (domain {domain}) does not accept null values."
            )));
        }
        let name = column.name.clone();
        self.tell_error(s, &name, text.as_deref());
        Ok((None, false))
    }

    /// Tells the client of an error that was let go, if it wants to know.
    fn tell_error(&self, s: &mut Session, column: &str, value: Option<&str>) {
        if self.options.verbosity != Verbosity::Verbose {
            return;
        }
        let what = match self.options.on_error {
            OnError::Ignore => "skipping row",
            _ if value.is_none() => return,
            _ => "setting to null",
        };
        let number = self.lines.number;
        let value = value.map_or_else(|| "null input".to_owned(), |v| format!("\"{}\"", shown(v)));
        let message = format!(
            "{what} due to data type incompatibility at line {number} for column \"{column}\": {value}"
        );
        s.notice(SqlError::notice(message).within(format!("COPY {}", self.relation.name)));
    }

    /// Reads a row of a binary file. `false` at the end.
    fn binary_row(&mut self, s: &mut Session, values: &mut [Option<Datum>]) -> SqlResult<bool> {
        self.lines.number += 1;
        let Ok(count) = <[u8; 2]>::try_from(self.lines.take(s, 2)?) else { return Ok(false) };
        let (count, expected) = (i16::from_be_bytes(count), self.columns.len());
        if count == -1 {
            if !self.lines.take(s, 1)?.is_empty() {
                return Err(bad_file("received copy data after EOF marker"));
            }
            return Ok(false);
        }
        if usize::try_from(count) != Ok(expected) {
            return Err(bad_file(format!("row field count is {count}, expected {expected}")));
        }
        let ended = || bad_file("unexpected EOF in COPY data");
        for i in 0..expected {
            self.place = Place::Binary(self.columns[i].name.clone());
            let length = self.number(s)?.ok_or_else(ended)?;
            let given = match length {
                -1 => None,
                ..-1 => return Err(bad_file("invalid field size")),
                length => {
                    let bytes = self.lines.take(s, length as usize)?;
                    if bytes.len() != length as usize {
                        return Err(ended());
                    }
                    Some(Datum::bytes(bytes))
                }
            };
            let column = &mut self.columns[i];
            values[column.at] = convert(s, column, given, false)?.flatten();
            self.place = Place::Line;
        }
        Ok(true)
    }

    /// Says how much went to the table.
    /// Fails when more errors were let go than the options allow.
    pub fn check_limit(&self, limit: Option<i64>) -> SqlResult<()> {
        let Some(limit) = limit.filter(|limit| self.errors > limit.unsigned_abs()) else {
            return Ok(());
        };
        let message = format!(
            "skipped more than REJECT_LIMIT ({limit}) rows due to data type incompatibility"
        );
        Err(SqlError::new(states::INVALID_TEXT_REPRESENTATION, message))
    }

    fn tell(&self, s: &mut Session, processed: u64) {
        let skipped = if self.options.on_error == OnError::Ignore { self.errors } else { 0 };
        activity::progress(
            s,
            &[
                (told::BYTES, self.lines.loaded),
                (told::ROWS, processed.cast_signed()),
                (told::EXCLUDED, self.excluded.cast_signed()),
                (told::SKIPPED, skipped.cast_signed()),
            ],
        );
    }

    pub fn close(self, s: &mut Session) -> SqlResult<()> {
        match self.lines.into_source() {
            Source::File(file) => file.close(s),
            Source::Client(_) | Source::Server(_) => Ok(()),
        }
    }
}

/// Calls the function that reads the values of a column. `None` when the value is not good and the error is let go.
#[allow(clippy::option_option)]
fn convert(
    s: &mut Session,
    column: &mut Column,
    given: Option<Datum>,
    soft: bool,
) -> SqlResult<Option<Option<Datum>>> {
    column.state.soft_error = soft.then_some(None);
    let args = [given, Some(column.element.into()), Some(Datum::Int4(column.type_mod))];
    let mut call = FnCall {
        args: &args,
        collation: Oid::INVALID,
        info: &column.function,
        state: &mut column.state,
    };
    let value = s.invoke(&mut call)?;
    let failed = matches!(column.state.soft_error, Some(Some(_)));
    Ok((!failed).then_some(value))
}

fn default_of(s: &mut Session, relation: &Rc<Relation>, at: usize) -> SqlResult<Option<Node>> {
    let default = (links::of(s).column_default)(s, relation, at as i16 + 1)?;
    let prepare = s.slot::<Pipeline>().prepare;
    default.map(|node| prepare(s, node)).transpose()
}

/// Whether a relation has a trigger for each row in place of `INSERT`.
fn has_instead_of_insert(s: &mut Session, relation: &Relation) -> SqlResult<bool> {
    if !relation.row.bool(pg_class::RELHASTRIGGERS)? {
        return Ok(false);
    }
    let filter = [(pg_trigger::TGRELID, relation.oid.into())];
    let rows = s.catalog().known(s, pg_trigger::TRIGGER_RELATION_ID, &filter)?;
    let all = pg_trigger::TRIGGER_TYPE_ROW
        | pg_trigger::TRIGGER_TYPE_INSTEAD
        | pg_trigger::TRIGGER_TYPE_INSERT;
    for row in rows.iter() {
        if i32::from(row.need(pg_trigger::TGTYPE)?.as_i16()?) & all == all {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `COPY FROM`: gives how many rows went into the table.
pub fn copy(
    s: &mut Session,
    relation: &Rc<Relation>,
    command: &CopyStmt,
    condition: Option<&Node>,
    options: Options,
    from: Giver,
) -> SqlResult<u64> {
    let freeze = options.freeze;
    let (binary, limit) = (options.format == Format::Binary, options.reject_limit);
    let mut reader = Reader::new(s, relation, command, options, from)?;
    if binary {
        reader.binary_header(s)?;
    }
    check_kind(relation, has_instead_of_insert(s, relation)?)?;
    if freeze {
        check_freeze(s, relation)?;
    }
    let mut sink = (s.slot::<Pipeline>().insert)(s, relation)?;
    let looks = condition.map_or(Ok(false), |c| teseladb_rel_exec::sees_rows(s, c))?;
    if looks || reader.sees_rows(s)? {
        sink.write_each();
    }
    let (mut processed, mut read) = (0, 0u64);
    loop {
        s.check()?;
        if read.is_multiple_of(TELL) && read > 0 {
            reader.tell(s, processed);
        }
        read += 1;
        let stored = store_next(s, &mut reader, sink.as_mut(), condition, limit);
        match stored.map_err(|e| reader.within(e))? {
            Some(rows) => processed += rows,
            None => break,
        }
    }
    if let Err(error) = sink.write_waiting(s) {
        reader.go_back(sink.as_ref());
        return Err(reader.within(error));
    }
    reader.tell(s, processed);
    tell_errors(s, &reader);
    sink.finish(s)?;
    activity::progress_ends(s);
    reader.close(s)?;
    Ok(processed)
}

/// Takes a row to the table. Gives how many rows went, or `None` at the end.
fn store_next(
    s: &mut Session,
    reader: &mut Reader,
    sink: &mut dyn RowSink,
    condition: Option<&Node>,
    limit: Option<i64>,
) -> SqlResult<Option<u64>> {
    let Some(row) = reader.next(s)? else { return Ok(None) };
    let Some(row) = row else {
        return reader.check_limit(limit).map(|()| Some(0));
    };
    if let Some(condition) = condition {
        let holds = (s.slot::<Pipeline>().evaluate)(s, condition, &row)?;
        if holds != Some(Datum::Bool(true)) {
            reader.excluded += 1;
            return Ok(Some(0));
        }
    }
    if reader.sent.len() == MOST_WAITING {
        reader.sent.pop_front();
    }
    reader.sent.push_back(reader.lines.number);
    match sink.row(s, &row) {
        Ok(stored) => Ok(Some(u64::from(stored))),
        Err(e) => {
            reader.go_back(sink);
            Err(e)
        }
    }
}

pub(super) fn tell_errors(s: &mut Session, reader: &Reader) {
    let errors = reader.errors;
    if errors == 0 || reader.options.verbosity < Verbosity::Default {
        return;
    }
    let one = errors == 1;
    let message = if reader.options.on_error == OnError::Ignore {
        let what = if one { "row was" } else { "rows were" };
        format!("{errors} {what} skipped due to data type incompatibility")
    } else {
        let what = if one { "row" } else { "rows" };
        format!("in {errors} {what}, columns were set to null due to data type incompatibility")
    };
    s.notice(SqlError::notice(message));
}
