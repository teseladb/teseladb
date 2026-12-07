// Origin: f958b49d4155d1e86fe6bca3ffe091619b20b1192783c4d5a5cf59039648ed50
// Origin: c04ae8d2887d2fe024ee6085833c33931589a122957d3cb7d3037af83c99ec8b
//! The format's text syntax (026 FR-090, FR-117), from its parser: the bodies of the operators defined as functions
//! are written in it.
//!
//! [`Parser`] reads the text left to right. Spaces and comments (`#` to the end of the line) separate tokens; an
//! identifier is a letter or `_` followed by letters, digits and `_`, and a name that is not one goes in double
//! quotes. Literals are integers, floats (with a decimal point or an exponent, and `inf`, `infinity` and `nan` in any
//! case) and strings in double quotes with `\` escaping the next character. What the parser builds is in [`proto`]:
//! [`Parser::parse_type`], [`Parser::parse_tensor`], [`Parser::parse_attribute`], [`Parser::parse_node`],
//! [`Parser::parse_node_list`], [`Parser::parse_graph`], [`Parser::parse_function`] and [`Parser::parse_model`]. A
//! failure gives the original's message: `[ParseError at position (line: L column: C)]`, the line it happened on and
//! what was expected.

pub mod model;
mod onnx;
pub mod proto;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use std::fmt;

use crate::schema::AttrType;
use crate::tensor::dtype::format_type_name;

/// A text the parser refuses, with the original's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

/// What a parse gives.
pub type ParseResult<T> = Result<T, ParseError>;

/// The keywords of the syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyWord {
    None,
    IrVersion,
    OpsetImport,
    ProducerName,
    ProducerVersion,
    Domain,
    ModelVersion,
    DocString,
    MetadataProps,
    Seq,
    Map,
    Optional,
    SparseTensor,
    Overload,
}

impl KeyWord {
    fn lookup(id: &str) -> KeyWord {
        match id {
            "ir_version" => KeyWord::IrVersion,
            "opset_import" => KeyWord::OpsetImport,
            "producer_name" => KeyWord::ProducerName,
            "producer_version" => KeyWord::ProducerVersion,
            "domain" => KeyWord::Domain,
            "model_version" => KeyWord::ModelVersion,
            "doc_string" => KeyWord::DocString,
            "metadata_props" => KeyWord::MetadataProps,
            "seq" => KeyWord::Seq,
            "map" => KeyWord::Map,
            "optional" => KeyWord::Optional,
            "sparse_tensor" => KeyWord::SparseTensor,
            "overload" => KeyWord::Overload,
            _ => KeyWord::None,
        }
    }
}

/// The code of a primitive type's name (`float`, `int64`...), or 0.
fn primitive_type(id: &str) -> i32 {
    (1..=proto::code::LAST).find(|&c| format_type_name(c) == id).unwrap_or(0)
}

/// The type of an attribute's type name (`int`, `floats`...).
fn attribute_type(id: &str) -> Option<AttrType> {
    Some(match id {
        "float" => AttrType::Float,
        "int" => AttrType::Int,
        "string" => AttrType::String,
        "tensor" => AttrType::Tensor,
        "graph" => AttrType::Graph,
        "sparse_tensor" => AttrType::SparseTensor,
        "type_proto" => AttrType::TypeProto,
        "floats" => AttrType::Floats,
        "ints" => AttrType::Ints,
        "strings" => AttrType::Strings,
        "tensors" => AttrType::Tensors,
        "graphs" => AttrType::Graphs,
        "sparse_tensors" => AttrType::SparseTensors,
        "type_protos" => AttrType::TypeProtos,
        _ => return None,
    })
}

/// Kind of a literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiteralType {
    Int,
    Float,
    String,
}

/// A literal: its kind and its text (a string without its quotes and escapes).
#[derive(Clone, Debug)]
struct Literal {
    ty: Option<LiteralType>,
    value: String,
}

/// Longest special float word (`infinity`).
const INFINITY_LENGTH: usize = 8;

/// A parser over a text.
#[derive(Debug)]
pub struct Parser<'t> {
    text: &'t [u8],
    next: usize,
    saved: usize,
}

impl<'t> Parser<'t> {
    /// A parser at the start of a text.
    #[must_use]
    pub fn new(text: &'t str) -> Parser<'t> {
        Parser { text: text.as_bytes(), next: 0, saved: 0 }
    }

    fn peek_byte(&self) -> Option<u8> {
        self.text.get(self.next).copied()
    }

    fn at(&self, i: usize) -> u8 {
        self.text.get(i).copied().unwrap_or(0)
    }

    fn slice(&self, from: usize, to: usize) -> String {
        String::from_utf8_lossy(&self.text[from..to]).into_owned()
    }

    /// Line and column of the next character.
    fn current_pos(&self) -> String {
        let (mut line, mut col) = (1u32, 1u32);
        for &b in &self.text[..self.next.min(self.text.len())] {
            if b == b'\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        format!("(line: {line} column: {col})")
    }

    /// The line holding the last character before the error that is not a space.
    fn error_context(&self) -> String {
        let end = self.text.len();
        if end == 0 {
            return String::new();
        }
        let mut p = if self.next < end { self.next } else { self.next - 1 };
        while p > 0 && self.text[p].is_ascii_whitespace() {
            p -= 1;
        }
        while p > 0 && self.text[p] != b'\n' {
            p -= 1;
        }
        let start = if p > 0 { p + 1 } else { 0 };
        let mut q = start;
        while q < end && self.text[q] != b'\n' {
            q += 1;
        }
        self.slice(start, q)
    }

    /// A failure at the current position with the original's message.
    fn error(&self, message: impl fmt::Display) -> ParseError {
        ParseError(format!(
            "[ParseError at position {}]\nError context: {}\n{message}",
            self.current_pos(),
            self.error_context()
        ))
    }

    fn skip_white_space(&mut self) {
        loop {
            while self.peek_byte().is_some_and(|b| b.is_ascii_whitespace()) {
                self.next += 1;
            }
            if self.peek_byte() != Some(b'#') {
                return;
            }
            while self.peek_byte().is_some_and(|b| b != b'\n') {
                self.next += 1;
            }
        }
    }

    /// The next character after spaces and comments, or 0 at the end.
    fn next_char(&mut self) -> u8 {
        self.skip_white_space();
        self.peek_byte().unwrap_or(0)
    }

    fn matches_raw(&mut self, ch: u8, skip_space: bool) -> bool {
        if skip_space {
            self.skip_white_space();
        }
        if self.peek_byte() == Some(ch) {
            self.next += 1;
            return true;
        }
        false
    }

    /// Consumes `ch` if it comes next.
    fn matches(&mut self, ch: u8) -> bool {
        self.matches_raw(ch, true)
    }

    /// Consumes `ch`, which must come next.
    fn expect(&mut self, ch: u8) -> ParseResult<()> {
        self.expect_raw(ch, true)
    }

    fn expect_raw(&mut self, ch: u8, skip_space: bool) -> ParseResult<()> {
        if self.matches_raw(ch, skip_space) {
            return Ok(());
        }
        Err(self.error(format!("Expected character {} not found.", char::from(ch))))
    }

    /// Whether only spaces and comments remain.
    #[must_use]
    pub fn end_of_input(&mut self) -> bool {
        self.skip_white_space();
        self.next >= self.text.len()
    }

    fn literal(&mut self) -> ParseResult<Literal> {
        let mut decimal_point = false;
        let mut nextch = self.next_char();
        let from = self.next;
        if nextch == b'"' {
            return self.string_literal(from);
        }
        if nextch == b'-' {
            self.next += 1;
            nextch = self.next_char();
        }
        if nextch.is_ascii_alphabetic() {
            if !self.next_is_valid_float_string() {
                return Err(self.error("Encountered invalid float literal!"));
            }
            while self.peek_byte().is_some_and(|b| b.is_ascii_alphabetic()) {
                self.next += 1;
            }
            let value = self.slice(from, self.next);
            return Ok(Literal { ty: Some(LiteralType::Float), value });
        }
        let mut ty = None;
        if nextch.is_ascii_digit() {
            self.next += 1;
            while let Some(b) = self.peek_byte().filter(|b| b.is_ascii_digit() || *b == b'.') {
                if b == b'.' {
                    if decimal_point {
                        break;
                    }
                    decimal_point = true;
                }
                self.next += 1;
            }
            if matches!(self.peek_byte(), Some(b'e' | b'E')) {
                decimal_point = true;
                self.next += 1;
                if matches!(self.peek_byte(), Some(b'+' | b'-')) {
                    self.next += 1;
                }
                while self.peek_byte().is_some_and(|b| b.is_ascii_digit()) {
                    self.next += 1;
                }
            }
            ty = Some(if decimal_point { LiteralType::Float } else { LiteralType::Int });
        }
        Ok(Literal { ty, value: self.slice(from, self.next) })
    }

    fn string_literal(&mut self, from: usize) -> ParseResult<Literal> {
        self.next += 1;
        let mut has_escape = false;
        while self.peek_byte().is_some_and(|b| b != b'"') {
            if self.peek_byte() == Some(b'\\') {
                has_escape = true;
                self.next += 1;
                if self.next >= self.text.len() {
                    return Err(self.error("Incomplete string literal."));
                }
            }
            self.next += 1;
        }
        if self.next >= self.text.len() {
            return Err(self.error("Incomplete string literal."));
        }
        self.next += 1;
        let inner = &self.text[from + 1..self.next - 1];
        let value = if has_escape {
            let mut out = Vec::with_capacity(inner.len());
            let mut it = inner.iter();
            while let Some(&b) = it.next() {
                out.push(if b == b'\\' { it.next().copied().unwrap_or(b) } else { b });
            }
            String::from_utf8_lossy(&out).into_owned()
        } else {
            String::from_utf8_lossy(inner).into_owned()
        };
        Ok(Literal { ty: Some(LiteralType::String), value })
    }

    /// Whether the next word is `inf`, `infinity` or `nan`, in any case, with no digit after it.
    fn next_is_valid_float_string(&mut self) -> bool {
        let nextch = self.next_char();
        let from = self.next;
        if !nextch.is_ascii_alphabetic() {
            return false;
        }
        let mut end = from;
        while self.at(end).is_ascii_alphabetic() && end - from <= INFINITY_LENGTH {
            end += 1;
        }
        if self.at(end).is_ascii_digit() {
            return false;
        }
        let candidate = self.slice(from, end).to_ascii_lowercase();
        matches!(candidate.as_str(), "inf" | "infinity" | "nan")
    }

    fn parse_i64(&mut self) -> ParseResult<i64> {
        let lit = self.literal()?;
        if lit.ty != Some(LiteralType::Int) {
            return Err(self.error("Integer value expected, but not found."));
        }
        lit.value.parse().map_err(|_| self.error("Integer value expected, but not found."))
    }

    fn parse_u64(&mut self) -> ParseResult<u64> {
        let lit = self.literal()?;
        if lit.ty != Some(LiteralType::Int) {
            return Err(self.error("Integer value expected, but not found."));
        }
        lit.value.parse().map_err(|_| self.error("Integer value expected, but not found."))
    }

    fn parse_f32(&mut self) -> ParseResult<f32> {
        let lit = self.literal()?;
        match lit.ty {
            Some(LiteralType::Int | LiteralType::Float) => {
                float32_of(&lit.value).ok_or_else(|| self.error("Unexpected literal type."))
            }
            _ => Err(self.error("Unexpected literal type.")),
        }
    }

    fn parse_f64(&mut self) -> ParseResult<f64> {
        let lit = self.literal()?;
        match lit.ty {
            Some(LiteralType::Int | LiteralType::Float) => {
                float_of(&lit.value).ok_or_else(|| self.error("Unexpected literal type."))
            }
            _ => Err(self.error("Unexpected literal type.")),
        }
    }

    /// A string literal in double quotes.
    ///
    /// # Errors
    ///
    /// No string literal next.
    pub fn parse_string(&mut self) -> ParseResult<String> {
        let lit = self.literal()?;
        if lit.ty != Some(LiteralType::String) {
            return Err(self.error("String value expected, but not found."));
        }
        Ok(lit.value)
    }

    /// An identifier, keywords included, or an empty one.
    fn optional_identifier(&mut self) -> String {
        self.skip_white_space();
        let from = self.next;
        if self.peek_byte().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') {
            self.next += 1;
            while self.peek_byte().is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_') {
                self.next += 1;
            }
        }
        self.slice(from, self.next)
    }

    fn identifier(&mut self) -> ParseResult<String> {
        let id = self.optional_identifier();
        if id.is_empty() {
            return Err(self.error("Identifier expected but not found."));
        }
        Ok(id)
    }

    fn quotable_identifier(&mut self) -> ParseResult<String> {
        if self.next_char() == b'"' {
            return self.parse_string();
        }
        self.identifier()
    }

    fn optional_quotable_identifier(&mut self) -> ParseResult<String> {
        if self.next_char() == b'"' {
            return self.parse_string();
        }
        Ok(self.optional_identifier())
    }

    /// An optional quotable identifier and whether one was found: an empty one before a comma counts.
    fn optional_quotable_identifier_found(&mut self) -> ParseResult<(String, bool)> {
        if self.next_char() == b'"' {
            return Ok((self.parse_string()?, true));
        }
        let id = self.optional_identifier();
        let found = !id.is_empty() || self.next_char() == b',';
        Ok((id, found))
    }

    fn peek_identifier(&mut self) -> String {
        self.saved = self.next;
        let id = self.optional_identifier();
        self.next = self.saved;
        id
    }

    fn keyword(&mut self) -> ParseResult<KeyWord> {
        Ok(KeyWord::lookup(&self.identifier()?))
    }
}

/// A float literal's value as the original's `stod` reads it: numbers, and `inf`, `infinity` and `nan` with a sign.
fn float_of(text: &str) -> Option<f64> {
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let value = match body.to_ascii_lowercase().as_str() {
        "inf" | "infinity" => f64::INFINITY,
        "nan" => f64::NAN,
        _ => body.parse::<f64>().ok()?,
    };
    Some(if negative { -value } else { value })
}

/// A float literal's value as the original's `stof` reads it, rounded once to `f32`.
fn float32_of(text: &str) -> Option<f32> {
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let value = match body.to_ascii_lowercase().as_str() {
        "inf" | "infinity" => f32::INFINITY,
        "nan" => f32::NAN,
        _ => body.parse::<f32>().ok()?,
    };
    Some(if negative { -value } else { value })
}
