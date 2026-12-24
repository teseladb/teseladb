//! The files of the dictionaries. Translated from tsearch/ts_utils.c and tsearch/ts_locale.c of the reference (see NOTICE).
//!
//! They are in the folder `tsearch_data` of the server. Those that come with the reference are inside the binary, and are
//! used when the folder does not have them.

use std::rc::Rc;

use teseladb_names::rel::SYNONYM_SAMPLE;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFiles};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_types::collation::{Class, Locale, locale};

use crate::support::is_space;

macro_rules! built_in {
    ($($name:literal)*) => {
        &[$(($name, include_str!(concat!("../../../data/tsearch/", $name)))),*]
    };
}

static BUILT_IN: &[(&str, &str)] = built_in! {
    "danish.stop" "dutch.stop" "english.stop" "finnish.stop" "french.stop" "german.stop" "hungarian.stop" "italian.stop"
    "nepali.stop" "norwegian.stop" "portuguese.stop" "russian.stop" "spanish.stop" "swedish.stop" "turkish.stop"
    "hunspell_sample.affix" "hunspell_sample_long.affix" "hunspell_sample_long.dict" "hunspell_sample_num.affix"
    "hunspell_sample_num.dict" "ispell_sample.affix" "ispell_sample.dict" "thesaurus_sample.ths" "unaccent.rules"
};

/// How much of a file is read at once.
const PIECE: usize = 64 * 1024;

/// The text of a file that comes with the server.
fn built_in(name: &str) -> Option<&'static str> {
    if name == "synonym_sample.syn" {
        return Some(SYNONYM_SAMPLE);
    }
    BUILT_IN.iter().find(|(known, _)| *known == name).map(|(_, text)| *text)
}

fn read_all(s: &mut Session, path: &str) -> Result<Vec<u8>, FileError> {
    let open = s.slot::<ServerFiles>().0;
    let mut file = open(s, path, FileUse::Read)?;
    let mut bytes = Vec::new();
    let mut piece = vec![0; PIECE];
    let read = loop {
        match file.read(s, &mut piece) {
            Ok(0) => break Ok(()),
            Ok(n) => bytes.extend_from_slice(&piece[..n]),
            Err(e) => break Err(e),
        }
    };
    let closed = file.close(s);
    read.and(closed).map(|()| bytes)
}

/// A file open to read its lines.
pub struct ConfigFile {
    path: String,
    bytes: Vec<u8>,
}

impl ConfigFile {
    /// Opens a file by its base name, which comes from a user, and its extension. `what` says what it is in the error of a
    /// file that is not there.
    pub fn open(s: &mut Session, name: &str, extension: &str, what: &str) -> SqlResult<ConfigFile> {
        if !name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_')) {
            let message = format!("invalid text search configuration file name \"{name}\"");
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
        }
        let file = format!("{name}.{extension}");
        let path = format!("tsearch_data/{file}");
        match (read_all(s, &path), built_in(&file)) {
            (Ok(bytes), _) => Ok(ConfigFile { path, bytes }),
            (Err(_), Some(text)) => Ok(ConfigFile { path, bytes: text.into() }),
            (Err(e), None) => {
                let message = format!("could not open {what} file \"{path}\": {}", e.reason);
                Err(SqlError::new(states::CONFIG_FILE_ERROR, message))
            }
        }
    }

    /// Gives each line, with its end, to a function until it says there is enough. An error says which line it was in.
    pub fn lines(&self, mut each: impl FnMut(&str) -> SqlResult<bool>) -> SqlResult<()> {
        for (n, line) in self.bytes.split_inclusive(|b| *b == b'\n').enumerate() {
            let place = format!("line {} of configuration file \"{}\"", n + 1, self.path);
            let line = text(line).map_err(|e| e.within(place.as_str()))?;
            if !each(line).map_err(|e| e.within(format!("{place}: \"{line}\"")))? {
                break;
            }
        }
        Ok(())
    }
}

/// The bytes of a line as text, or the error with those that are not.
fn text(line: &[u8]) -> SqlResult<&str> {
    let bad = match std::str::from_utf8(line) {
        Ok(text) if !line.contains(&0) => return Ok(text),
        Ok(_) => line.iter().position(|b| *b == 0).unwrap_or(0),
        Err(e) => e.valid_up_to(),
    };
    let width = match line[bad] {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    };
    let shown: Vec<_> = line[bad..].iter().take(width).map(|b| format!("{b:#04x}")).collect();
    let message = format!("invalid byte sequence for encoding \"UTF8\": {}", shown.join(" "));
    Err(SqlError::new(states::CHARACTER_NOT_IN_REPERTOIRE, message))
}

/// The letters of the database.
pub fn letters(s: &mut Session) -> SqlResult<Rc<Locale>> {
    locale(s, DEFAULT_COLLATION_OID)
}

/// Whether a character is a letter.
pub fn is_letter(letters: &Locale, c: char) -> bool {
    letters.is(c.into(), Class::Alpha)
}

/// Whether a character is one of the spaces between the fields of a line.
pub fn space(c: char) -> bool {
    u8::try_from(c).is_ok_and(is_space)
}

/// The words that say nothing.
#[derive(Default)]
pub struct StopList(Vec<String>);

impl StopList {
    /// Reads a file with a word in each line.
    pub fn read(s: &mut Session, name: &str) -> SqlResult<StopList> {
        if name.is_empty() {
            return Ok(StopList::default());
        }
        let file = ConfigFile::open(s, name, "stop", "stop-word")?;
        let letters = letters(s)?;
        let mut words = Vec::new();
        file.lines(|line| {
            let word = line.split(space).next().unwrap_or_default();
            if !word.is_empty() {
                words.push(letters.lower(word));
            }
            Ok(true)
        })?;
        words.sort_unstable();
        Ok(StopList(words))
    }

    /// Whether it has a word.
    pub fn has(&self, word: &str) -> bool {
        self.0.binary_search_by(|w| w.as_str().cmp(word)).is_ok()
    }
}

/// The error of an option given twice.
pub fn repeated(name: &str) -> SqlError {
    let message = format!("multiple {name} parameters");
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// The error of an option that is not there.
pub fn missing(name: &str) -> SqlError {
    let message = format!("missing {name} parameter");
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// The error of an option that the dictionary does not have.
pub fn unknown(kind: &str, name: &str) -> SqlError {
    let message = format!("unrecognized {kind} parameter: \"{name}\"");
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// An error of what a file says.
pub fn broken(message: impl Into<String>) -> SqlError {
    SqlError::new(states::CONFIG_FILE_ERROR, message)
}
