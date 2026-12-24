//! The dictionary that takes the endings of the words. Translated from backend/snowball/dict_snowball.c of the reference (see
//! NOTICE). The stemmers in `generated` are written by `scripts/gen-rel-snowball.py`.

mod generated;
mod word;

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::files::{StopList, letters, missing, repeated, unknown};
use super::{Dictionary, Lexeme, Lexized, SubState, give, lexize_function, options_of};
use word::{Stem, Word};

/// Longer words are not in any language, and some stemmers would call themselves too many times.
const LONGEST: usize = 1000;

/// The languages with a dictionary and a configuration in a new cluster, and whether they have stop words. `porter` and
/// `dutch_porter` have a stemmer only.
const LANGUAGES: [(&str, bool); 31] = [
    ("arabic", false),
    ("armenian", false),
    ("basque", false),
    ("catalan", false),
    ("danish", true),
    ("dutch", true),
    ("english", true),
    ("esperanto", false),
    ("estonian", false),
    ("finnish", true),
    ("french", true),
    ("german", true),
    ("greek", false),
    ("hindi", false),
    ("hungarian", true),
    ("indonesian", false),
    ("irish", false),
    ("italian", true),
    ("lithuanian", false),
    ("nepali", true),
    ("norwegian", true),
    ("polish", false),
    ("portuguese", true),
    ("romanian", false),
    ("russian", true),
    ("serbian", false),
    ("spanish", true),
    ("swedish", true),
    ("tamil", false),
    ("turkish", true),
    ("yiddish", false),
];

const FUNCTIONS: &str = "\
CREATE FUNCTION dsnowball_init(INTERNAL)
    RETURNS INTERNAL AS '$libdir/dict_snowball', 'dsnowball_init'
LANGUAGE C STRICT;

CREATE FUNCTION dsnowball_lexize(INTERNAL, INTERNAL, INTERNAL, INTERNAL)
    RETURNS INTERNAL AS '$libdir/dict_snowball', 'dsnowball_lexize'
LANGUAGE C STRICT;

CREATE TEXT SEARCH TEMPLATE snowball
	(INIT = dsnowball_init,
	LEXIZE = dsnowball_lexize);

COMMENT ON TEXT SEARCH TEMPLATE snowball IS 'snowball stemmer';

";

/// The statements that make the template, the dictionaries and the configurations of a new cluster, in `pg_catalog`.
pub fn setup_script() -> String {
    let mut script = String::from(FUNCTIONS);
    for (language, has_stop_words) in LANGUAGES {
        let stop = if has_stop_words { format!(", StopWords={language}") } else { String::new() };
        let ascii = if matches!(language, "hindi" | "russian") { "english" } else { language };
        script.push_str(&format!(
            "CREATE TEXT SEARCH DICTIONARY {language}_stem
	(TEMPLATE = snowball, Language = {language} {stop});

COMMENT ON TEXT SEARCH DICTIONARY {language}_stem IS 'snowball stemmer for {language} language';

CREATE TEXT SEARCH CONFIGURATION {language}
	(PARSER = default);

COMMENT ON TEXT SEARCH CONFIGURATION {language} IS 'configuration for {language} language';

ALTER TEXT SEARCH CONFIGURATION {language} ADD MAPPING
	FOR email, url, url_path, host, file, version,
	    sfloat, float, int, uint,
	    numword, hword_numpart, numhword
	WITH simple;

ALTER TEXT SEARCH CONFIGURATION {language} ADD MAPPING
    FOR asciiword, hword_asciipart, asciihword
	WITH {ascii}_stem;

ALTER TEXT SEARCH CONFIGURATION {language} ADD MAPPING
    FOR word, hword_part, hword
	WITH {language}_stem;

"
        ));
    }
    script
}

struct Snowball {
    stop: StopList,
    stem: fn(&mut Word) -> Stem,
}

fn stemmer(language: &str) -> SqlResult<fn(&mut Word) -> Stem> {
    let known = generated::STEMMERS.iter().find(|(name, _)| name.eq_ignore_ascii_case(language));
    known.map(|(_, stem)| *stem).ok_or_else(|| {
        let message = format!(
            "no Snowball stemmer available for language \"{language}\" and encoding \"UTF8\""
        );
        SqlError::new(states::UNDEFINED_OBJECT, message)
    })
}

fn init(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (mut stop, mut stem) = (None, None);
    for option in &options_of(call)?.0 {
        match option.name.as_str() {
            "stopwords" if stop.is_some() => return Err(repeated("StopWords")),
            "stopwords" => stop = Some(StopList::read(s, &option.text())?),
            "language" if stem.is_some() => return Err(repeated("Language")),
            "language" => stem = Some(stemmer(&option.text())?),
            other => return Err(unknown("Snowball", other)),
        }
    }
    let stem = stem.ok_or_else(|| missing("Language"))?;
    Ok(give(call, Snowball { stop: stop.unwrap_or_default(), stem }))
}

impl Dictionary for Snowball {
    fn lexize(&self, s: &mut Session, word: &str, _: Option<&mut SubState>) -> SqlResult<Lexized> {
        let text = letters(s)?.lower(word);
        if word.len() > LONGEST {
            return Ok(Some(vec![Lexeme::new(text)]));
        }
        if text.is_empty() || self.stop.has(&text) {
            return Ok(Some(Vec::new()));
        }
        let mut stemmed = Word::new(text.as_bytes());
        // A stemmer that asks for what the word does not have leaves it as it was then.
        let _: Stem = (self.stem)(&mut stemmed);
        let stemmed = stemmed.text();
        Ok(Some(vec![Lexeme::new(if stemmed.is_empty() { text } else { stemmed })]))
    }
}

/// The functions of this module, which are in a library.
pub fn register(table: &mut FnTable) {
    let functions = [("dsnowball_init", init as _), ("dsnowball_lexize", lexize_function as _)];
    table.add_library("dict_snowball", &functions);
}
