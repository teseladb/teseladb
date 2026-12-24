//! Where the functions in course are, for the context of their errors and notices. In the place of the callbacks of the
//! reference, a call adds its line to an error on its way out; this stack has the lines of the calls that go on.

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError};
use teseladb_rel_nodes::hooks::{RawParseMode, in_statement};

/// Where a function of the procedural language is.
#[derive(Debug, Default)]
pub struct Frame {
    /// The name of the function with its arguments.
    pub signature: String,
    /// The line of the statement, 0 for one the text does not have.
    pub line: Cell<u32>,
    /// What the statement is called; `None` outside any.
    pub statement: Cell<Option<&'static str>>,
    /// What the function does when it is not a statement.
    pub doing: Cell<Option<&'static str>>,
    /// The line of the variable that gets its first value.
    pub variable: Cell<Option<u32>>,
}

impl Frame {
    /// Its line of the context.
    pub fn context(&self) -> String {
        let line = self.variable.get().unwrap_or(self.line.get());
        let name = &self.signature;
        match (self.doing.get(), self.statement.get()) {
            (Some(doing), _) if line > 0 => {
                format!("PL/pgSQL function {name} line {line} {doing}")
            }
            (Some(doing), _) => format!("PL/pgSQL function {name} {doing}"),
            (None, Some(at)) if line > 0 => {
                format!("PL/pgSQL function {name} line {line} at {at}")
            }
            _ => format!("PL/pgSQL function {name}"),
        }
    }
}

/// A call in course.
#[derive(Clone, Debug)]
pub enum Entry {
    /// A function of the procedural language.
    Frame(Rc<Frame>),
    /// Something else, with its line.
    Line(Rc<str>),
}

/// The calls in course, in a slot of the session, the last one at the end.
#[derive(Debug, Default)]
pub struct ContextStack(pub Vec<Entry>);

/// The lines of the calls in course, the innermost first.
pub fn lines(s: &mut Session) -> Vec<String> {
    let entries = s.slot::<ContextStack>().0.iter().rev();
    entries
        .map(|entry| match entry {
            Entry::Frame(frame) => frame.context(),
            Entry::Line(line) => line.to_string(),
        })
        .collect()
}

/// Sends a notice with its context.
pub fn notice(s: &mut Session, mut notice: SqlError) {
    notice.fields.context.extend(lines(s));
    s.notice(notice);
}

/// Runs something as a part of a call.
pub fn within<T>(s: &mut Session, entry: Entry, run: impl FnOnce(&mut Session) -> T) -> T {
    s.slot::<ContextStack>().0.push(entry);
    let result = run(s);
    s.slot::<ContextStack>().0.pop();
    result
}

/// The line of a statement of SQL.
pub fn statement(text: &str, mode: RawParseMode) -> Entry {
    let line = in_statement(SqlError::internal(""), text, mode).fields.context.pop();
    Entry::Line(Rc::from(line.unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_says_where_it_is() {
        let frame = Frame { signature: "f()".to_owned(), ..Frame::default() };
        assert_eq!(frame.context(), "PL/pgSQL function f()");
        frame.line.set(3);
        frame.statement.set(Some("RAISE"));
        assert_eq!(frame.context(), "PL/pgSQL function f() line 3 at RAISE");
        frame.variable.set(Some(2));
        frame.doing.set(Some("during statement block local variable initialization"));
        let doing = "during statement block local variable initialization";
        assert_eq!(frame.context(), format!("PL/pgSQL function f() line 2 {doing}"));
        frame.variable.set(Some(0));
        assert_eq!(frame.context(), format!("PL/pgSQL function f() {doing}"));
    }
}
