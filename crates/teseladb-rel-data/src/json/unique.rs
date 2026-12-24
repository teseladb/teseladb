//! Whether the keys of each object of a text are different.

use std::borrow::Cow;

use teseladb_rel_core::{HashSet, Session, SqlError, SqlResult, states};

use super::lexer::Lexer;
use super::parse::{Nothing, Visitor, parse};
use crate::support::{Fail, Read};

/// The keys seen in one object.
#[derive(Clone, Debug, Default)]
pub struct Keys(HashSet<Vec<u8>>);

impl Keys {
    /// Notes a key as it was written, and fails if it was there.
    pub fn add(&mut self, key: &[u8]) -> SqlResult<()> {
        if self.0.insert(key.to_vec()) {
            return Ok(());
        }
        let key = String::from_utf8_lossy(key);
        Err(duplicate(format!("duplicate JSON object key value: {key}")))
    }
}

fn duplicate(message: impl Into<String>) -> SqlError {
    SqlError::new(states::DUPLICATE_JSON_OBJECT_KEY_VALUE, message)
}

/// The error of a document with a key twice, without saying which.
pub fn duplicate_key() -> SqlError {
    duplicate("duplicate JSON object key value")
}

#[derive(Default)]
struct Finder {
    /// The keys of the objects that are open.
    open: Vec<HashSet<Vec<u8>>>,
    repeated: bool,
}

impl<'a> Visitor<'a> for Finder {
    fn object_start(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        if !self.repeated {
            self.open.push(HashSet::default());
        }
        Ok(())
    }

    fn object_end(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.open.pop();
        Ok(())
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        _: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        if let Some(keys) = self.open.last_mut().filter(|_| !self.repeated)
            && !keys.insert(name.into_owned())
        {
            self.repeated = true;
            self.open.clear();
        }
        Ok(())
    }
}

/// Checks a text, with its keys if asked. An error of the text is one of the data.
pub fn validate(s: &mut Session, text: &[u8], unique: bool) -> Read<()> {
    let mut lex = Lexer::new(text, unique);
    if !unique {
        return parse(s, &mut lex, &mut Nothing);
    }
    let mut finder = Finder::default();
    parse(s, &mut lex, &mut finder)?;
    if finder.repeated { Err(Fail::Soft(duplicate_key())) } else { Ok(()) }
}
