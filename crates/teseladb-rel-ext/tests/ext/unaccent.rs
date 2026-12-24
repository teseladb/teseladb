//! `unaccent` against what the reference answers (`vectors/unaccent.sql`).

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_proc, pg_ts_dict};
use teseladb_rel_core::{Datum, FnCall, FnInfo, FnState, Oid, SqlError, SqlResult, states};
use teseladb_rel_data::fts::dict::{Dictionary, FILTER};
use teseladb_rel_data::fts::options::{DictOptions, deserialize};
use teseladb_rel_ext::unaccent::{EXTENSION, Rules, rule};

use crate::common::{Library, text};

const VECTORS: &str = include_str!("vectors/unaccent.tsv");
/// The dictionary `simple` of the server.
const SIMPLE: Oid = Oid(3765);
/// The schema `pg_catalog`, and one of its functions.
const SYSTEM: Oid = Oid(11);
const SOME_FUNCTION: Oid = Oid(870);

/// Makes the dictionary of some options.
fn make(library: &mut Library, options: &str) -> SqlResult<Rc<dyn Dictionary>> {
    let (_, init) = EXTENSION.functions.iter().find(|(name, _)| *name == "unaccent_init").unwrap();
    let context = Rc::new(DictOptions(deserialize(options).unwrap()));
    let mut state = FnState { context: Some(context), ..FnState::default() };
    let info = info(Oid::INVALID);
    let args = [Some(Datum::Bool(true))];
    let mut call = FnCall { args: &args, collation: Oid::INVALID, info: &info, state: &mut state };
    init(&mut library.kit.session, &mut call)?;
    Ok(*state.extra.unwrap().downcast::<Rc<dyn Dictionary>>().unwrap())
}

fn info(oid: Oid) -> FnInfo {
    FnInfo {
        oid,
        name: "unaccent".into(),
        source: "unaccent_dict".into(),
        language: Oid::INVALID,
        strict: true,
        returns_set: false,
        arg_types: Vec::new(),
        result_type: Oid::INVALID,
        variadic: false,
        function: None,
    }
}

#[test]
fn every_word_loses_its_accents_as_in_the_reference() {
    let mut library = Library::new(&EXTENSION);
    let dictionary = make(&mut library, "rules = 'unaccent'").unwrap();
    assert!(library.kit.notices.borrow().is_empty());
    assert_eq!(VECTORS.lines().count(), 16);
    for line in VECTORS.lines() {
        let [word, whole, lexeme] = line.split('\t').collect::<Vec<_>>()[..] else {
            panic!("{line}")
        };
        let lexemes = dictionary.lexize(&mut library.kit.session, word, None).unwrap();
        let Some(lexemes) = lexemes else {
            assert_eq!((whole, lexeme), (word, "-"));
            continue;
        };
        assert_eq!((lexemes.len(), lexemes[0].flags), (1, FILTER));
        assert_eq!((lexemes[0].text.as_str(), whole), (lexeme, lexeme));
    }
}

#[test]
fn the_options_are_only_the_name_of_the_file() {
    let library = &mut Library::new(&EXTENSION);
    for (options, message) in [
        ("rules = 'unaccent', rules = 'x'", "multiple Rules parameters"),
        ("foo = '1'", "unrecognized Unaccent parameter: \"foo\""),
        ("", "missing Rules parameter"),
        ("rules = '../x'", "invalid text search configuration file name \"../x\""),
    ] {
        let error = make(library, options).err().unwrap();
        assert_eq!(
            (error.message.as_str(), error.code),
            (message, states::INVALID_PARAMETER_VALUE)
        );
    }
    let error = make(library, "rules = 'nothing'").err().unwrap();
    assert_eq!(error.code, states::CONFIG_FILE_ERROR);
}

#[test]
fn a_line_is_a_text_and_what_goes_in_its_place() {
    let two = Err("invalid syntax: more than two strings in unaccent rule");
    let open = Err("invalid syntax: unfinished quoted string in unaccent rule");
    let gives = |source, target: &str| Ok(Some((source, target.to_owned())));
    for (line, expected) in [
        ("a A\n", gives("a", "A")),
        ("  b\t\"x y\"  \n", gives("b", "x y")),
        ("c\n", gives("c", "")),
        ("d \"q\"\"r\"\n", gives("d", "q\"r")),
        ("e \"open\n", open),
        ("f one two\n", two.clone()),
        ("g \"z\"w\n", two.clone()),
        ("h \"\"\n", gives("h", "")),
        ("\n", Ok(None)),
        ("\"i\" j\n", gives("\"i\"", "j")),
        ("k l\"m\n", gives("k", "l\"m")),
        ("n \"o\" p\n", two),
    ] {
        assert_eq!(rule(line), expected, "{line}");
    }
}

#[test]
fn the_longest_text_is_the_one_that_changes() {
    let mut rules = Rules::default();
    for (source, target) in [("a", "A"), ("aa", "long"), ("añ", "n"), ("c", "")] {
        assert!(rules.add(source, target));
    }
    assert!(!rules.add("a", "again") && !rules.add("", "x"));
    for (text, expected) in [
        ("aaa", Some("longA")),
        ("xay", Some("xAy")),
        ("xaña", Some("xnA")),
        ("c", Some("")),
        ("x", None),
    ] {
        assert_eq!(rules.apply(text).as_deref(), expected);
    }
}

#[test]
fn the_function_uses_the_dictionary_given_or_that_of_its_schema() {
    let library = &mut Library::new(&EXTENSION);
    let args = [Some(SIMPLE.into()), text("FOO bar")];
    let found = library.call("unaccent_dict", &args, &[]).unwrap().unwrap();
    assert_eq!(found.as_str().unwrap(), "foo bar");

    let (_, function) =
        EXTENSION.functions.iter().find(|(name, _)| *name == "unaccent_dict").unwrap();
    let call = |library: &mut Library| -> Result<Datum, SqlError> {
        let info = info(SOME_FUNCTION);
        let args = [text("FOO")];
        let mut state = FnState::default();
        let mut call =
            FnCall { args: &args, collation: Oid::INVALID, info: &info, state: &mut state };
        function(&mut library.kit.session, &mut call).map(Option::unwrap)
    };
    let error = call(library).unwrap_err();
    assert_eq!(error.message, "text search dictionary \"pg_catalog.unaccent\" does not exist");
    assert_eq!(error.code, states::UNDEFINED_OBJECT);

    let s = &mut library.kit.session;
    let relation = pg_ts_dict::TSDICTIONARY_RELATION_ID;
    let row = s.catalog().scan(s, relation, &[(pg_ts_dict::OID, SIMPLE.into())]).unwrap().remove(0);
    let row = row.with(pg_ts_dict::OID, Some(Oid(70001).into()));
    let row = row.with(pg_ts_dict::DICTNAME, text("unaccent"));
    s.catalog().insert(s, relation, row).unwrap();
    let function = &[(pg_proc::OID, SOME_FUNCTION.into())];
    let of = s.catalog().scan(s, pg_proc::PROCEDURE_RELATION_ID, function).unwrap().remove(0);
    assert_eq!(of.oid(pg_proc::PRONAMESPACE).unwrap(), SYSTEM);
    assert_eq!(call(library).unwrap().as_str().unwrap(), "foo");
}
