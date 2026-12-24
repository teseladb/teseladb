//! Broken inputs of the types of this crate, as text and in binary: an error, never a panic, and what is read is read again
//! from its own text (030, 027 FR-020).

#[path = "../src/testing/scalars.rs"]
mod scalars;

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::server_file::{FileError, FileUse, ServerFile, ServerFiles};
use teseladb_rel_core::{FnTable, Oid, Session, functions as f};
use teseladb_rel_data::fts::config::tokens;
use teseladb_rel_data::fts::dict::make;
use teseladb_rel_data::fts::options::{DictOptions, deserialize};
use teseladb_rel_data::support::Io;
use teseladb_rel_data::support::call::IoKind;
use teseladb_rel_testkit::{Kit, fuzz};

/// About how many inputs each type is given.
const ROUNDS: u64 = 2_000;

fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    scalars::register(&mut table);
    teseladb_rel_data::register(&mut table);
    Kit::with_table(table)
}

fn text(type_oid: Oid, corpus: &[&str]) {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut input = Io::new(s, type_oid, IoKind::Input).unwrap();
    let mut output = Io::new(s, type_oid, IoKind::Output).unwrap();
    for good in corpus {
        assert!(input.read(s, Some(good.as_bytes()), -1).is_ok(), "{good}");
    }
    fuzz::run(corpus, ROUNDS, |bytes| {
        // The server has checked the encoding, and a text of the protocol ends at its first zero.
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        let text = text.split('\0').next().unwrap_or("");
        let Ok(Some(value)) = input.read(s, Some(text.as_bytes()), -1) else { return };
        let written = output.write(s, &value).unwrap();
        if type_oid == t::XMLOID {
            // Without its declaration, the line that was after it is of the content.
            assert!(input.read(s, Some(&written), -1).is_ok(), "{text}");
            return;
        }
        let again = input.read(s, Some(&written), -1);
        if type_oid == t::JSONPATHOID {
            // A negation before an accessor is written without its parentheses, here and in the reference.
            return;
        }
        let Ok(Some(again)) = again else { panic!("{text}: {}", written.escape_ascii()) };
        assert_eq!(output.write(s, &again).unwrap(), written, "{text}");
    });
}

fn binary(type_oid: Oid, corpus: &[&str]) {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut input = Io::new(s, type_oid, IoKind::Input).unwrap();
    let mut send = Io::new(s, type_oid, IoKind::Send).unwrap();
    let mut receive = Io::new(s, type_oid, IoKind::Receive).unwrap();
    let mut good = Vec::new();
    for text in corpus {
        let value = input.read(s, Some(text.as_bytes()), -1).unwrap().unwrap();
        good.push(send.write(s, &value).unwrap());
    }
    fuzz::run(&[], ROUNDS, |noise| {
        let _ = receive.read(s, Some(noise), -1);
        // The noise says which good message to break and where.
        let [which, at, bits, cut, ..] = noise else { return };
        let mut bytes = good[*which as usize % good.len()].to_vec();
        if bytes.is_empty() {
            return;
        }
        let at = *at as usize % bytes.len();
        bytes[at] ^= bits;
        let end = if cut % 4 == 0 { at } else { bytes.len() };
        if let Ok(Some(value)) = receive.read(s, Some(&bytes[..end]), -1) {
            send.write(s, &value).unwrap();
        }
    });
}

const INTEGERS: &[&str] =
    &["{}", "{1,NULL,3}", "[-5:-3]={9,8,7}", "{{1,2},{3,4}}", "[2][1:2]={{1,2},{3,4}}"];
const TEXTS: &[&str] =
    &["{a,\"b c\",\"\"}", "{\\\"x, \"NULL\" ,null}", "{{\"{\",\"}\"},{\",\",\"\\\\\"}}"];

#[test]
fn arrays() {
    text(t::INT4ARRAYOID, INTEGERS);
    text(t::TEXTARRAYOID, TEXTS);
    binary(t::INT4ARRAYOID, INTEGERS);
}

const XML: &[&str] = &[
    "<?xml version=\"1.0\" standalone='yes'?>\n<a xmlns:p=\"urn:p\" p:b=\"1&lt;&#xe9;\"><p:c/>x<![CDATA[<]]></a>",
    "a<b>c</b> &amp; <?p i?><!-- c -->",
    "<!DOCTYPE a [<!ELEMENT a (#PCDATA|b)*><!ATTLIST a i ID #IMPLIED z CDATA 'q'><!ENTITY e \"x<b/>y\"><!ENTITY % p '<!ENTITY f \"&#38;e;\">'>%p;]><a i='k'>&e;&f;</a>",
    "<!DOCTYPE a PUBLIC \"p\" \"s\" [<!NOTATION n SYSTEM 'u'><!ENTITY g SYSTEM 'v' NDATA n>]><a xml:space='preserve'> <b xml:id='c'/> </a>",
];

/// The paths, which have all that a path can have and do not write the names of functions as they come.
const XPATHS: &[&str] = &[
    "/a//b[@c='d' and position() < last()]/text() | id('k')/..",
    "count(//*) * -1.5 div 2 + string-length(concat('x', \"y\", name(/*)))",
    "ancestor-or-self::p:a/following-sibling::node()[2][self::comment()]",
    "translate(normalize-space(.), 'abc', substring('xyz', 0 div 0)) != //@*",
];

#[test]
fn xml() {
    text(t::XMLOID, XML);
    binary(t::XMLOID, &XML[1..]);
    let mut kit = kit();
    let s = &mut kit.session;
    let mut input = Io::new(s, t::XMLOID, IoKind::Input).unwrap();
    let mut prefixes = Io::new(s, t::TEXTARRAYOID, IoKind::Input).unwrap();
    let prefixes = prefixes.read(s, Some(b"{{p,urn:p}}"), -1).unwrap();
    let documents: Vec<_> =
        XML.iter().map(|text| input.read(s, Some(text.as_bytes()), -1).unwrap()).collect();
    fuzz::run(XPATHS, ROUNDS, |bytes| {
        let path = String::from_utf8_lossy(bytes).replace('\0', "");
        for document in &documents {
            let args = [Some(path.as_str().into()), document.clone(), prefixes.clone()];
            // A wrong path is an error.
            let _ = s.call(f::F_XPATH_TEXT_XML__TEXT, Oid::INVALID, &args);
        }
    });
    fuzz::run(XML, ROUNDS, |bytes| {
        let text = String::from_utf8_lossy(bytes).replace('\0', "");
        for path in XPATHS {
            let args = [Some((*path).into()), Some(text.as_str().into()), prefixes.clone()];
            let _ = s.call(f::F_XPATH_TEXT_XML__TEXT, Oid::INVALID, &args);
        }
    });
}

const RANGES: &[&str] = &["empty", "[1,5)", "( 3 ,\"7\"]", "(,)", "[,-2147483648]"];
const MULTIRANGES: &[&str] = &["{}", "{[1,5), (7,9]}", "{empty,(,3),[\"8\",)}"];

#[test]
fn ranges() {
    text(t::INT4RANGEOID, RANGES);
    text(t::NUMRANGEOID, &["[1.5,2)", "(-3,\\2.0]"]);
    binary(t::INT4RANGEOID, RANGES);
    text(t::INT4MULTIRANGEOID, MULTIRANGES);
    binary(t::INT4MULTIRANGEOID, MULTIRANGES);
}

const DOCUMENTS: &[&str] = &[
    "null",
    "[1, -2.50e3, \"a\\u00e9\\ud83d\\ude00\\n\", true]",
    "{\"b\": {\"a\": [{}, []]}, \"a\": false, \"b\": 0}",
    " [[1, [2, \"\\\\\"]], {\"\": null}] ",
];

#[test]
fn documents() {
    text(t::JSONOID, DOCUMENTS);
    text(t::JSONBOID, DOCUMENTS);
    binary(t::JSONOID, DOCUMENTS);
    binary(t::JSONBOID, DOCUMENTS);
}

const DEEP_STACK: usize = 1 << 28;
const PATHS: &[&str] = &[
    "strict $.a.b[0, 1 to last].*",
    "$.** {1 to 3} ? (@.x == -1.5e2 && exists(@ ? ($v starts with \"\\u0061\"))).type()",
    "($ + 1).keyvalue() /* c */",
    "(!(($.a > 1) is unknown || $.size() <> 0x1F)).decimal(5, -2).split_part(\",\", 2)",
];

#[test]
fn paths() {
    // The session of the tests does not measure the stack, and the runs of openers go deep.
    let deep = std::thread::Builder::new().stack_size(DEEP_STACK).spawn(|| {
        text(t::JSONPATHOID, PATHS);
        binary(t::JSONPATHOID, PATHS);
    });
    deep.unwrap().join().unwrap();
}

/// The file every name opens.
#[derive(Default)]
struct Noise(Vec<u8>);

struct Whole(Option<Vec<u8>>);

impl ServerFile for Whole {
    fn read(&mut self, _: &mut Session, into: &mut [u8]) -> Result<usize, FileError> {
        let bytes = self.0.take().unwrap_or_default();
        into[..bytes.len()].copy_from_slice(&bytes);
        Ok(bytes.len())
    }

    fn write(&mut self, _: &mut Session, _: &[u8]) -> Result<(), FileError> {
        unreachable!()
    }

    fn close(self: Box<Self>, _: &mut Session) -> Result<(), FileError> {
        Ok(())
    }
}

fn open(s: &mut Session, _: &str, _: FileUse) -> Result<Box<dyn ServerFile>, FileError> {
    Ok(Box::new(Whole(Some(s.slot::<Noise>().0.clone()))))
}

#[test]
fn broken_files_of_dictionaries() {
    let mut kit = kit();
    let s = &mut kit.session;
    *s.slot::<ServerFiles>() = ServerFiles(open);
    let corpus = [
        "compoundwords controlled z\nprefixes\nflag *B:\n . > RE\nsuffixes\nflag ~\\:\n [^aeiou]y > -Y,IES # x\n",
        "FLAG long\nAF 2\nAF cZsS\nAF sA\nCOMPOUNDFLAG cZ\nSFX sA Y 1\nSFX sA Y IES/2 [^AEIOU]Y\n",
        "FLAG num\nCOMPOUNDBEGIN 101\nPFX 201 Y 1\nPFX 201 0 re/101 .\nsky/201,101\n",
        "book/GJUS\nfoot/B\nsky/A\nre/Z\n",
        "one two ? : *12 \\three\n# x\none : two\n",
        "one\ttwo*\n",
    ];
    let ispell = "dictfile = a, afffile = a, stopwords = a";
    fuzz::run(&corpus, ROUNDS, |bytes| {
        s.slot::<Noise>().0 = bytes.to_vec();
        for (init, options) in [(f::F_DISPELL_INIT, ispell), (f::F_DSYNONYM_INIT, "synonyms = a")] {
            let options = DictOptions(deserialize(options).unwrap());
            let Ok(dictionary) = make(s, init, options) else { continue };
            for word in ["rebook", "skies", "footrebooksky", "ñandúes", "one"] {
                let _ = dictionary.lexize(s, word, None);
            }
        }
    });
}

#[test]
fn broken_options_of_dictionaries() {
    let corpus = ["language = 'x', \"a\"\"b\" = E'c\\\\d', n = 12", "a=\"b\", c = 1.5 d = on"];
    fuzz::run(&corpus, ROUNDS, |bytes| {
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        let _ = deserialize(text);
    });
}

#[test]
fn vectors_and_queries() {
    let vectors = ["'a':1,2A 'b''c':3B d", "\\'a b:16383C \"x\":1a,1b", "ñ:1 日本:2"];
    text(t::TSVECTOROID, &vectors);
    binary(t::TSVECTOROID, &vectors);
    let queries = ["!(a & b:*A) | 'c d' <-> e", "a <12> (b <-> !c:AbD*)", "((a)) & \\& | ñ"];
    text(t::TSQUERYOID, &queries);
    binary(t::TSQUERYOID, &queries);
}

/// The parser of every configuration.
const PARSER: Oid = Oid(3722);

#[test]
fn texts_are_cut_whole() {
    let mut kit = kit();
    let corpus = [
        "foo-bar-1 <a href=\"x y\"> http://a.b:80/c?d=e me@x.org &amp; &#xA; 1.2e-3 /a/b.c -7",
        "<!-- c --> <script> a </script> <?xml v?> ftp://x_y.z~/ v1.2.3 niño-ÁRBOL_x 日本",
    ];
    fuzz::run(&corpus, ROUNDS, |bytes| {
        let text: Rc<str> = String::from_utf8_lossy(bytes).into();
        let mut tokens = tokens(&mut kit.session, PARSER, &text).unwrap();
        let mut end = 0;
        while let Some(token) = tokens.next(&mut kit.session).unwrap() {
            // The parts of a word with hyphens or of a URL come after it.
            assert!(token.at.start <= end && !text[token.at.clone()].is_empty());
            end = end.max(token.at.end);
        }
        assert_eq!(end, text.len());
    });
}
