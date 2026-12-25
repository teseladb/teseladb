//! The rules of every collation bundle as their text, which a collation with rules of its own starts from and imports, and
//! the elements of the root that are no string's, where rules can also place a character. `data/rules.bin` has them.
//!
//! Layout, little-endian: the magic `TSLRUL01` and then, compressed, the elements and the texts (bundle, type, rules), each
//! section as a count followed by its records.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use teseladb_deflate::{Deflater, inflate};

use crate::builder::RuleSource;
use crate::data::{Ce, DataError, Reader, Writer};
use crate::tailoring::locale_model;

const MAGIC: &[u8; 8] = b"TSLRUL01";
/// The best compression: the generator runs once.
const LEVEL: u8 = 9;
/// The generated texts, in the binary.
const DATA: &[u8] = include_bytes!("../data/rules.bin");

/// The rules of the bundles, and what else the builder of a tailoring needs of the root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuleTexts {
    /// The elements of the root that are no string's.
    pub homeless: Vec<Ce>,
    /// The rules, by bundle and type.
    pub rules: BTreeMap<(String, String), String>,
}

/// Those that are in the binary.
pub(crate) fn rule_texts() -> &'static RuleTexts {
    static TEXTS: OnceLock<RuleTexts> = OnceLock::new();
    TEXTS.get_or_init(|| RuleTexts::from_bytes(DATA).expect("the texts the generator wrote"))
}

impl RuleTexts {
    /// The texts in their binary form.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer(Vec::new());
        w.count(self.homeless.len());
        for ce in &self.homeless {
            w.ce(ce);
        }
        w.count(self.rules.len());
        for ((bundle, kind), text) in &self.rules {
            w.string(bundle);
            w.string(kind);
            w.string(text);
        }
        let mut out = MAGIC.to_vec();
        let mut deflater = Deflater::new(LEVEL);
        deflater.feed(&w.0, &mut out);
        deflater.finish(&mut out);
        out
    }

    /// The texts read back from their binary form.
    pub fn from_bytes(b: &[u8]) -> Result<RuleTexts, DataError> {
        let b = b.strip_prefix(MAGIC).ok_or(DataError("another format or version"))?;
        let b = inflate(b).map_err(|_| DataError("not compressed as they should be"))?;
        let mut r = Reader { b: &b, pos: 0 };
        let homeless = (0..r.count()?).map(|_| r.ce()).collect::<Result<_, _>>()?;
        let rules = (0..r.count()?)
            .map(|_| Ok(((r.string()?, r.string()?), r.string()?)))
            .collect::<Result<_, DataError>>()?;
        if r.pos != b.len() {
            return Err(DataError("bytes left over"));
        }
        Ok(RuleTexts { homeless, rules })
    }
}

impl RuleSource for RuleTexts {
    fn rules(&self, locale: &str, collation: &str) -> Option<&str> {
        let owner = locale_model().owner(locale, collation)?;
        self.rules.get(&(owner.to_owned(), collation.to_owned())).map(String::as_str)
    }
}
