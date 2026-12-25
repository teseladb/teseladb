//! The text and the binary forms of arrays.

use teseladb_rel_core::array::{Array, MAX_DIMENSIONS, MAX_ELEMENTS, count};
use teseladb_rel_core::{
    Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, SqlState, states,
};

use super::{check_bounds, empty, layout_of, take_apart, to_value, too_many};
use crate::support::call::IoKind;
use crate::support::wire::{Message, put_counted};
use crate::support::{Fail, Io, Read, finish, format_type, is_space, soft};

/// What goes between the dimensions and the elements.
const ASSIGN: &str = "=";

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("array_in", array_in),
        ("array_out", array_out),
        ("array_recv", array_recv),
        ("array_send", array_send),
        // The value says of what type its elements are.
        ("anyarray_out", array_out),
        ("anyarray_send", array_send),
        ("anycompatiblearray_out", array_out),
        ("anycompatiblearray_send", array_send),
    ]);
}

fn fail(code: SqlState, message: impl Into<String>) -> Fail {
    Fail::Soft(SqlError::new(code, message))
}

fn array_in(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let type_mod = call.arg_opt(2).map_or(Ok(-1), Datum::as_i32)?;
    let value = read_text(s, call.arg_bytes(0)?, call.arg_oid(1)?, type_mod);
    finish(call, value.map(Some))
}

/// Reads the text of an array.
pub fn read_text(s: &mut Session, text: &[u8], element: Oid, type_mod: i32) -> Read<Datum> {
    let mut input = Io::new(s, element, IoKind::Input)?;
    let mut p = Parser { text, at: 0, delimiter: input.delimiter, nulls: true };
    p.nulls = s.guc.on("array_nulls", true);
    let (mut lengths, lower) = p.dimensions()?;
    if lengths.is_empty() {
        if p.peek() != b'{' {
            return Err(p.malformed("Array value must start with \"{\" or dimension information."));
        }
    } else {
        if !p.text[p.at..].starts_with(ASSIGN.as_bytes()) {
            return Err(p.malformed(&format!("Missing \"{ASSIGN}\" after array dimensions.")));
        }
        p.at += ASSIGN.len();
        p.spaces();
        if p.peek() != b'{' {
            return Err(p.malformed("Array contents must start with \"{\"."));
        }
    }
    // What reads the elements can run functions of a user, which can drop the type.
    let layout = layout_of(s, element)?;
    let values = p.elements(s, &mut lengths, &mut input, type_mod)?;
    p.spaces();
    if p.at < text.len() {
        return Err(p.malformed("Junk after closing right brace."));
    }
    if values.is_empty() {
        return Ok(to_value(&empty(element), layout)?);
    }
    let mut lower = lower;
    lower.resize(lengths.len(), 1);
    let array = Array { element, lengths, lower, values };
    to_value(&array, layout).map_err(Fail::Soft)
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    delimiter: u8,
    nulls: bool,
}

enum Token {
    Open,
    Close,
    Delimiter,
    Element,
    Null,
}

impl Parser<'_> {
    /// The next byte, 0 at the end.
    fn peek(&self) -> u8 {
        self.text.get(self.at).copied().unwrap_or(0)
    }

    fn spaces(&mut self) {
        while is_space(self.peek()) {
            self.at += 1;
        }
    }

    #[cold]
    fn malformed(&self, detail: &str) -> Fail {
        let text = String::from_utf8_lossy(self.text);
        let message = format!("malformed array literal: \"{text}\"");
        Fail::Soft(SqlError::new(states::INVALID_TEXT_REPRESENTATION, message).detail(detail))
    }

    #[cold]
    fn unexpected(&self, c: u8) -> Fail {
        self.malformed(&format!("Unexpected \"{}\" character.", c as char))
    }

    /// The dimensions before the elements: their lengths and their lower bounds.
    fn dimensions(&mut self) -> Read<(Vec<i32>, Vec<i32>)> {
        let (mut lengths, mut lower) = (Vec::new(), Vec::new());
        loop {
            self.spaces();
            if self.peek() != b'[' {
                return Ok((lengths, lower));
            }
            self.at += 1;
            if lengths.len() >= MAX_DIMENSIONS {
                return Err(too_deep());
            }
            let Some(first) = self.bound()? else {
                return Err(
                    self.malformed("\"[\" must introduce explicitly-specified array dimensions.")
                );
            };
            let (low, high) = if self.peek() == b':' {
                self.at += 1;
                match self.bound()? {
                    Some(high) => (first, high),
                    None => return Err(self.malformed("Missing array dimension value.")),
                }
            } else {
                (1, first)
            };
            if self.peek() != b']' {
                return Err(self.malformed("Missing \"]\" after array dimensions."));
            }
            self.at += 1;
            if high < low {
                return Err(fail(
                    states::ARRAY_SUBSCRIPT_ERROR,
                    "upper bound cannot be less than lower bound",
                ));
            }
            if high == i32::MAX {
                let message = format!("array upper bound is too large: {high}");
                return Err(fail(states::PROGRAM_LIMIT_EXCEEDED, message));
            }
            let length = high.checked_sub(low).and_then(|n| n.checked_add(1));
            lengths.push(length.ok_or_else(|| Fail::Soft(too_many()))?);
            lower.push(low);
        }
    }

    /// The number of a dimension, or `None` when there is none.
    fn bound(&mut self) -> Read<Option<i32>> {
        let start = self.at;
        if !self.peek().is_ascii_digit() && !matches!(self.peek(), b'-' | b'+') {
            return Ok(None);
        }
        let negative = self.peek() == b'-';
        if !self.peek().is_ascii_digit() {
            self.at += 1;
        }
        let digits = self.at;
        let mut n = 0i64;
        while self.peek().is_ascii_digit() {
            n = n.saturating_mul(10).saturating_add(i64::from(self.peek() - b'0'));
            self.at += 1;
        }
        if self.at == digits {
            self.at = start;
            return Ok(None);
        }
        let n = if negative { -n } else { n };
        match i32::try_from(n) {
            Ok(n) => Ok(Some(n)),
            Err(_) => {
                Err(fail(states::PROGRAM_LIMIT_EXCEEDED, "array bound is out of integer range"))
            }
        }
    }

    /// The elements, from the first brace to its match. `lengths` has the dimensions given or none.
    fn elements(
        &mut self,
        s: &mut Session,
        lengths: &mut Vec<i32>,
        input: &mut Io,
        type_mod: i32,
    ) -> Read<Vec<Option<Datum>>> {
        let given = !lengths.is_empty();
        let mut frozen = given;
        // The length of each level so far, and the length its first array had.
        let mut open: Vec<i32> = Vec::new();
        let mut known: Vec<Option<i32>> = lengths.iter().map(|n| Some(*n)).collect();
        let (mut values, mut buffer) = (Vec::new(), Vec::new());
        let mut after_item = false;
        loop {
            match self.token(&mut buffer)? {
                Token::Open => {
                    if after_item {
                        return Err(self.unexpected(b'{'));
                    }
                    if open.len() >= MAX_DIMENSIONS {
                        return Err(too_deep());
                    }
                    open.push(0);
                    if open.len() > known.len() {
                        if frozen {
                            return Err(self.wrong_dimensions(given));
                        }
                        known.push(None);
                    }
                }
                Token::Close => {
                    let length = open.pop().unwrap_or(0);
                    if length > 0 && !after_item {
                        return Err(self.unexpected(b'}'));
                    }
                    if let Some(outer) = open.last_mut() {
                        *outer += 1;
                    }
                    match &mut known[open.len()] {
                        known @ None => *known = Some(length),
                        Some(known) if *known != length => {
                            return Err(self.wrong_dimensions(given));
                        }
                        Some(_) => {}
                    }
                    after_item = true;
                }
                Token::Delimiter => {
                    if !after_item {
                        return Err(self.unexpected(self.delimiter));
                    }
                    after_item = false;
                }
                token @ (Token::Element | Token::Null) => {
                    if after_item {
                        return Err(self.malformed("Unexpected array element."));
                    }
                    if values.len() >= MAX_ELEMENTS {
                        return soft(too_many());
                    }
                    let text = matches!(token, Token::Element).then_some(buffer.as_slice());
                    let value = input.read(s, text, type_mod)?;
                    values.push(if text.is_some() { value } else { None });
                    frozen = true;
                    if open.len() != known.len() {
                        return Err(self.wrong_dimensions(given));
                    }
                    if let Some(level) = open.last_mut() {
                        *level += 1;
                    }
                    after_item = true;
                }
            }
            if open.is_empty() {
                *lengths = known.into_iter().map(|n| n.unwrap_or(0)).collect();
                return Ok(values);
            }
        }
    }

    #[cold]
    fn wrong_dimensions(&self, given: bool) -> Fail {
        self.malformed(if given {
            "Specified array dimensions do not match array contents."
        } else {
            "Multidimensional arrays must have sub-arrays with matching dimensions."
        })
    }

    #[cold]
    fn ended(&self) -> Fail {
        self.malformed("Unexpected end of input.")
    }

    /// The next token; the text of an element is left in `buffer`.
    fn token(&mut self, buffer: &mut Vec<u8>) -> Read<Token> {
        buffer.clear();
        self.spaces();
        if self.at >= self.text.len() {
            return Err(self.ended());
        }
        match self.peek() {
            b'{' => {
                self.at += 1;
                Ok(Token::Open)
            }
            b'}' => {
                self.at += 1;
                Ok(Token::Close)
            }
            b'"' => {
                self.at += 1;
                self.quoted(buffer)
            }
            c if c == self.delimiter => {
                self.at += 1;
                Ok(Token::Delimiter)
            }
            _ => self.unquoted(buffer),
        }
    }

    fn escaped(&mut self, buffer: &mut Vec<u8>) -> Read<()> {
        self.at += 1;
        let c = *self.text.get(self.at).ok_or_else(|| self.ended())?;
        buffer.push(c);
        self.at += 1;
        Ok(())
    }

    fn quoted(&mut self, buffer: &mut Vec<u8>) -> Read<Token> {
        loop {
            match self.text.get(self.at) {
                None => return Err(self.ended()),
                Some(b'\\') => self.escaped(buffer)?,
                Some(b'"') => break,
                Some(c) => {
                    buffer.push(*c);
                    self.at += 1;
                }
            }
        }
        self.at += 1;
        self.spaces();
        match self.text.get(self.at) {
            None => Err(self.ended()),
            Some(c) if *c == self.delimiter || matches!(c, b'}' | b'{') => Ok(Token::Element),
            Some(_) => Err(self.malformed("Incorrectly quoted array element.")),
        }
    }

    fn unquoted(&mut self, buffer: &mut Vec<u8>) -> Read<Token> {
        // The spaces at the end are not of the element, unless they were escaped.
        let (mut length, mut escapes) = (0, false);
        loop {
            match self.text.get(self.at) {
                None => return Err(self.ended()),
                Some(b'{') => return Err(self.unexpected(b'{')),
                Some(b'"') => return Err(self.malformed("Incorrectly quoted array element.")),
                Some(b'\\') => {
                    self.escaped(buffer)?;
                    length = buffer.len();
                    escapes = true;
                }
                Some(c) if *c == self.delimiter || *c == b'}' => {
                    buffer.truncate(length);
                    let null = self.nulls && !escapes && buffer.eq_ignore_ascii_case(b"NULL");
                    return Ok(if null { Token::Null } else { Token::Element });
                }
                Some(c) => {
                    buffer.push(*c);
                    if !is_space(*c) {
                        length = buffer.len();
                    }
                    self.at += 1;
                }
            }
        }
    }
}

#[cold]
fn too_deep() -> Fail {
    fail(
        states::PROGRAM_LIMIT_EXCEEDED,
        format!("number of array dimensions exceeds the maximum allowed ({MAX_DIMENSIONS})"),
    )
}

fn array_out(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    write_text(s, call.arg(0)?).map(|text| Some(text.into()))
}

fn needs_quotes(text: &[u8], delimiter: u8) -> bool {
    text.is_empty()
        || text.eq_ignore_ascii_case(b"NULL")
        || text
            .iter()
            .any(|c| matches!(c, b'"' | b'\\' | b'{' | b'}') || *c == delimiter || is_space(*c))
}

/// The text of an array.
pub fn write_text(s: &mut Session, value: &Datum) -> SqlResult<Vec<u8>> {
    let (array, _) = take_apart(s, value)?;
    if array.values.is_empty() {
        return Ok(b"{}".to_vec());
    }
    let mut output = Io::new(s, array.element, IoKind::Output)?;
    let mut out = Vec::new();
    if array.lower.iter().any(|l| *l != 1) {
        for (length, lower) in array.lengths.iter().zip(&array.lower) {
            out.extend_from_slice(format!("[{lower}:{}]", lower + length - 1).as_bytes());
        }
        out.extend_from_slice(ASSIGN.as_bytes());
    }
    let last = array.lengths.len() - 1;
    let mut place = vec![0; array.lengths.len()];
    out.extend(std::iter::repeat_n(b'{', last + 1));
    for (i, value) in array.values.iter().enumerate() {
        if i > 0 {
            // The dimensions that end here close, and as many open again.
            let mut level = last;
            place[level] += 1;
            while place[level] == array.lengths[level] {
                place[level] = 0;
                out.push(b'}');
                level -= 1;
                place[level] += 1;
            }
            out.push(output.delimiter);
            out.extend(std::iter::repeat_n(b'{', last - level));
        }
        let Some(value) = value else {
            out.extend_from_slice(b"NULL");
            continue;
        };
        let text = output.write(s, value)?;
        if !needs_quotes(&text, output.delimiter) {
            out.extend_from_slice(&text);
            continue;
        }
        out.push(b'"');
        for c in text.iter() {
            if matches!(c, b'"' | b'\\') {
                out.push(b'\\');
            }
            out.push(*c);
        }
        out.push(b'"');
    }
    out.extend(std::iter::repeat_n(b'}', last + 1));
    Ok(out)
}

fn array_recv(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut m = Message::new(call.arg_bytes(0)?);
    let expected = call.arg_oid(1)?;
    let type_mod = call.arg_i32(2)?;
    let invalid = |message: String| SqlError::new(states::INVALID_BINARY_REPRESENTATION, message);
    let dimensions = m.i32()?;
    if dimensions < 0 {
        return Err(invalid(format!("invalid number of dimensions: {dimensions}")));
    }
    super::check_dimensions(dimensions as usize)?;
    let flags = m.i32()?;
    if flags != 0 && flags != 1 {
        return Err(invalid("invalid array flags".into()));
    }
    let element = Oid(m.u32()?);
    // The identifiers of the types a user made differ between databases; those of the first catalogs do not.
    let fixed = |oid: Oid| oid.0 < 10000;
    if element != expected && fixed(element) && fixed(expected) {
        let (found, wanted) = (format_type(s, element)?, format_type(s, expected)?);
        return Err(SqlError::new(
            states::DATATYPE_MISMATCH,
            format!(
                "binary data has array element type {element} ({found}) instead of expected {expected} ({wanted})"
            ),
        ));
    }
    let (mut lengths, mut lower) = (Vec::new(), Vec::new());
    for _ in 0..dimensions {
        lengths.push(m.i32()?);
        lower.push(m.i32()?);
    }
    let total = count(&lengths)?;
    check_bounds(&lengths, &lower)?;
    let mut input = Io::new(s, expected, IoKind::Receive)?;
    let layout = layout_of(s, expected)?;
    if total == 0 {
        m.end()?;
        return to_value(&empty(expected), layout).map(Some);
    }
    let mut values = Vec::with_capacity(total.min(m.rest.len()));
    for _ in 0..total {
        let length = m.i32()?;
        if length < -1 || i64::from(length) > m.rest.len() as i64 {
            return Err(invalid("insufficient data left in message".into()));
        }
        let bytes = if length < 0 { None } else { Some(m.take(length as usize)?) };
        let value = input.read(s, bytes, type_mod)?;
        values.push(if bytes.is_some() { value } else { None });
    }
    m.end()?;
    to_value(&Array { element: expected, lengths, lower, values }, layout).map(Some)
}

fn array_send(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let value = call.arg(0)?;
    let nulls = value.as_bytes()?.get(4..8).is_some_and(|b| b != [0; 4]);
    let (array, _) = take_apart(s, value)?;
    let mut output = Io::new(s, array.element, IoKind::Send)?;
    let mut out = Vec::new();
    out.extend_from_slice(&(array.lengths.len() as i32).to_be_bytes());
    out.extend_from_slice(&i32::from(nulls).to_be_bytes());
    out.extend_from_slice(&array.element.0.to_be_bytes());
    for (length, lower) in array.lengths.iter().zip(&array.lower) {
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&lower.to_be_bytes());
    }
    for value in &array.values {
        match value {
            Some(value) => put_counted(&mut out, &output.write(s, value)?),
            None => out.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    Ok(Some(out.into()))
}
