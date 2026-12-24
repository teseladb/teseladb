//! Translated from src/pl/plpgsql/src/pl_scanner.c of the reference (see NOTICE): the tokens of the procedural language,
//! with the names of variables already found.

mod core;
mod names;

use teseladb_rel_core::{Session, SqlError, SqlResult};

pub use self::core::{error_at, positioned};
pub use names::{Named, Names};

/// Where a token is, in bytes of the text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    /// Its first byte.
    pub start: usize,
    /// The byte after its last one.
    pub end: usize,
}

/// A token.
#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// The end of the text.
    End,
    /// A word of the language. The reserved ones are always this; the others, when they are not a variable.
    Kw(&'static str),
    /// A name that is neither a variable nor a word of the language.
    Word {
        /// The name.
        name: String,
        /// Whether it was between quotes.
        quoted: bool,
    },
    /// A name of several parts that is not a variable.
    Words(Vec<String>),
    /// A variable.
    Var(VarRef),
    /// A character with a meaning of its own.
    Char(char),
    /// An integer.
    Int(i32),
    /// A text.
    Text(String),
    /// `..`
    DotDot,
    /// `:=`
    ColonEquals,
    /// `=>`
    EqualsGreater,
    /// `::`
    TypeCast,
    /// `<<`
    LessLess,
    /// `>>`
    GreaterGreater,
    /// Another operator or literal, which only matters inside an expression.
    Other,
    /// A name before it is looked for.
    Ident {
        /// The name.
        name: String,
        /// Whether it was between quotes.
        quoted: bool,
    },
    /// A `$n` before it is looked for.
    Param(String),
}

/// A variable, as the text names it.
#[derive(Clone, Debug, PartialEq)]
pub struct VarRef {
    /// Its number.
    pub number: usize,
    /// The parts of its name.
    pub names: Vec<String>,
    /// Whether it is one name between quotes.
    pub quoted: bool,
}

impl VarRef {
    /// Its name as the text has it, when it has one part.
    pub fn simple(&self) -> Option<&str> {
        match &self.names[..] {
            [name] => Some(name),
            _ => None,
        }
    }

    /// Its name with every part.
    pub fn full(&self) -> String {
        self.names.join(".")
    }
}

/// Which names are looked for among the variables.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lookup {
    /// The ones of statements.
    #[default]
    Normal,
    /// None: they are being declared.
    Declare,
    /// Only the ones of several parts, so that the fields they name are known to the function.
    Expression,
}

/// Gives the number of a field of a record, making it the first time it is named.
pub trait Fields {
    /// The field of the record.
    fn field(&mut self, record: usize, name: &str) -> usize;
}

/// The words of the language that can also be a name.
const UNRESERVED: &[&str] = &[
    "absolute",
    "alias",
    "and",
    "array",
    "assert",
    "backward",
    "call",
    "chain",
    "close",
    "collate",
    "column",
    "column_name",
    "commit",
    "constant",
    "constraint",
    "constraint_name",
    "continue",
    "current",
    "cursor",
    "datatype",
    "debug",
    "default",
    "detail",
    "diagnostics",
    "do",
    "dump",
    "elseif",
    "elsif",
    "errcode",
    "error",
    "exception",
    "execute",
    "exit",
    "fetch",
    "first",
    "forward",
    "get",
    "hint",
    "import",
    "info",
    "insert",
    "is",
    "last",
    "log",
    "merge",
    "message",
    "message_text",
    "move",
    "next",
    "no",
    "notice",
    "open",
    "option",
    "perform",
    "pg_context",
    "pg_datatype_name",
    "pg_exception_context",
    "pg_exception_detail",
    "pg_exception_hint",
    "pg_routine_oid",
    "print_strict_params",
    "prior",
    "query",
    "raise",
    "relative",
    "return",
    "returned_sqlstate",
    "reverse",
    "rollback",
    "row_count",
    "rowtype",
    "schema",
    "schema_name",
    "scroll",
    "slice",
    "sqlstate",
    "stacked",
    "strict",
    "table",
    "table_name",
    "type",
    "use_column",
    "use_variable",
    "variable_conflict",
    "warning",
];

/// Whether a word of the language can also be a name.
pub fn unreserved(word: &str) -> bool {
    UNRESERVED.binary_search(&word).is_ok()
}

/// Reads the text of a function.
pub struct Lexer<'a> {
    core: self::core::Core<'a>,
    /// Which names are looked for.
    pub lookup: Lookup,
    /// The names in sight.
    pub names: Names,
    /// Where the last token was.
    pub span: Span,
    previous: Tok,
    pushed: Vec<(Tok, Span)>,
    line: (usize, usize),
}

impl<'a> Lexer<'a> {
    /// Starts at the beginning of a text.
    pub fn new(text: &'a str) -> Lexer<'a> {
        Lexer {
            core: self::core::Core { text, at: 0 },
            lookup: Lookup::Normal,
            names: Names::default(),
            span: Span::default(),
            previous: Tok::End,
            pushed: Vec::new(),
            line: (0, 1),
        }
    }

    /// The text.
    pub fn text(&self) -> &'a str {
        self.core.text
    }

    fn raw(&mut self, s: &Session) -> SqlResult<(Tok, Span)> {
        match self.pushed.pop() {
            Some(token) => Ok(token),
            None => self.core.next(s),
        }
    }

    /// The next token.
    pub fn next(&mut self, s: &Session, fields: &mut dyn Fields) -> SqlResult<Tok> {
        let (tok, mut span) = self.raw(s)?;
        let tok = match tok {
            Tok::Ident { name, quoted } => self.named(s, fields, (name, quoted), &mut span)?,
            Tok::Param(name) => self.named(s, fields, (name, false), &mut span)?,
            other => other,
        };
        self.span = span;
        self.previous = tok.clone();
        Ok(tok)
    }

    /// Whether the last token leaves the text where a statement starts.
    fn at_statement(&self) -> bool {
        matches!(self.previous, Tok::Char(';') | Tok::Kw("begin" | "then" | "else" | "loop"))
    }

    fn named(
        &mut self,
        s: &Session,
        fields: &mut dyn Fields,
        (name, quoted): (String, bool),
        span: &mut Span,
    ) -> SqlResult<Tok> {
        let second = self.raw(s)?;
        if second.0 != Tok::Char('.') {
            // At the start of a statement a variable is one only if it is assigned to.
            let assigned = matches!(second.0, Tok::Char('=' | '[') | Tok::ColonEquals);
            self.pushed.push(second);
            return Ok(self.one(name, quoted, assigned || !self.at_statement()));
        }
        let third = self.raw(s)?;
        let Tok::Ident { name: field, .. } = &third.0 else {
            self.pushed.push(third);
            self.pushed.push(second);
            return Ok(self.one(name, quoted, true));
        };
        let field = field.clone();
        span.end = third.1.end;
        let fourth = self.raw(s)?;
        if fourth.0 != Tok::Char('.') {
            self.pushed.push(fourth);
            return Ok(self.several(fields, vec![name, field]));
        }
        let fifth = self.raw(s)?;
        let Tok::Ident { name: last, .. } = &fifth.0 else {
            self.pushed.push(fifth);
            self.pushed.push(fourth);
            return Ok(self.several(fields, vec![name, field]));
        };
        span.end = fifth.1.end;
        let names = vec![name, field, last.clone()];
        Ok(self.several(fields, names))
    }

    fn one(&self, name: String, quoted: bool, look: bool) -> Tok {
        if look
            && self.lookup == Lookup::Normal
            && let Some((Named::Var(number) | Named::Rec(number), _)) =
                self.names.find(false, &[&name])
        {
            return Tok::Var(VarRef { number, names: vec![name], quoted });
        }
        match UNRESERVED.binary_search(&&*name) {
            Ok(i) if !quoted => Tok::Kw(UNRESERVED[i]),
            _ => Tok::Word { name, quoted },
        }
    }

    fn several(&self, fields: &mut dyn Fields, mut names: Vec<String>) -> Tok {
        let found = if self.lookup == Lookup::Declare {
            None
        } else {
            self.names.find(false, &names.iter().map(String::as_str).collect::<Vec<_>>())
        };
        let number = match found {
            Some((Named::Var(number), _)) if names.len() == 2 => number,
            Some((Named::Rec(record), used)) if used < names.len() => {
                names.truncate(used + 1);
                fields.field(record, &names[used])
            }
            Some((Named::Rec(record), _)) => record,
            _ => return Tok::Words(names),
        };
        Tok::Var(VarRef { number, names, quoted: false })
    }

    /// Gives back the last token.
    pub fn push(&mut self, tok: Tok) {
        self.pushed.push((tok, self.span));
    }

    /// The next token before its names are looked for.
    pub fn peek_raw(&mut self, s: &Session) -> SqlResult<Tok> {
        let token = self.raw(s)?;
        self.pushed.push(token.clone());
        Ok(token.0)
    }

    /// The next two tokens before their names are looked for, and where the first one is.
    pub fn peek_raw2(&mut self, s: &Session) -> SqlResult<(Tok, Tok, usize)> {
        let first = self.raw(s)?;
        let second = self.raw(s)?;
        self.pushed.push(second.clone());
        self.pushed.push(first.clone());
        Ok((first.0, second.0, first.1.start))
    }

    /// The line of a byte of the text, from 1, which is from then on the latest one.
    pub fn line_of(&mut self, at: usize) -> u32 {
        let (known, line) = self.line;
        let bytes = self.core.text.as_bytes();
        let count = |a: usize, b: usize| bytes[a..b].iter().filter(|b| **b == b'\n').count();
        self.line =
            if at >= known { (at, line + count(known, at)) } else { (at, 1 + count(0, at)) };
        self.line.1 as u32
    }

    /// The last line asked for.
    pub fn latest_line(&self) -> u32 {
        self.line.1 as u32
    }

    /// The error of the last token.
    pub fn error(&self, message: &str) -> SqlError {
        let near = &self.core.text[self.span.start..self.span.end];
        error_at(self.core.text, near, self.span.start, message)
    }

    /// Gives an error its place in the text.
    pub fn at(&self, start: usize, error: SqlError) -> SqlError {
        positioned(self.core.text, start, error)
    }
}

#[cfg(test)]
mod tests;
