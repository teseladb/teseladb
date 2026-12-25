//! Translated from commands/copyfromparse.c of the reference (see NOTICE): the bytes a client or a file gives to
//! `COPY FROM`, taken apart in lines and these in fields.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::tag as message;

use super::file::Open;
use super::options::{Format, Options};
use crate::channel::Channel;
use crate::encoding::{self, Encoding};

/// Where the bytes come from.
pub enum Source {
    Client(Rc<Channel>),
    File(Open),
    /// What another server sends, until it gives nothing.
    Server(Give),
}

/// Gives the next bytes of a copy.
pub type Give = Box<dyn FnMut(&mut Session) -> SqlResult<Option<Vec<u8>>>>;

/// How the lines end. The first one says it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Eol {
    #[default]
    Unknown,
    Nl,
    Cr,
    CrNl,
}

/// A field of a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Null,
    /// The mark of the default of the column.
    Default,
    /// From a byte to another of the text of the fields.
    Text(usize, usize),
}

/// The lines.
pub struct Lines {
    source: Source,
    encoding: Encoding,
    /// The bytes that came, from the first of the current line on.
    buffer: Vec<u8>,
    at: usize,
    /// Those of an encoding whose characters can have bytes of ASCII inside, which wait to be a whole character.
    raw: Vec<u8>,
    ended: bool,
    /// How many bytes came.
    pub loaded: i64,
    eol: Eol,
    /// The number of the current line.
    pub number: u64,
    line: String,
    /// Whether `line` is the whole line.
    pub valid: bool,
    fields: Vec<Field>,
    text: Vec<u8>,
}

fn bad_file(message: impl Into<String>) -> SqlError {
    SqlError::new(states::BAD_COPY_FILE_FORMAT, message)
}

#[cold]
fn unquoted(is_csv: bool, what: &str, escape: &str) -> SqlError {
    if is_csv {
        bad_file(format!("unquoted {what} found in data"))
            .hint(format!("Use quoted CSV field to represent {what}."))
    } else {
        bad_file(format!("literal {what} found in data"))
            .hint(format!("Use \"{escape}\" to represent {what}."))
    }
}

#[cold]
fn not_alone() -> SqlError {
    bad_file("end-of-copy marker is not alone on its line")
}

#[cold]
fn other_newline() -> SqlError {
    bad_file("end-of-copy marker does not match previous newline style")
}

/// The bytes of a message of the client; `None` for the last one.
fn data(message: Option<Message>) -> SqlResult<Option<Vec<u8>>> {
    let Some(message) = message else {
        let text = "unexpected EOF on client connection with an open transaction";
        return Err(SqlError::new(states::CONNECTION_FAILURE, text));
    };
    match message.tag {
        message::COPY_DATA => Ok(Some(message.body)),
        message::COPY_DONE => Ok(None),
        message::COPY_FAIL => {
            let why = String::from_utf8_lossy(&message.body);
            let why = why.split('\0').next().unwrap_or_default();
            let text = format!("COPY from stdin failed: {why}");
            Err(SqlError::new(states::QUERY_CANCELED, text))
        }
        message::FLUSH | message::SYNC => Ok(Some(Vec::new())),
        tag => {
            let text = format!("unexpected message type 0x{tag:02X} during COPY from stdin");
            Err(SqlError::new(states::PROTOCOL_VIOLATION, text))
        }
    }
}

impl Lines {
    pub fn new(source: Source, encoding: Encoding) -> Lines {
        Lines {
            source,
            encoding,
            buffer: Vec::new(),
            at: 0,
            raw: Vec::new(),
            ended: false,
            loaded: 0,
            eol: Eol::Unknown,
            number: 0,
            line: String::new(),
            valid: false,
            fields: Vec::new(),
            text: Vec::new(),
        }
    }

    /// The source, to close it.
    pub fn into_source(self) -> Source {
        self.source
    }

    /// The current line.
    pub fn line(&self) -> &str {
        &self.line
    }

    /// The fields of the current line.
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// The text of a field.
    pub fn text(&self, from: usize, to: usize) -> SqlResult<&str> {
        encoding::verify(&self.text[from..to])
    }

    /// Asks for more bytes. `false` when there are no more.
    fn load(&mut self, s: &mut Session, text: bool) -> SqlResult<bool> {
        if self.ended {
            return Ok(false);
        }
        self.buffer.drain(..self.at);
        self.at = 0;
        let whole = text && self.encoding.embeds_ascii();
        let into = if whole { &mut self.raw } else { &mut self.buffer };
        let before = into.len();
        match &mut self.source {
            Source::Client(channel) => match data(channel.receive(s)?)? {
                Some(bytes) => into.extend_from_slice(&bytes),
                None => self.ended = true,
            },
            Source::Server(give) => match give(s)? {
                Some(bytes) => into.extend_from_slice(&bytes),
                None => self.ended = true,
            },
            Source::File(file) => {
                file.read(s, into)?;
                self.ended = into.len() == before;
            }
        }
        self.loaded += (into.len() - before) as i64;
        if whole {
            let end =
                if self.ended { self.raw.len() } else { self.encoding.whole_characters(&self.raw) };
            let bytes: Vec<u8> = self.raw.drain(..end).collect();
            let text = encoding::to_server(s, self.encoding, &bytes)?;
            self.buffer.extend_from_slice(text.as_bytes());
        }
        s.check()?;
        Ok(true)
    }

    /// The byte at a distance from the start of the line.
    fn byte(&mut self, s: &mut Session, i: usize) -> SqlResult<Option<u8>> {
        while self.at + i >= self.buffer.len() {
            if !self.load(s, true)? {
                return Ok(None);
            }
        }
        Ok(Some(self.buffer[self.at + i]))
    }

    /// Reads a line. `true` when it is the end of the data; the line can have something still.
    pub fn next(&mut self, s: &mut Session, options: &Options) -> SqlResult<bool> {
        self.line.clear();
        self.valid = false;
        let first = self.number;
        let (done, length, taken) = self.find_end(s, options)?;
        let bytes = &self.buffer[self.at..self.at + length];
        // The bytes are of the server already when their encoding embeds those of ASCII.
        let encoding =
            if self.encoding.embeds_ascii() { Encoding::default() } else { self.encoding };
        match encoding::to_server(s, encoding, bytes) {
            Ok(text) => self.line.push_str(&text),
            Err(e) => {
                let good = std::str::from_utf8(bytes).map_or_else(|e| e.valid_up_to(), str::len);
                let end = if self.eol == Eol::Nl { b'\n' } else { b'\r' };
                let inside = bytes[..good].iter().filter(|b| **b == end).count() as u64;
                self.number = self.number.min(first + inside);
                return Err(e);
            }
        }
        self.at += taken;
        self.valid = true;
        if done && matches!(self.source, Source::Client(_)) {
            // What comes after the mark of the end is not read.
            while self.load(s, false)? {
                self.at = self.buffer.len();
            }
            (self.at, self.buffer) = (0, Vec::new());
        }
        Ok(done)
    }

    /// Whether the data ends, the length of the line, and that with its end.
    fn find_end(&mut self, s: &mut Session, options: &Options) -> SqlResult<(bool, usize, usize)> {
        let is_csv = options.format == Format::Csv;
        let quote = options.quote;
        let escape = (is_csv && options.escape != quote).then_some(options.escape);
        let stops = move |b: &u8| match *b {
            b'\n' | b'\r' => true,
            b'\\' if !is_csv => true,
            b => is_csv && (b == quote || Some(b) == escape),
        };
        let (mut i, mut quoted, mut escaped) = (0, false, false);
        loop {
            let rest = &self.buffer[self.at + i..];
            let found = rest.iter().position(stops);
            let passed = found.unwrap_or(rest.len());
            i += passed;
            escaped &= passed == 0;
            if found.is_none() {
                if self.load(s, true)? {
                    continue;
                }
                return Ok((true, i, i));
            }
            let c = self.buffer[self.at + i];
            if is_csv {
                if quoted && Some(c) == escape {
                    escaped = !escaped;
                }
                if c == quote && !escaped {
                    quoted = !quoted;
                }
                escaped &= Some(c) == escape;
                if quoted {
                    if c == if self.eol == Eol::Nl { b'\n' } else { b'\r' } {
                        self.number += 1;
                    }
                    i += 1;
                    continue;
                }
            }
            match c {
                b'\r' => return self.carriage_return(s, is_csv, i),
                b'\n' if matches!(self.eol, Eol::Cr | Eol::CrNl) => {
                    return Err(unquoted(is_csv, "newline", "\\n"));
                }
                b'\n' => {
                    self.eol = Eol::Nl;
                    return Ok((false, i, i + 1));
                }
                b'\\' if !is_csv => match self.byte(s, i + 1)? {
                    None => return Ok((true, i + 1, i + 1)),
                    Some(b'.') => return Ok((true, 0, self.end_mark(s, i)?)),
                    Some(_) => i += 2,
                },
                _ => i += 1,
            }
        }
    }

    fn carriage_return(
        &mut self,
        s: &mut Session,
        is_csv: bool,
        i: usize,
    ) -> SqlResult<(bool, usize, usize)> {
        let bad = || unquoted(is_csv, "carriage return", "\\r");
        let pair =
            matches!(self.eol, Eol::Unknown | Eol::CrNl) && self.byte(s, i + 1)? == Some(b'\n');
        if pair {
            self.eol = Eol::CrNl;
            return Ok((false, i, i + 2));
        }
        if matches!(self.eol, Eol::Nl | Eol::CrNl) {
            return Err(bad());
        }
        self.eol = Eol::Cr;
        Ok((false, i, i + 1))
    }

    /// Checks the mark of the end, which is at a distance from the start of the line, and says where it ends.
    fn end_mark(&mut self, s: &mut Session, mark: usize) -> SqlResult<usize> {
        let mut i = mark + 2;
        if self.eol == Eol::CrNl {
            match self.byte(s, i)? {
                Some(b'\n') => return Err(other_newline()),
                Some(b'\r') => i += 1,
                _ => return Err(not_alone()),
            }
        }
        let c = self.byte(s, i)?;
        let same = match c {
            Some(b'\n') => self.eol != Eol::Cr,
            Some(b'\r') => !matches!(self.eol, Eol::Nl | Eol::CrNl),
            _ => return Err(not_alone()),
        };
        if !same {
            return Err(other_newline());
        }
        if mark > 0 {
            return Err(not_alone());
        }
        Ok(i + 1)
    }

    /// Takes the line apart in fields. `columns` is how many the command has.
    pub fn split(&mut self, options: &Options, columns: usize) -> SqlResult<()> {
        self.fields.clear();
        self.text.clear();
        if columns == 0 {
            if self.line.is_empty() {
                return Ok(());
            }
            return Err(bad_file("extra data after last expected column"));
        }
        let is_csv = options.format == Format::Csv;
        let line = self.line.as_bytes();
        let mut at = 0;
        loop {
            let (start, from) = (at, self.text.len());
            // What the field is written with, and whether that can be a mark.
            let (end, next, plain) = if is_csv {
                csv_field(options, line, at, &mut self.text)?
            } else {
                text_field(options, line, at, &mut self.text)?
            };
            let written = &line[start..end];
            let is_default = |d: &String| d.as_bytes() == written;
            self.fields.push(if plain && written == options.null.as_bytes() {
                Field::Null
            } else if self.fields.len() < columns
                && options.default.as_ref().is_some_and(is_default)
            {
                Field::Default
            } else {
                encoding::verify(&self.text[from..])?;
                Field::Text(from, self.text.len())
            });
            match next {
                Some(next) => at = next,
                None => return Ok(()),
            }
        }
    }

    /// Reads some bytes of a binary file. Gives fewer at the end of the data.
    pub fn take(&mut self, s: &mut Session, count: usize) -> SqlResult<&[u8]> {
        while self.buffer.len() - self.at < count && self.load(s, false)? {}
        let end = self.buffer.len().min(self.at + count);
        let from = std::mem::replace(&mut self.at, end);
        Ok(&self.buffer[from..end])
    }
}

/// The byte that a number of up to two more digits is.
fn digits(line: &[u8], at: &mut usize, radix: u32, start: u32) -> u8 {
    let mut value = start;
    for _ in 0..2 {
        let Some(digit) = line.get(*at).and_then(|b| char::from(*b).to_digit(radix)) else { break };
        value = value * radix + digit;
        *at += 1;
    }
    value as u8
}

/// Reads a field from a place of a line: where it ends, where the next one starts, and whether it can be a null.
fn text_field(
    options: &Options,
    line: &[u8],
    from: usize,
    out: &mut Vec<u8>,
) -> SqlResult<(usize, Option<usize>, bool)> {
    let mut at = from;
    loop {
        let rest = &line[at..];
        let stop = rest.iter().position(|b| *b == options.delimiter || *b == b'\\');
        let passed = stop.unwrap_or(rest.len());
        out.extend_from_slice(&rest[..passed]);
        at += passed;
        match line.get(at) {
            None => return Ok((at, None, true)),
            Some(b) if *b == options.delimiter => return Ok((at, Some(at + 1), true)),
            Some(_) => at += 1,
        }
        let Some(c) = line.get(at) else { return Ok((at, None, true)) };
        at += 1;
        out.push(match *c {
            c @ b'0'..=b'7' => digits(line, &mut at, 8, u32::from(c - b'0')),
            b'x' if line.get(at).is_some_and(u8::is_ascii_hexdigit) => digits(line, &mut at, 16, 0),
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            c => c,
        });
    }
}

/// The same, in CSV. A field with quotes is no null.
fn csv_field(
    options: &Options,
    line: &[u8],
    from: usize,
    out: &mut Vec<u8>,
) -> SqlResult<(usize, Option<usize>, bool)> {
    let Options { delimiter, quote, escape, .. } = *options;
    let (mut at, mut plain) = (from, true);
    loop {
        let rest = &line[at..];
        let stop = rest.iter().position(|b| *b == delimiter || *b == quote);
        let passed = stop.unwrap_or(rest.len());
        out.extend_from_slice(&rest[..passed]);
        at += passed;
        match line.get(at) {
            None => return Ok((at, None, plain)),
            Some(b) if *b == delimiter => return Ok((at, Some(at + 1), plain)),
            Some(_) => at += 1,
        }
        plain = false;
        loop {
            let Some(c) = line.get(at).copied() else {
                return Err(bad_file("unterminated CSV quoted field"));
            };
            at += 1;
            if c == escape
                && let Some(next) = line.get(at).copied()
                && (next == escape || next == quote)
            {
                out.push(next);
                at += 1;
                continue;
            }
            if c == quote {
                break;
            }
            out.push(c);
        }
    }
}
