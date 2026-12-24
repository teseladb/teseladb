//! Makes vectors and queries from texts. Translated from tsearch/to_tsany.c of the reference (see NOTICE).

use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::config::{Parsed, current, parse_text};
use super::query::execute::matches;
use super::query::parse::{Parser, Style, parse};
use super::query::{Op, value_or_empty};
use super::vector::{MAX_PLACE, MAX_PLACES, MAX_WORD, Place, Writer};
use crate::json::values::{Kinds, of_json, of_jsonb};
use crate::support::{Fail, Read};

/// The vector of some lexemes.
pub fn make_vector(mut parsed: Parsed) -> SqlResult<Datum> {
    parsed.words.sort_by(|a, b| a.text.cmp(&b.text).then(a.at.cmp(&b.at)));
    let mut out = Writer::default();
    for same in parsed.words.chunk_by(|a, b| a.text == b.text) {
        let word = same[0].text.as_bytes();
        if word.is_empty() || word.len() > MAX_WORD {
            let len = word.len();
            let message =
                format!("lexeme is too long for tsvector ({len} bytes, max {MAX_WORD} bytes)");
            return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
        }
        let mut places: Vec<Place> = Vec::with_capacity(same.len());
        for word in same {
            let last = places.last().map(|p| p.at());
            if places.len() >= MAX_PLACES - 1 || last == Some(MAX_PLACE - 1) {
                break;
            }
            if last != Some(word.at) {
                places.push(Place::new(word.at, 0));
            }
        }
        out.push(word, Some(places));
    }
    out.finish()
}

fn vector_of(s: &mut Session, config: Oid, text: &str) -> SqlResult<Datum> {
    let mut parsed = Parsed::default();
    parse_text(s, config, &mut parsed, text)?;
    make_vector(parsed)
}

fn utf8(bytes: &[u8]) -> SqlResult<&str> {
    let invalid = |_| {
        let message = "invalid byte sequence for encoding \"UTF8\"";
        SqlError::new(states::CHARACTER_NOT_IN_REPERTOIRE, message)
    };
    std::str::from_utf8(bytes).map_err(invalid)
}

fn vector_of_json(
    s: &mut Session,
    config: Oid,
    value: &Datum,
    kinds: Kinds,
    binary: bool,
) -> SqlResult<Datum> {
    let mut parsed = Parsed::default();
    let mut add = |s: &mut Session, text: &[u8]| {
        let before = parsed.words.len();
        parse_text(s, config, &mut parsed, utf8(text)?)?;
        if parsed.words.len() > before {
            // A phrase does not go from one value to the next.
            parsed.at += 1;
        }
        Ok(())
    };
    if binary {
        of_jsonb(s, value, kinds, &mut add)?;
    } else {
        of_json(s, value.as_bytes()?, kinds, &mut add)?;
    }
    make_vector(parsed)
}

/// The configuration of a call, and the place of the argument that follows it. `given` says that it is the first argument.
fn config_of(s: &mut Session, call: &FnCall<'_>, given: bool) -> SqlResult<(Oid, usize)> {
    if given { Ok((call.arg_oid(0)?, 1)) } else { Ok((current(s)?, 0)) }
}

fn to_vector(s: &mut Session, call: &FnCall<'_>, given: bool) -> SqlResult<Option<Datum>> {
    let (config, n) = config_of(s, call, given)?;
    vector_of(s, config, call.arg_str(n)?).map(Some)
}

/// `strings` is only the strings of the document; otherwise an argument says what of it.
fn json_to_vector(
    s: &mut Session,
    call: &FnCall<'_>,
    (given, strings, binary): (bool, bool, bool),
) -> SqlResult<Option<Datum>> {
    let n = usize::from(given);
    let kinds = if strings { Kinds::STRINGS } else { Kinds::parse(call.arg(n + 1)?)? };
    let (config, n) = config_of(s, call, given)?;
    vector_of_json(s, config, call.arg(n)?, kinds, binary).map(Some)
}

/// Adds what a word of a query means: the lexemes of a variant go with `&`, the variants with `|` and the words with `between`.
fn add_meaning(
    s: &mut Session,
    parser: &mut Parser<'_>,
    config: Oid,
    between: Op,
    word: &[u8],
    (weights, prefix): (u8, bool),
) -> Read<()> {
    let mut parsed = Parsed::default();
    parse_text(s, config, &mut parsed, utf8(word)?)?;
    if parsed.words.is_empty() {
        parser.add_stop();
        return Ok(());
    }
    let (mut at, mut places) = (0, 0);
    for here in parsed.words.chunk_by(|a, b| a.at == b.at) {
        // The stop words that went away leave their places.
        while at > 0 && at + 1 < here[0].at {
            parser.add_stop();
            if places > 0 {
                parser.add_operator(between, 1);
            }
            places += 1;
            at += 1;
        }
        at = here[0].at;
        for (n, variant) in here.chunk_by(|a, b| a.variant == b.variant).enumerate() {
            for (n, word) in variant.iter().enumerate() {
                parser.add_word(word.text.as_bytes(), weights, word.prefix || prefix)?;
                if n > 0 {
                    parser.add_operator(Op::And, 0);
                }
            }
            if n > 0 {
                parser.add_operator(Op::Or, 0);
            }
        }
        if places > 0 {
            parser.add_operator(between, 1);
        }
        places += 1;
    }
    Ok(())
}

fn query_of(
    s: &mut Session,
    config: Oid,
    text: &str,
    style: Style,
    between: Op,
) -> SqlResult<Datum> {
    let tree = parse(s, text, style, true, &mut |s, parser, word, weights, prefix| {
        add_meaning(s, parser, config, between, word, (weights, prefix))
    });
    match tree {
        Ok(tree) => value_or_empty(tree.as_ref()),
        Err(Fail::Soft(e) | Fail::Hard(e)) => Err(e),
    }
}

fn to_query(
    s: &mut Session,
    call: &FnCall<'_>,
    given: bool,
    (style, between): (Style, Op),
) -> SqlResult<Option<Datum>> {
    let (config, n) = config_of(s, call, given)?;
    query_of(s, config, call.arg_str(n)?, style, between).map(Some)
}

fn match_tt(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let config = current(s)?;
    let vector = vector_of(s, config, call.arg_str(0)?)?;
    let query = query_of(s, config, call.arg_str(1)?, Style::Plain, Op::And)?;
    Ok(Some(matches(s, &vector, &query)?.into()))
}

fn match_tq(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let config = current(s)?;
    let vector = vector_of(s, config, call.arg_str(0)?)?;
    Ok(Some(matches(s, &vector, call.arg(1)?)?.into()))
}

const QUERY: (Style, Op) = (Style::Operators, Op::Phrase);
const PLAIN: (Style, Op) = (Style::Plain, Op::And);
const PHRASE: (Style, Op) = (Style::Plain, Op::Phrase);
const WEB: (Style, Op) = (Style::Web, Op::Phrase);

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("get_current_ts_config", |s, _| Ok(Some(current(s)?.into()))),
        ("to_tsvector", |s, c| to_vector(s, c, false)),
        ("to_tsvector_byid", |s, c| to_vector(s, c, true)),
        ("jsonb_string_to_tsvector", |s, c| json_to_vector(s, c, (false, true, true))),
        ("jsonb_string_to_tsvector_byid", |s, c| json_to_vector(s, c, (true, true, true))),
        ("jsonb_to_tsvector", |s, c| json_to_vector(s, c, (false, false, true))),
        ("jsonb_to_tsvector_byid", |s, c| json_to_vector(s, c, (true, false, true))),
        ("json_string_to_tsvector", |s, c| json_to_vector(s, c, (false, true, false))),
        ("json_string_to_tsvector_byid", |s, c| json_to_vector(s, c, (true, true, false))),
        ("json_to_tsvector", |s, c| json_to_vector(s, c, (false, false, false))),
        ("json_to_tsvector_byid", |s, c| json_to_vector(s, c, (true, false, false))),
        ("to_tsquery", |s, c| to_query(s, c, false, QUERY)),
        ("to_tsquery_byid", |s, c| to_query(s, c, true, QUERY)),
        ("plainto_tsquery", |s, c| to_query(s, c, false, PLAIN)),
        ("plainto_tsquery_byid", |s, c| to_query(s, c, true, PLAIN)),
        ("phraseto_tsquery", |s, c| to_query(s, c, false, PHRASE)),
        ("phraseto_tsquery_byid", |s, c| to_query(s, c, true, PHRASE)),
        ("websearch_to_tsquery", |s, c| to_query(s, c, false, WEB)),
        ("websearch_to_tsquery_byid", |s, c| to_query(s, c, true, WEB)),
        ("ts_match_tt", match_tt),
        ("ts_match_tq", match_tq),
    ]);
}
