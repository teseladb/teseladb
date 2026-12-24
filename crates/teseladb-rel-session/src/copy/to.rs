//! Translated from commands/copyto.c of the reference (see NOTICE): the rows of a table or of a query, in text, CSV,
//! JSON or binary.

use std::rc::Rc;

use teseladb_rel_core::record::{bless, form};
use teseladb_rel_core::services::{Direction, ScanSpec};
use teseladb_rel_core::{
    Attribute, Datum, FnCall, FnInfo, FnState, Oid, Relation, Row, Session, SqlError, SqlResult,
    TupleDesc, functions,
};
use teseladb_rel_nodes::partition::map_by_name;
use teseladb_rel_nodes::pipeline::Dest;
use teseladb_sqlwire::rel::out;

use super::file::Open;
use super::options::{Format, Header, Options};
use super::{SIGNATURE, TELL, not_referenced, told};
use crate::channel::{self, Channel};
use crate::dispatch::output::writer_of;
use crate::encoding::{self, Encoding};
use crate::node::activity;

/// `CopyOutResponse`.
const COPY_OUT: u8 = b'H';

/// Where the bytes go.
pub enum Target {
    Client(Rc<Channel>),
    File(Open),
}

struct Column {
    /// Its place in the rows.
    at: usize,
    function: Rc<FnInfo>,
    state: FnState,
    quoted: bool,
}

/// Writes rows.
pub struct Writer {
    options: Options,
    encoding: Encoding,
    target: Target,
    columns: Vec<Column>,
    /// The columns of a row in JSON.
    desc: Rc<TupleDesc>,
    null: Vec<u8>,
    /// The bytes of a row, which are used again for the next one.
    row: Vec<u8>,
    /// How many rows and bytes were written.
    pub processed: u64,
    bytes: i64,
}

/// Which of the columns are quoted always.
pub fn quoted(
    desc: &TupleDesc,
    relation: Option<&Relation>,
    options: &Options,
    columns: &[usize],
) -> SqlResult<Vec<bool>> {
    let forced = super::chosen(desc, relation, &options.force_quote)?;
    if let Some(at) = forced.iter().find(|at| !columns.contains(at)) {
        return Err(not_referenced("FORCE_QUOTE", &desc.attributes[*at].name));
    }
    Ok(columns.iter().map(|at| forced.contains(at)).collect())
}

impl Writer {
    /// Tells the client that rows come and writes what goes before them.
    pub fn start(
        s: &mut Session,
        options: Options,
        target: Target,
        desc: &TupleDesc,
        columns: &[usize],
        quoted: &[bool],
    ) -> SqlResult<Writer> {
        let format = options.format;
        let binary = i16::from(format == Format::Binary);
        if let Target::Client(channel) = &target {
            let count = if format == Format::Json { 1 } else { columns.len() };
            channel.write(s, |out| out::copy_response(out, COPY_OUT, binary, count))?;
        }
        let encoding = options.encoding.unwrap_or(channel::of(s)?.encoding());
        let attributes: Vec<Attribute> =
            columns.iter().map(|at| desc.attributes[*at].clone()).collect();
        let mut written = Vec::with_capacity(columns.len());
        if format != Format::Json {
            for ((at, a), quoted) in columns.iter().zip(&attributes).zip(quoted) {
                let function = writer_of(s, a.type_oid, binary)?;
                let state = FnState::default();
                written.push(Column { at: *at, function, state, quoted: *quoted });
            }
        } else {
            let function = s.function(functions::F_ROW_TO_JSON_RECORD)?;
            written.extend(columns.iter().map(|at| Column {
                at: *at,
                function: function.clone(),
                state: FnState::default(),
                quoted: false,
            }));
        }
        let null = encoding::to_client(s, &encoding, &options.null)?.into_owned();
        let desc = bless(s, &TupleDesc::new(attributes));
        let (columns, row) = (written, Vec::new());
        let mut writer =
            Writer { options, encoding, target, columns, desc, null, row, processed: 0, bytes: 0 };
        writer.before_rows(s)?;
        Ok(writer)
    }

    fn before_rows(&mut self, s: &mut Session) -> SqlResult<()> {
        match self.options.format {
            Format::Binary => {
                self.row.extend_from_slice(SIGNATURE);
                // The flags and the length of an extension of the header.
                self.row.extend_from_slice(&[0; 8]);
            }
            Format::Json if self.options.force_array => {
                self.row.push(b'[');
                self.end_line(s)?;
            }
            Format::Text | Format::Csv if self.options.header == Header::Lines(1) => {
                let desc = self.desc.clone();
                for (i, a) in desc.attributes.iter().enumerate() {
                    if i > 0 {
                        self.row.push(self.options.delimiter);
                    }
                    self.text(s, &a.name, false)?;
                }
                self.end_line(s)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Writes what goes after the rows, and closes the target.
    pub fn finish(mut self, s: &mut Session) -> SqlResult<u64> {
        match self.options.format {
            Format::Binary => {
                self.row.extend_from_slice(&(-1i16).to_be_bytes());
                self.send(s)?;
            }
            Format::Json if self.options.force_array => {
                self.row.push(b']');
                self.end_line(s)?;
            }
            _ => {}
        }
        activity::progress_ends(s);
        match self.target {
            Target::Client(channel) => channel.write(s, out::copy_done)?,
            Target::File(file) => file.close(s)?,
        }
        Ok(self.processed)
    }

    /// Says how much went.
    fn tell(&self, s: &mut Session) {
        activity::progress(
            s,
            &[(told::BYTES, self.bytes), (told::ROWS, self.processed.cast_signed())],
        );
    }

    fn end_line(&mut self, s: &mut Session) -> SqlResult<()> {
        self.row.push(b'\n');
        self.send(s)
    }

    fn send(&mut self, s: &mut Session) -> SqlResult<()> {
        match &mut self.target {
            Target::Client(channel) => channel.write(s, |out| out::copy_data(out, &self.row))?,
            Target::File(file) => file.write(s, &self.row)?,
        }
        self.bytes += self.row.len() as i64;
        self.row.clear();
        Ok(())
    }

    /// Writes a text as a field.
    fn text(&mut self, s: &mut Session, text: &str, quoted: bool) -> SqlResult<()> {
        let bytes = encoding::to_client(s, &self.encoding, text)?;
        let mut length: &dyn Fn(&[u8]) -> usize = &|_| 1;
        let encoding = self.encoding;
        let of_encoding = |bytes: &[u8]| encoding.character(bytes);
        if encoding.embeds_ascii() {
            length = &of_encoding;
        }
        if self.options.format == Format::Csv {
            let quoted = quoted || text == self.options.null;
            csv(&mut self.row, &bytes, &self.options, quoted, self.columns.len() == 1, length);
        } else {
            escaped(&mut self.row, &bytes, self.options.delimiter, length);
        }
        Ok(())
    }

    fn json(&mut self, s: &mut Session, row: &Row) -> SqlResult<()> {
        let values = self.columns.iter().map(|c| row.0.get(c.at).cloned().flatten()).collect();
        let record = [Some(form(s, &self.desc.clone(), Row(values))?)];
        let written = match self.columns.first_mut() {
            Some(column) => {
                let mut call = FnCall {
                    args: &record,
                    collation: Oid::INVALID,
                    info: &column.function,
                    state: &mut column.state,
                };
                s.invoke(&mut call)?
            }
            None => s.call(functions::F_ROW_TO_JSON_RECORD, Oid::INVALID, &record)?,
        };
        let written = written.ok_or_else(|| SqlError::internal("a row has no JSON"))?;
        if self.options.force_array {
            self.row.push(if self.processed > 0 { b',' } else { b' ' });
        }
        let text = encoding::to_client(s, &self.encoding, written.as_str()?)?;
        self.row.extend_from_slice(&text);
        self.end_line(s)
    }

    fn write(&mut self, s: &mut Session, row: &Row) -> SqlResult<()> {
        if self.options.format == Format::Json {
            return self.json(s, row);
        }
        let binary = self.options.format == Format::Binary;
        if binary {
            self.row.extend_from_slice(&(self.columns.len() as i16).to_be_bytes());
        }
        for i in 0..self.columns.len() {
            if i > 0 && !binary {
                self.row.push(self.options.delimiter);
            }
            let column = &mut self.columns[i];
            let value = row.0.get(column.at).cloned().flatten();
            let Some(value) = value else {
                if binary {
                    self.row.extend_from_slice(&(-1i32).to_be_bytes());
                } else {
                    self.row.extend_from_slice(&self.null);
                }
                continue;
            };
            let quoted = column.quoted;
            let written = output(s, column, value)?;
            if binary {
                let bytes = written.as_bytes()?;
                self.row.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
                self.row.extend_from_slice(bytes);
            } else {
                self.text(s, written.as_str()?, quoted)?;
            }
        }
        if binary { self.send(s) } else { self.end_line(s) }
    }

    /// Writes the rows of a table.
    pub fn table(&mut self, s: &mut Session, relation: &Rc<Relation>) -> SqlResult<()> {
        let columns = self.columns.iter().map(|c| c.at as i16 + 1).collect();
        self.scan(s, relation, columns, None)
    }

    /// Writes the rows of a partition as those of the table it is of.
    pub fn partition(
        &mut self,
        s: &mut Session,
        root: &Relation,
        partition: &Rc<Relation>,
    ) -> SqlResult<()> {
        let map = map_by_name(s, &partition.desc, &root.desc, false)?;
        let columns = self.columns.iter().map(|c| map[c.at]).collect();
        self.scan(s, partition, columns, Some(&map))
    }

    fn scan(
        &mut self,
        s: &mut Session,
        relation: &Rc<Relation>,
        columns: Vec<i16>,
        map: Option<&[i16]>,
    ) -> SqlResult<()> {
        let spec = ScanSpec { columns: Some(columns), ..ScanSpec::default() };
        let mut scan = s.store().scan(s, relation, spec)?;
        while let Some(stored) = scan.next(s, Direction::Forward)? {
            s.check()?;
            let row = match map {
                None => stored.row,
                Some(map) => {
                    let value = |at: &i16| {
                        usize::try_from(*at - 1).ok().and_then(|at| stored.row.0.get(at)?.clone())
                    };
                    Row(map.iter().map(value).collect())
                }
            };
            self.row(s, &row)?;
        }
        Ok(())
    }
}

fn output(s: &mut Session, column: &mut Column, value: Datum) -> SqlResult<Datum> {
    let args = [Some(value)];
    let mut call = FnCall {
        args: &args,
        collation: Oid::INVALID,
        info: &column.function,
        state: &mut column.state,
    };
    s.invoke(&mut call)?.ok_or_else(|| {
        SqlError::internal(format!("function {} returned NULL", column.function.name))
    })
}

impl Dest for Writer {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        self.write(s, row)?;
        self.processed += 1;
        if self.processed.is_multiple_of(TELL) {
            self.tell(s);
        }
        Ok(true)
    }
}

/// Writes a text with what would end it, or start an escape, escaped.
fn escaped(out: &mut Vec<u8>, bytes: &[u8], delimiter: u8, length: &dyn Fn(&[u8]) -> usize) {
    let (mut at, mut from) = (0, 0);
    while at < bytes.len() {
        let c = bytes[at];
        let shown = match c {
            8 => b'b',
            12 => b'f',
            b'\n' => b'n',
            b'\r' => b'r',
            b'\t' => b't',
            11 => b'v',
            c if c == b'\\' || c == delimiter => c,
            c if c < 0x80 => {
                at += 1;
                continue;
            }
            _ => {
                at += length(&bytes[at..]);
                continue;
            }
        };
        out.extend_from_slice(&bytes[from..at]);
        out.extend_from_slice(&[b'\\', shown]);
        at += 1;
        from = at;
    }
    out.extend_from_slice(&bytes[from..]);
}

/// Writes a text in CSV, between quotes if it needs them.
fn csv(
    out: &mut Vec<u8>,
    bytes: &[u8],
    options: &Options,
    quoted: bool,
    alone: bool,
    length: &dyn Fn(&[u8]) -> usize,
) {
    let Options { delimiter, quote, escape, .. } = *options;
    let step = |at: usize| if bytes[at] < 0x80 { 1 } else { length(&bytes[at..]) };
    let needs = || {
        let mut at = 0;
        while at < bytes.len() {
            let c = bytes[at];
            if c == delimiter || c == quote || matches!(c, b'\n' | b'\r') {
                return true;
            }
            at += step(at);
        }
        // The mark of the end of the data, in the only column of the row.
        alone && bytes == b"\\."
    };
    if !quoted && !needs() {
        out.extend_from_slice(bytes);
        return;
    }
    out.push(quote);
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == quote || bytes[at] == escape {
            out.push(escape);
        }
        let end = bytes.len().min(at + step(at));
        out.extend_from_slice(&bytes[at..end]);
        at = end;
    }
    out.push(quote);
}
