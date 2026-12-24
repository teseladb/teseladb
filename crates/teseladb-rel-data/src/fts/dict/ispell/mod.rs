//! The dictionary of words and affixes. Translated from tsearch/dict_ispell.c of the reference (see NOTICE).

mod affix_file;
mod build;
mod flags;
mod normalize;
mod regis;

use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::{Datum, FnCall, Session, SqlResult};

use super::files::{ConfigFile, StopList, letters, missing, repeated, unknown};
use super::{Dictionary, Lexeme, Lexized, SubState, give, options_of};
use build::Builder;
use flags::FlagMode;
use regis::Regis;

/// The word is only a part of others.
const COMPOUND_ONLY: u8 = 0x01;
const COMPOUND_BEGIN: u8 = 0x02;
const COMPOUND_MIDDLE: u8 = 0x04;
const COMPOUND_LAST: u8 = 0x08;
/// The word can be a part of others.
const COMPOUND_FLAG: u8 = COMPOUND_BEGIN | COMPOUND_MIDDLE | COMPOUND_LAST;
const COMPOUND_MASK: u8 = 0x0f;
const COMPOUND_PERMIT: u8 = 0x10;
const COMPOUND_FORBID: u8 = 0x20;
/// The affix goes with those of the other end of the word.
const CROSS_PRODUCT: u8 = 0x40;

/// There is no node.
const NONE: usize = usize::MAX;

/// What a word has to be for an affix.
#[derive(Debug)]
enum Mask {
    Any,
    Regis(Regis),
    Regex(String),
}

/// A rule: `add` at an end of a word takes the place of `strip`.
#[derive(Debug)]
struct Affix {
    flag: String,
    suffix: bool,
    flags: u8,
    mask: Mask,
    strip: String,
    add: String,
}

/// A byte of the words.
#[derive(Debug, Default)]
struct SpellData {
    byte: u8,
    /// A word ends here.
    word: bool,
    compound: u8,
    /// Its set of flags.
    affix: usize,
    node: usize,
}

/// A byte of the affixes, from the end of the word that they are at.
#[derive(Debug, Default)]
struct AffixData {
    byte: u8,
    affixes: Vec<usize>,
    node: usize,
}

/// The affixes of an end of the words.
#[derive(Debug)]
struct AffixTree {
    /// Those that add nothing.
    empty: AffixData,
    nodes: Vec<Vec<AffixData>>,
}

/// An affix a compound word is cut at.
#[derive(Debug)]
struct CompoundAffix {
    text: String,
    suffix: bool,
}

/// What the files say.
#[derive(Debug, Default)]
struct Ispell {
    affixes: Vec<Affix>,
    /// The sets of flags of the words.
    flag_sets: Vec<String>,
    flag_mode: FlagMode,
    uses_compounds: bool,
    compound_affixes: Vec<CompoundAffix>,
    words: Vec<Vec<SpellData>>,
    root: usize,
    suffixes: Option<AffixTree>,
    prefixes: Option<AffixTree>,
}

struct Dict {
    ispell: Ispell,
    stop: StopList,
}

pub fn init(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut builder = Builder::default();
    let (mut affixes, mut words, mut stop) = (false, false, None);
    for option in &options_of(call)?.0 {
        match option.name.as_str() {
            "dictfile" if words => return Err(repeated("DictFile")),
            "dictfile" => {
                let file = ConfigFile::open(s, &option.text(), "dict", "dictionary")?;
                builder.read_words(&*letters(s)?, &file)?;
                words = true;
            }
            "afffile" if affixes => return Err(repeated("AffFile")),
            "afffile" => {
                let file = ConfigFile::open(s, &option.text(), "affix", "affix")?;
                builder.read_affixes(s, &file)?;
                affixes = true;
            }
            "stopwords" if stop.is_some() => return Err(repeated("StopWords")),
            "stopwords" => stop = Some(StopList::read(s, &option.text())?),
            other => return Err(unknown("Ispell", other)),
        }
    }
    if !affixes {
        return Err(missing("AffFile"));
    }
    if !words {
        return Err(missing("DictFile"));
    }
    let ispell = builder.finish(s)?;
    Ok(give(call, Dict { ispell, stop: stop.unwrap_or_default() }))
}

impl Dictionary for Dict {
    fn lexize(&self, s: &mut Session, word: &str, _: Option<&mut SubState>) -> SqlResult<Lexized> {
        if word.is_empty() {
            return Ok(None);
        }
        let text = letters(s)?.lower(word);
        let lexemes = self.ispell.normalize(s, text.as_bytes())?;
        let kept = |l: Vec<Lexeme>| l.into_iter().filter(|l| !self.stop.has(&l.text)).collect();
        Ok((!lexemes.is_empty()).then(|| kept(lexemes)))
    }
}

/// Whether a text matches the expression of a mask.
fn matches(s: &mut Session, text: &[u8], pattern: &str) -> SqlResult<bool> {
    let args = [Some(text.to_vec().into()), Some(pattern.into())];
    let function = teseladb_rel_core::functions::F_TEXTREGEXEQ;
    s.call(function, DEFAULT_COLLATION_OID, &args)?.map_or(Ok(false), |b| b.as_bool())
}
