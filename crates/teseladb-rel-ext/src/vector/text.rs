//! The text of the vectors: `[1,2,3]`, and `{1:1,3:3}/3` for one that says only what is not zero.

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_types::float::{format_f32, read_real};
use teseladb_rel_types::numutils::is_space;

use super::check::{self, Kind};
use super::dense::Element;
use super::sparse::{self, Sparse};

/// What is left of a text to read.
struct Reader<'a> {
    kind: Kind,
    whole: &'a str,
    rest: &'a str,
}

impl<'a> Reader<'a> {
    fn new(kind: Kind, whole: &'a str) -> Self {
        Reader { kind, whole, rest: whole }
    }

    #[cold]
    fn bad(&self) -> SqlError {
        let Kind { name, .. } = self.kind;
        let message = format!("invalid input syntax for type {name}: \"{}\"", self.whole);
        SqlError::new(states::INVALID_TEXT_REPRESENTATION, message)
    }

    fn skip_spaces(&mut self) {
        self.rest = self.rest.trim_start_matches(|c| u8::try_from(c).is_ok_and(is_space));
    }

    /// Whether this comes next, after some spaces. If so, it is taken.
    fn take(&mut self, wanted: char) -> bool {
        self.skip_spaces();
        let rest = self.rest.strip_prefix(wanted);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    /// A number, the text it was read from and whether it is out of range.
    fn real(&mut self) -> SqlResult<(f32, &'a str, bool)> {
        self.skip_spaces();
        let (value, rest, out_of_range) = read_real(self.rest).ok_or_else(|| self.bad())?;
        let text = &self.rest[..self.rest.len() - rest.len()];
        self.rest = rest;
        Ok((value, text, out_of_range))
    }

    /// An integer. One that does not fit is the nearest that does.
    fn integer(&mut self) -> SqlResult<i32> {
        self.skip_spaces();
        let unsigned = self.rest.strip_prefix(['-', '+']).unwrap_or(self.rest);
        let is_digit = |c: char| c.is_ascii_digit();
        let after = unsigned.trim_start_matches(is_digit);
        if after.len() == unsigned.len() {
            return Err(self.bad());
        }
        let text = &self.rest[..self.rest.len() - after.len()];
        self.rest = after;
        let limit = if text.starts_with('-') { i32::MIN } else { i32::MAX };
        Ok(text.parse().unwrap_or(limit))
    }

    /// The error of a number that is out of the range of the type.
    #[cold]
    fn out_of_range(&self, text: &str) -> SqlError {
        out_of_range(text, self.kind.name)
    }

    /// Fails if there is something left.
    fn end(&mut self, detail: &str) -> SqlResult<()> {
        self.skip_spaces();
        if self.rest.is_empty() { Ok(()) } else { Err(self.bad().detail(detail)) }
    }
}

/// The error of a number that the type does not have.
#[cold]
pub(super) fn out_of_range(text: &str, name: &str) -> SqlError {
    let message = format!("\"{text}\" is out of range for type {name}");
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message)
}

/// A vector that says all its numbers.
pub(super) fn parse<E: Element>(text: &str, type_mod: i32) -> SqlResult<Vec<E>> {
    let kind = E::KIND;
    let mut r = Reader::new(kind, text);
    if !r.take('[') {
        return Err(r.bad().detail("Vector contents must start with \"[\"."));
    }
    r.skip_spaces();
    if r.rest.starts_with(']') {
        return Err(kind.too_few());
    }
    let mut values = Vec::new();
    loop {
        if values.len() == kind.most as usize {
            return Err(kind.too_many());
        }
        let (value, written, out_of_range) = r.real()?;
        let element = E::nearest(value);
        let is_infinite = element.real().is_infinite();
        if is_infinite && (out_of_range || value.is_finite()) {
            return Err(r.out_of_range(written));
        }
        check::finite(kind.name, element.real())?;
        values.push(element);
        if r.take(']') {
            break;
        }
        if !r.take(',') {
            return Err(r.bad());
        }
    }
    r.end("Junk after closing right brace.")?;
    check::expected(type_mod, values.len() as i32)?;
    Ok(values)
}

/// Writes a vector that says all its numbers.
pub(super) fn write(values: impl Iterator<Item = f32>) -> String {
    let mut out = String::from("[");
    for (i, value) in values.enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&shortest(value));
    }
    out.push(']');
    out
}

/// The shortest text of a number, whatever the settings of the session are.
pub(super) fn shortest(value: f32) -> String {
    format_f32(value, 1)
}

/// A vector that says only what is not zero.
pub(super) fn parse_sparse(text: &str, type_mod: i32) -> SqlResult<Sparse> {
    let kind = sparse::KIND;
    let mut r = Reader::new(kind, text);
    if !r.take('{') {
        return Err(r.bad().detail("Vector contents must start with \"{\"."));
    }
    let mut elements = Vec::new();
    if !r.take('}') {
        loop {
            // The first dimension is 1 in the text and 0 in the value.
            let index = r.integer()?.saturating_sub(1);
            if !r.take(':') {
                return Err(r.bad());
            }
            let (value, written, out_of_range) = r.real()?;
            if out_of_range {
                return Err(r.out_of_range(written));
            }
            check::finite(kind.name, value)?;
            elements.push((index, value));
            if r.take('}') {
                break;
            }
            if !r.take(',') {
                return Err(r.bad());
            }
        }
    }
    if !r.take('/') {
        return Err(r.bad().detail("Unexpected end of input."));
    }
    let dimensions = r.integer()?;
    r.end("Junk after closing.")?;
    kind.dimensions(dimensions)?;
    check::expected(type_mod, dimensions)?;
    elements.sort_by_key(|(index, _)| *index);
    for (i, (index, _)) in elements.iter().enumerate() {
        sparse::in_bounds(*index, dimensions)?;
        if i > 0 && elements[i - 1].0 == *index {
            return Err(sparse::duplicate());
        }
    }
    Sparse::new(dimensions, elements)
}

/// Writes a vector that says only what is not zero.
pub(super) fn write_sparse(vector: &Sparse) -> String {
    let elements = vector.elements().map(|(i, v)| format!("{}:{}", i + 1, shortest(v)));
    format!("{{{}}}/{}", elements.collect::<Vec<_>>().join(","), vector.dimensions)
}
