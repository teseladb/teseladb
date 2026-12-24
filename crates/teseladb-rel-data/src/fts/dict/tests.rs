use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles};
use teseladb_rel_core::{Oid, Session, functions as f, states};

use super::{dictionary, make};
use crate::fts::options::{DictOptions, deserialize};
use crate::testing::eval::check_cases;
use crate::testing::{Test, describe};

#[test]
fn the_dictionaries_give_what_the_reference_gives() {
    let test = &mut Test::with_search(include_str!("../cases/setup.sql"));
    check_cases(test, include_str!("../cases/lexize.txt"));
}

/// Each line is a dictionary, a word and its lexeme, which is empty for a stop word.
fn check_stems(text: &str) {
    let test = &mut Test::with_search(include_str!("../cases/setup.sql"));
    let mut wrong = Vec::new();
    let mut last = (String::new(), None);
    for line in text.lines() {
        let [name, word, stem] = line.split('\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
        if last.0 != name {
            let oid = test.val(t::REGDICTIONARYOID, name).unwrap().as_oid().unwrap();
            last = (name.to_owned(), Some(dictionary(test.s(), oid).unwrap()));
        }
        let given = last.1.as_ref().unwrap().lexize(test.s(), word, None).unwrap().unwrap();
        let given = given.first().map_or("", |l| &l.text);
        if given != stem {
            wrong.push(format!("{name} {word}: {stem} and not {given}"));
        }
    }
    let some = &wrong[..wrong.len().min(40)];
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), some.join("\n"));
}

#[test]
fn the_stemmers_give_what_the_reference_gives() {
    check_stems(include_str!("../cases/stems.tsv"));
}

/// What the function of a template says of some options.
fn refused(test: &mut Test, template: Oid, options: &str) -> String {
    let options = DictOptions(deserialize(options).unwrap());
    match make(test.s(), template, options) {
        Ok(_) => String::from("made"),
        Err(e) => {
            let context = e.fields.context.join(" / ");
            let context = if context.is_empty() { context } else { format!(" CONTEXT: {context}") };
            describe(e) + &context
        }
    }
}

#[test]
fn the_options_of_a_dictionary_are_checked() {
    let test = &mut Test::with_search("");
    let init = f::F_DISPELL_INIT;
    let files = |dict: &str, affix: &str| format!("dictfile='{dict}', afffile='{affix}'");
    for (options, wanted) in [
        (files("ispell_sample", "hunspell_sample_long"), "invalid affix alias \"GJUS\""),
        (files("ispell_sample", "hunspell_sample_num"), "invalid affix flag \"SZ\\\""),
        (
            files("hunspell_sample_num", "hunspell_sample_long"),
            "invalid affix alias \"302,301,202,303\"",
        ),
        ("\"DictFile\" = ispell_sample".into(), "unrecognized Ispell parameter: \"DictFile\""),
        ("dictfile = ispell_sample".into(), "missing AffFile parameter"),
        ("afffile = ispell_sample".into(), "missing DictFile parameter"),
        (
            files("ispell_sample", "a', afffile = 'b"),
            "could not open affix file \"tsearch_data/a.affix\": this server does not open files",
        ),
        (files("../x", "a"), "invalid text search configuration file name \"../x\""),
    ] {
        assert_eq!(refused(test, init, &options), wanted);
    }
    for (function, options, wanted) in [
        (
            f::F_DSYNONYM_INIT,
            "synonyms = synonym_sample, casesensitive = 2",
            "casesensitive requires a Boolean value",
        ),
        (f::F_DSYNONYM_INIT, "", "missing Synonyms parameter"),
        (f::F_DSIMPLE_INIT, "accept = on, accept = on", "multiple Accept parameters"),
        (
            f::F_DSIMPLE_INIT,
            "language = x",
            "unrecognized simple dictionary parameter: \"language\"",
        ),
        (f::F_THESAURUS_INIT, "dictfile = thesaurus_sample", "missing Dictionary parameter"),
        (
            f::F_THESAURUS_INIT,
            "dictfile = thesaurus_sample, dictionary = nada",
            "text search dictionary \"nada\" does not exist",
        ),
        (
            Oid(90_001),
            "language = klingon",
            "no Snowball stemmer available for language \"klingon\" and encoding \"UTF8\"",
        ),
        (Oid(90_001), "stopwords = english", "missing Language parameter"),
    ] {
        assert_eq!(refused(test, function, options), wanted);
    }
}

/// A file of the server for each name; the bytes are given two at a time.
struct Bytes(Vec<u8>);

impl ServerFile for Bytes {
    fn read(&mut self, _: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        let count = self.0.len().min(2);
        into[..count].copy_from_slice(&self.0[..count]);
        self.0.drain(..count);
        Ok(count)
    }

    fn write(&mut self, _: &mut Session, _: &[u8]) -> Result<(), FileError> {
        unreachable!()
    }

    fn close(self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        Ok(())
    }
}

fn open(_: &mut Session, path: &str, _: FileUse) -> Result<Box<dyn ServerFile>, FileError> {
    let text: &[u8] = match path {
        "tsearch_data/bad.stop" => b"one\ntwo \xc3(\n",
        "tsearch_data/words.dict" => b"sky/A\nfoot/BC\n",
        "tsearch_data/mixed.affix" => b"suffixes\nflag A:\n  . > S\nPFX A Y 1\n",
        "tsearch_data/wrong.affix" => b"suffixes\nflag A:\n  . > S-\n",
        "tsearch_data/few.affix" => b"SFX A Y 1\nAF 3\nAF AB\n",
        "tsearch_data/none.affix" => b"SFX A Y 1\nAF x\n",
        "tsearch_data/kind.affix" => b"FLAG wide\n",
        "tsearch_data/stop.ths" => b"# a\none the : two\n",
        "tsearch_data/colon.ths" => b" : two\n",
        "tsearch_data/empty.ths" => b"one :\n",
        "tsearch_data/star.ths" => b"one : * two\n",
        "tsearch_data/result.ths" => b"one : the\n",
        "tsearch_data/unknown.ths" => b"one : two\n",
        _ => {
            let reason = "No such file or directory".to_owned();
            return Err(FileError { code: states::UNDEFINED_FILE, reason });
        }
    };
    Ok(Box::new(Bytes(text.to_vec())))
}

#[test]
fn a_file_that_is_not_right_says_where() {
    let test = &mut Test::with_search(include_str!("../cases/setup.sql"));
    *test.s().slot::<ServerFiles>() = ServerFiles(open);
    let simple =
        |test: &mut Test, name| refused(test, f::F_DSIMPLE_INIT, &format!("stopwords = {name}"));
    let missing =
        "could not open stop-word file \"tsearch_data/nada.stop\": No such file or directory";
    assert_eq!(simple(test, "nada"), missing);
    assert_eq!(simple(test, "english"), "made");
    assert_eq!(
        simple(test, "bad"),
        "invalid byte sequence for encoding \"UTF8\": 0xc3 0x28 \
         CONTEXT: line 2 of configuration file \"tsearch_data/bad.stop\""
    );
    let line = |n, file, text| {
        format!(" CONTEXT: line {n} of configuration file \"tsearch_data/{file}\": \"{text}\n\"")
    };
    for (affix, wanted) in [
        (
            "mixed",
            "affix file contains both old-style and new-style commands".to_owned()
                + &line(4, "mixed.affix", "PFX A Y 1"),
        ),
        ("wrong", "syntax error".to_owned() + &line(3, "wrong.affix", "  . > S-")),
        ("few", "number of aliases is less than specified number 3".into()),
        (
            "none",
            "invalid number of flag vector aliases".to_owned() + &line(2, "none.affix", "AF x"),
        ),
        (
            "kind",
            "Ispell dictionary supports only \"default\", \"long\", and \"num\" flag values"
                .to_owned()
                + &line(1, "kind.affix", "FLAG wide"),
        ),
    ] {
        let options = format!("dictfile = words, afffile = {affix}");
        assert_eq!(refused(test, f::F_DISPELL_INIT, &options), wanted);
    }
    let hint = " HINT: Use \"?\" to represent a stop word within a sample phrase.";
    for (file, dictionary, wanted) in [
        (
            "stop",
            "english_stem",
            "thesaurus sample word \"the\" is a stop word (rule 1)".to_owned() + hint,
        ),
        ("colon", "simple", "unexpected delimiter".to_owned() + &line(1, "colon.ths", " : two")),
        ("empty", "simple", "unexpected end of line".to_owned() + &line(1, "empty.ths", "one :")),
        (
            "star",
            "simple",
            "unexpected end of line or lexeme".to_owned() + &line(1, "star.ths", "one : * two"),
        ),
        (
            "result",
            "english_stem",
            "thesaurus substitute word \"the\" is a stop word (rule 1)".into(),
        ),
        (
            "unknown",
            "ispell",
            "thesaurus sample word \"one\" isn't recognized by subdictionary (rule 1)".into(),
        ),
    ] {
        let options = format!("dictfile = {file}, dictionary = {dictionary}");
        assert_eq!(refused(test, f::F_THESAURUS_INIT, &options), wanted);
    }
}

#[test]
fn a_new_cluster_has_a_configuration_for_each_language() {
    let script = super::snowball::setup_script();
    assert_eq!(script.matches("CREATE TEXT SEARCH CONFIGURATION ").count(), 31);
    assert!(script.contains("(TEMPLATE = snowball, Language = english , StopWords=english);"));
    assert!(script.contains("FOR asciiword, hword_asciipart, asciihword\n\tWITH english_stem;"));
}
