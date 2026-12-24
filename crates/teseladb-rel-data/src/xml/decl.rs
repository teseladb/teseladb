//! The declaration a document can start with: its version, its encoding and whether it needs others.

use teseladb_rel_types::encoding::names;

use super::chars::{is_blank, is_in_name, is_in_old_name};
use super::parser::Parser;
use super::report::About;

/// What a declaration says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Declaration {
    /// How many bytes it has.
    pub length: usize,
    pub version: Option<String>,
    pub encoding: Option<String>,
    pub standalone: i32,
}

/// The version of SQL/XML when a document does not say it.
const VERSION: &str = "1.0";

/// Skips blanks and says whether there were any.
fn blanks(text: &mut &str) -> bool {
    let after = text.trim_start_matches([' ', '\t', '\r', '\n']);
    let any = after.len() < text.len();
    *text = after;
    any
}

fn take(text: &mut &str, word: &str) -> bool {
    match text.strip_prefix(word) {
        Some(after) => {
            *text = after;
            true
        }
        None => false,
    }
}

/// `= "value"`
fn value(text: &mut &str) -> Option<String> {
    blanks(text);
    if !take(text, "=") {
        return None;
    }
    blanks(text);
    let quote = text.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let (value, after) = text[1..].split_once(quote)?;
    *text = after;
    Some(value.to_owned())
}

/// Reads the declaration of a value, or says what is wrong with it.
pub(super) fn parse(text: &str) -> Result<Declaration, &'static str> {
    let mut found = Declaration { length: 0, version: None, encoding: None, standalone: -1 };
    fill(text, &mut found).map(|()| found)
}

/// What the declaration of a value says. All of a value with a wrong one is declaration, and it says what comes before the
/// error.
pub(super) fn parts(text: &str) -> Declaration {
    let mut found =
        Declaration { length: text.len(), version: None, encoding: None, standalone: -1 };
    // The error is of who has to say it: the values that were read have none.
    let is_right = fill(text, &mut found).is_ok();
    if !is_right {
        found.length = text.len();
    }
    found
}

fn fill(text: &str, found: &mut Declaration) -> Result<(), &'static str> {
    const NO_BLANK: &str = "Space required.";
    found.length = 0;
    let Some(mut rest) = text.strip_prefix("<?xml") else { return Ok(()) };
    // `<?xml-stylesheet` is an instruction.
    if rest.chars().next().is_some_and(is_in_old_name) {
        return Ok(());
    }
    if !blanks(&mut rest) {
        return Err(NO_BLANK);
    }
    const NO_VERSION: &str = "Malformed declaration: missing version.";
    if !take(&mut rest, "version") {
        return Err(NO_VERSION);
    }
    found.version = Some(value(&mut rest).ok_or(NO_VERSION)?);
    let mut after = rest;
    let has_blank = blanks(&mut after);
    if take(&mut after, "encoding") {
        if !has_blank {
            return Err(NO_BLANK);
        }
        found.encoding = Some(value(&mut after).ok_or("Missing encoding in text declaration.")?);
        rest = after;
    }
    let mut after = rest;
    let has_blank = blanks(&mut after);
    if take(&mut after, "standalone") {
        if !has_blank {
            return Err(NO_BLANK);
        }
        blanks(&mut after);
        let has_sign = take(&mut after, "=");
        blanks(&mut after);
        found.standalone = if has_sign && (take(&mut after, "'yes'") || take(&mut after, "\"yes\""))
        {
            1
        } else if has_sign && (take(&mut after, "'no'") || take(&mut after, "\"no\"")) {
            0
        } else {
            return Err("standalone accepts only 'yes' or 'no'.");
        };
        rest = after;
    }
    blanks(&mut rest);
    if !take(&mut rest, "?>") {
        return Err("Parsing XML declaration: '?>' expected.");
    }
    found.length = text.len() - rest.len();
    if !text[..found.length].is_ascii() {
        return Err("Invalid character value.");
    }
    Ok(())
}

/// The declaration of a value, if it says something that is not what everybody expects. The text is always in the
/// encoding of the database.
pub(super) fn print(version: Option<&str>, encoding: Option<i32>, standalone: i32) -> String {
    let encoding = encoding.filter(|e| *e != names::UTF8 && *e != names::SQL_ASCII);
    if version.is_none_or(|v| v == VERSION) && encoding.is_none() && standalone == -1 {
        return String::new();
    }
    let mut out = format!("<?xml version=\"{}\"", version.unwrap_or(VERSION));
    if let Some(encoding) = encoding.and_then(names::name) {
        out.push_str(&format!(" encoding=\"{encoding}\""));
    }
    match standalone {
        1 => out.push_str(" standalone=\"yes\""),
        0 => out.push_str(" standalone=\"no\""),
        _ => {}
    }
    out.push_str("?>");
    out
}

impl Parser<'_> {
    /// The declaration as the analysis of a document reads it.
    pub fn declaration(&mut self) {
        self.input.skip("<?xml".len());
        self.input.blanks();
        self.version();
        if !is_blank(self.input.byte()) {
            if self.input.take("?>") {
                return;
            }
            self.error("Blank needed here");
        }
        self.input.blanks();
        if self.input.take("encoding") {
            self.encoding();
            if self.halted {
                return;
            }
            if self.document.encoding.is_some() && !is_blank(self.input.byte()) {
                if self.input.take("?>") {
                    return;
                }
                self.error("Blank needed here");
            }
        }
        self.input.blanks();
        if self.input.take("standalone") {
            self.standalone();
        }
        self.input.blanks();
        if self.input.take("?>") {
            return;
        }
        self.error("parsing XML declaration: '?>' expected");
        self.input.take_while(|c| c != '>');
        self.input.skip(1);
    }

    /// The `=` and the quote after it.
    fn start_of_value(&mut self) -> Option<char> {
        self.input.blanks();
        if !self.input.take("=") {
            self.error("expected '='");
            return None;
        }
        self.input.blanks();
        let quote = self.input.char().filter(|c| matches!(c, '\'' | '"'));
        match quote {
            Some(_) => self.input.skip(1),
            None => self.error("String not started expecting ' or \""),
        }
        quote
    }

    fn end_of_value(&mut self, quote: char) -> bool {
        let is_closed = self.input.char() == Some(quote);
        if is_closed {
            self.input.skip(1);
        } else {
            self.error("String not closed expecting \" or '");
        }
        is_closed
    }

    fn version(&mut self) {
        let mut version = None;
        if self.input.take("version")
            && let Some(quote) = self.start_of_value()
        {
            let mut rest = self.input.rest().bytes();
            if rest.next().is_some_and(|b| b.is_ascii_digit()) && rest.next() == Some(b'.') {
                let mut found = self.input.rest()[..2].to_owned();
                self.input.skip(2);
                found.push_str(&self.input.take_while(|c| c.is_ascii_digit()));
                version = Some(found);
            }
            self.end_of_value(quote);
        }
        match &version {
            None => self.error("Malformed declaration expecting version"),
            Some(version) if version != VERSION => {
                let message = format!("Unsupported version '{version}'");
                if version.starts_with("1.") {
                    self.warn(About::Form, &message);
                } else {
                    self.error(&message);
                }
            }
            Some(_) => {}
        }
        self.document.version = version;
    }

    fn encoding(&mut self) {
        let Some(quote) = self.start_of_value() else { return };
        let name = if self.input.char().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.input.take_while(|c| c.is_ascii() && is_in_name(c) && c != ':')
        } else {
            self.error("Invalid XML encoding name");
            String::new()
        };
        if !self.end_of_value(quote) || name.is_empty() {
            return;
        }
        let plain = name.to_ascii_uppercase();
        if matches!(plain.as_str(), "UTF-8" | "UTF8" | "UTF-16" | "UTF16") {
            self.document.encoding = Some(name);
        } else if is_known(&plain) {
            // The text already came in UTF-8, whatever it says.
            self.document.encoding = Some("UTF-8".to_owned());
        } else {
            self.error(&format!("Unsupported encoding {name}"));
            self.halt();
        }
    }

    fn standalone(&mut self) {
        let Some(quote) = self.start_of_value() else { return };
        if self.input.take("no") {
            self.document.standalone = 0;
        } else if self.input.take("yes") {
            self.document.standalone = 1;
        } else {
            self.error("standalone accepts only 'yes' or 'no'");
        }
        self.end_of_value(quote);
    }
}

/// Whether an encoding exists, by any of the names it is known by.
fn is_known(name: &str) -> bool {
    const OTHERS: [&str; 12] = [
        "ASCII",
        "US-ASCII",
        "HTML",
        "UTF-16LE",
        "UTF-16BE",
        "UCS-2",
        "UCS-4",
        "UTF-32",
        "UTF-7",
        "ISO-10646-UCS-2",
        "ISO-10646-UCS-4",
        "MACINTOSH",
    ];
    OTHERS.contains(&name) || names::by_name(name).is_some()
}
