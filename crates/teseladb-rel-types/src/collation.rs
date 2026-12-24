//! Translated from utils/adt/pg_locale.c and its providers of the reference (see NOTICE): the collations (029 FR-005). The
//! ones of the system's library take the order and the letters of the Unicode provider (DP-011).

use std::borrow::Cow;
use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_collation::{
    Alternate, CaseFirst, Collation, MaxVariable, Reordering, Strength, locale_model, root,
};
use teseladb_names::rel as names;
use teseladb_rel_core::collate::SortKey;
use teseladb_rel_core::ids::{pg_collation, pg_database, pg_namespace};
use teseladb_rel_core::quote::quote_qualified_identifier;
use teseladb_rel_core::{
    CacheId, Datum, HashMap, Oid, Row, Session, Severity, SqlError, SqlResult, states,
};

use crate::unicode::{self, Case, category as cat};

/// What decides which characters are letters and what their case is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Letters {
    /// Only those of ASCII.
    C,
    /// The tables of Unicode; `full` is with its rules for several characters and all its digits.
    Builtin {
        /// `pg_unicode_fast`.
        full: bool,
    },
    /// Those of the Unicode provider; `turkic` keeps the letters with and without a dot apart.
    Icu {
        /// Turkish and Azeri.
        turkic: bool,
    },
}

/// A collation ready to use.
#[derive(Clone, Debug, PartialEq)]
pub struct Locale {
    /// Its identifier.
    pub oid: Oid,
    /// Whether texts that are equal have the same bytes.
    pub deterministic: bool,
    /// Its letters.
    pub letters: Letters,
    /// Its order; `None` is that of the bytes.
    pub order: Option<Collation>,
    /// The order of the scripts the name asks for, in the place of the one of its language. `Some(None)` is that of the root.
    reorder: Option<Option<Reordering>>,
}

/// A class of characters of a regular expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Class {
    Digit,
    Alpha,
    Alnum,
    Word,
    Upper,
    Lower,
    Graph,
    Print,
    Punct,
    Space,
}

fn icu_in_class(code: u32, class: Class) -> bool {
    let category = unicode::category(code);
    let letter = matches!(category, cat::UPPERCASE_LETTER..=cat::OTHER_LETTER);
    let digit = category == cat::DECIMAL_NUMBER;
    let separator = matches!(category, cat::SPACE_SEPARATOR..=cat::PARAGRAPH_SEPARATOR);
    let hidden = matches!(category, cat::CONTROL | cat::FORMAT | cat::SURROGATE | cat::UNASSIGNED);
    match class {
        Class::Digit => digit,
        Class::Alpha => letter,
        Class::Alnum | Class::Word => letter || digit,
        Class::Upper => category == cat::UPPERCASE_LETTER,
        Class::Lower => category == cat::LOWERCASE_LETTER,
        Class::Graph => !hidden && !separator,
        Class::Print => !hidden,
        Class::Punct => unicode::is_punctuation(category),
        Class::Space => separator || matches!(code, 9..=13 | 0x1c..=0x1f | 0x85),
    }
}

impl Locale {
    /// The collation `C`.
    pub const C: Locale = Locale {
        oid: pg_collation::C_COLLATION_OID,
        deterministic: true,
        letters: Letters::C,
        order: None,
        reorder: None,
    };

    /// Whether texts are ordered by their bytes.
    pub fn is_c(&self) -> bool {
        self.order.is_none()
    }

    /// Compares two texts as an index does: equal only when they are the same, if the collation is deterministic.
    pub fn compare(&self, a: &[u8], b: &[u8]) -> Ordering {
        if self.order.is_none() {
            return a.cmp(b);
        }
        if a == b {
            return Ordering::Equal;
        }
        let result = self.key(&text(a)).cmp(&self.key(&text(b)));
        if result.is_eq() && self.deterministic { a.cmp(b) } else { result }
    }

    fn key(&self, value: &str) -> Vec<u8> {
        match (&self.order, &self.reorder) {
            (Some(order), Some(reorder)) => order.sort_key_reordered(value, reorder.as_ref()),
            (Some(order), None) => order.sort_key(value),
            (None, _) => value.as_bytes().to_vec(),
        }
    }

    /// The bytes that order a text, without what tells apart those that are equal but not the same.
    pub fn sort_key(&self, value: &[u8]) -> Vec<u8> {
        match &self.order {
            None => value.to_vec(),
            Some(_) => self.key(&text(value)),
        }
    }

    /// Whether a character is of a class.
    pub fn is(&self, code: u32, class: Class) -> bool {
        if class == Class::Word && code == u32::from('_') {
            return true;
        }
        match self.letters {
            Letters::C => char::from_u32(code).is_some_and(|c| match class {
                Class::Digit => c.is_ascii_digit(),
                Class::Alpha => c.is_ascii_alphabetic(),
                Class::Alnum | Class::Word => c.is_ascii_alphanumeric(),
                Class::Upper => c.is_ascii_uppercase(),
                Class::Lower => c.is_ascii_lowercase(),
                Class::Graph => c.is_ascii_graphic(),
                Class::Print => c.is_ascii_graphic() || c == ' ',
                Class::Punct => c.is_ascii_punctuation(),
                Class::Space => matches!(code, 9..=13 | 32),
            }),
            Letters::Builtin { full } => match class {
                Class::Digit => unicode::is_digit(code, !full),
                Class::Alpha => unicode::is_alpha(code),
                Class::Alnum | Class::Word => unicode::is_alnum(code, !full),
                Class::Upper => unicode::is_upper(code),
                Class::Lower => unicode::is_lower(code),
                Class::Graph => unicode::is_graph(code),
                Class::Print => unicode::is_print(code),
                Class::Punct => unicode::is_punct(code, !full),
                Class::Space => unicode::is_space(code),
            },
            Letters::Icu { .. } => icu_in_class(code, class),
        }
    }

    /// Whether a character has another case, or may have it.
    pub fn is_cased(&self, code: u32) -> bool {
        match self.letters {
            Letters::C => char::from_u32(code).is_some_and(|c| c.is_ascii_alphabetic()),
            Letters::Builtin { .. } => unicode::is_cased(code),
            Letters::Icu { .. } => code > 127 || unicode::is_cased(code),
        }
    }

    /// The character in lower case.
    pub fn lower_char(&self, code: u32) -> u32 {
        self.simple(code, Case::Lower)
    }

    /// The character in upper case.
    pub fn upper_char(&self, code: u32) -> u32 {
        self.simple(code, Case::Upper)
    }

    fn simple(&self, code: u32, case: Case) -> u32 {
        if self.letters == Letters::C && code > 127 {
            code
        } else {
            unicode::simple_case(code, case)
        }
    }

    /// A text in lower case.
    pub fn lower(&self, text: &str) -> String {
        self.convert(text, Case::Lower)
    }

    /// A text in upper case.
    pub fn upper(&self, text: &str) -> String {
        self.convert(text, Case::Upper)
    }

    /// A text without differences of case.
    pub fn fold(&self, text: &str) -> String {
        self.convert(text, Case::Fold)
    }

    fn convert(&self, text: &str, case: Case) -> String {
        match (self.letters, case) {
            (Letters::C, Case::Upper) => text.to_ascii_uppercase(),
            (Letters::C, _) => text.to_ascii_lowercase(),
            (Letters::Builtin { full }, _) => unicode::convert_case(text, case, full),
            (Letters::Icu { turkic: true }, Case::Upper) => {
                unicode::convert_case(&text.replace('i', "İ"), case, true)
            }
            (Letters::Icu { turkic: true }, _) => {
                let text = text.replace("I\u{307}", "i").replace('İ', "i").replace('I', "ı");
                unicode::convert_case(&text, case, true)
            }
            (Letters::Icu { .. }, _) => unicode::convert_case(text, case, true),
        }
    }

    /// A text with the first letter of each word in upper case and the others in lower case.
    pub fn title(&self, text: &str) -> String {
        match self.letters {
            Letters::C => {
                let mut inside = false;
                text.chars()
                    .map(|c| {
                        let was = std::mem::replace(&mut inside, c.is_ascii_alphanumeric());
                        if was { c.to_ascii_lowercase() } else { c.to_ascii_uppercase() }
                    })
                    .collect()
            }
            Letters::Builtin { full } => {
                let alnum = |c: char| unicode::is_alnum(c.into(), !full);
                unicode::convert_title(text, full, |_, previous, c| {
                    previous.is_none_or(|p| alnum(p) != alnum(c))
                })
            }
            Letters::Icu { turkic } => icu_title(text, turkic),
        }
    }
}

/// Title case where the Unicode provider breaks words: a letter goes on after another, after a mark, or after an
/// apostrophe, a dot or a colon that has a letter at each side.
fn icu_title(text: &str, turkic: bool) -> String {
    let word = |c: char| {
        let category = unicode::category(c.into());
        unicode::is_alpha(c.into())
            || matches!(
                category,
                cat::NONSPACING_MARK..=cat::DECIMAL_NUMBER | cat::CONNECTOR_PUNCTUATION
            )
    };
    let joins = |c: char| matches!(c, '\'' | '.' | ':' | '’' | '‘' | '·' | '․' | '＇');
    let mut titled = false;
    let mut before = None;
    let text =
        if turkic { Cow::Owned(text.replace('I', "ı").replace('İ', "i")) } else { text.into() };
    let out = unicode::convert_title(&text, true, |at, previous, c| {
        let joined = previous.is_some_and(joins) && before.is_some_and(word) && word(c);
        let goes_on = previous.is_some_and(word) || joined;
        let joining =
            joins(c) && previous.is_some_and(word) && text[at..].chars().nth(1).is_some_and(word);
        if !goes_on && !joining {
            titled = false;
        }
        before = previous;
        // The first character of a word with case takes it; what goes before it is left as it is.
        let first = !titled && unicode::is_cased(c.into());
        titled |= first;
        first
    });
    if turkic { out.replace("I\u{307}", "İ") } else { out }
}

fn text(bytes: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

/// The value of `keyword=value` or of `-u-key-value` in the name of a locale of the Unicode provider.
fn locale_options(name: &str) -> (String, Vec<(String, String)>) {
    let (base, keywords) = name.split_once('@').unwrap_or((name, ""));
    let mut options: Vec<(String, String)> = keywords
        .split(';')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase()))
        .collect();
    let base = base.split('.').next().unwrap_or(base).replace('_', "-");
    let mut parts = base.split('-').map(str::to_owned);
    let mut language = Vec::new();
    for part in parts.by_ref() {
        if part.len() == 1 && !language.is_empty() {
            break;
        }
        language.push(match (language.len(), part.len()) {
            (0, _) => part.to_ascii_lowercase(),
            (_, 4) => part[..1].to_ascii_uppercase() + &part[1..].to_ascii_lowercase(),
            _ => part.to_ascii_uppercase(),
        });
    }
    let mut key: Option<String> = None;
    for part in parts.map(|p| p.to_ascii_lowercase()) {
        if part.len() == 2 {
            options.push((part.clone(), "true".into()));
            key = Some(part);
        } else if key.is_some()
            && let Some((_, value)) = options.last_mut()
        {
            *value = if value == "true" { part } else { format!("{value}-{part}") };
        }
    }
    (language.join("_"), options)
}

/// What the name of a locale of the Unicode provider asks for.
struct IcuOrder {
    language: String,
    order: Collation,
    reorder: Option<Option<Reordering>>,
}

/// The codes of the scripts a reordering can name, once each.
const SCRIPTS: &str = "\
    adlm aghb ahom arab armi armn avst bali bamu bass batk beng berf bhks bopo brah bugi buhd cakm cans cari cham \
    cher chrs copt cpmn cprt cyrl deva diak dogr dsrt dupl egyp elba elym ethi gara geor glag gong gonm goth gran \
    grek gujr gukh guru hang hani hano hans hant hatr hebr hira hluw hmng hmnp hrkt hung ital java jurc kali kana \
    kawi khar khmr khoj kits knda krai kthi lana laoo latn lepc limb lina linb lisu lyci lydi mahj maka mand mani \
    marc medf mend merc mero miao mlym modi mong mroo mtei mult mymr nagm nand narb nbat newa nkoo nshu ogam olck \
    onao orkh orya osge osma ougr palm pauc perm phag phli phlp phnx plrd prti qaac rjng rohg runr samr sarb saur \
    seal shaw shrd sidd sidt sind sinh sogd sogo sora soyo sund sunu sylo syrc tagb takr tale talu taml tang tavt \
    tayo telu tfng tglg thaa thai tibt tirh tnsa todr tols toto tutg ugar vaii vith wara wcho xpeo xsux yezi yiii \
    zanb zzzz";
/// The codes with no group of their own: they change nothing and can be there more than once.
const UNGROUPED: &str = "\
    afak aran blis brai cirt cyrs egyd egyh geok hanb hntl inds jamo jpan kore kpel latf latg loma maya moon nkgb \
    pcun phlv qaai roro sara sgnw syre syrj syrn teng visp wole zinh zmth zsye zsym zxxx zyyy";

/// The order of the scripts of `kr`: their codes and those of the groups of what is of no script, and `zzzz` for the others.
/// `None` if some of it is not right.
fn reordering(value: &str) -> Option<Option<Reordering>> {
    const GROUPS: [&str; 5] = ["space", "punct", "symbol", "currency", "digit"];
    let codes: Vec<String> = value.split('-').map(str::to_owned).collect();
    let known = |code: &String| match code.len() {
        4 => SCRIPTS.split(' ').chain(UNGROUPED.split(' ')).any(|script| script == code),
        _ => GROUPS.contains(&code.as_str()),
    };
    // The first code of the group, for the codes that go in one.
    let group = |code: &String| match code.as_str() {
        "qaac" => "copt".to_owned(),
        "hans" | "hant" => "hani".to_owned(),
        "hrkt" | "kana" => "hira".to_owned(),
        "mero" => "merc".to_owned(),
        "plrd" => "miao".to_owned(),
        _ => code.clone(),
    };
    // The tables of the order are of a version with fewer scripts, and do not tell of all of them that they are twice.
    let again = |(at, code): (usize, &String)| {
        codes[..at].iter().any(|before| group(before) == group(code))
            && !UNGROUPED.split(' ').any(|script| script == code)
    };
    if !codes.iter().all(known) || codes.iter().enumerate().any(again) {
        return None;
    }
    Reordering::new(&codes, root().groups()).ok()
}

/// The order of a locale of the Unicode provider.
fn icu_order(name: &str) -> SqlResult<IcuOrder> {
    let bad = || {
        SqlError::new(
            states::INVALID_PARAMETER_VALUE,
            format!("could not open collator for locale \"{name}\": U_ILLEGAL_ARGUMENT_ERROR"),
        )
    };
    let (mut language, options) = locale_options(name);
    if matches!(language.as_str(), "und" | "root" | "") {
        language = "root".into();
    }
    let kind = options.iter().find(|(k, _)| k == "co" || k == "collation").map(|(_, v)| {
        match v.as_str() {
            "phonebk" => "phonebook",
            "trad" => "traditional",
            "dict" => "dictionary",
            "gb2312" => "gb2312han",
            other => other,
        }
    });
    let asked = kind.map_or_else(|| language.clone(), |k| format!("{language}@collation={k}"));
    let valid = locale_model().resolve(&asked).valid;
    let mut reorder = None;
    let mut order = if valid.is_empty() || valid == "root" {
        Collation::default()
    } else {
        Collation::for_locale(&valid).map_err(|_| bad())?
    };
    for (key, value) in &options {
        let on = || match value.as_str() {
            "true" | "yes" => Ok(true),
            "false" | "no" => Ok(false),
            _ => Err(bad()),
        };
        match key.as_str() {
            "ks" | "colstrength" => {
                order.strength = match value.as_str() {
                    "level1" | "primary" => Strength::Primary,
                    "level2" | "secondary" => Strength::Secondary,
                    "level3" | "tertiary" => Strength::Tertiary,
                    "level4" | "quaternary" | "quarternary" => Strength::Quaternary,
                    "identic" | "identical" => Strength::Identical,
                    _ => return Err(bad()),
                }
            }
            "ka" | "colalternate" => {
                order.alternate = match value.as_str() {
                    "shifted" => Alternate::Shifted,
                    "noignore" | "non-ignorable" => Alternate::NonIgnorable,
                    _ => return Err(bad()),
                }
            }
            "kf" | "colcasefirst" => {
                order.case_first = match value.as_str() {
                    "upper" => CaseFirst::Upper,
                    "lower" => CaseFirst::Lower,
                    "false" | "no" => CaseFirst::Off,
                    _ => return Err(bad()),
                }
            }
            "kv" => {
                order.max_variable = match value.as_str() {
                    "space" => MaxVariable::Space,
                    "punct" => MaxVariable::Punct,
                    "symbol" => MaxVariable::Symbol,
                    "currency" => MaxVariable::Currency,
                    _ => return Err(bad()),
                }
            }
            "kc" | "colcaselevel" => order.case_level = on()?,
            "kn" | "colnumeric" => order.numeric_ordering = on()?,
            "kk" | "colnormalization" => order.normalization = on()?,
            "kb" | "colbackwards" => order.backwards = on()?,
            "kr" | "colreorder" => reorder = Some(reordering(value).ok_or_else(bad)?),
            _ => {}
        }
    }
    // The comparison of the reference looks at the marks in order whatever the option says.
    order.normalization = true;
    Ok(IcuOrder { language, order, reorder })
}

/// Checks the name of a locale of the built-in provider and gives its canonical form.
pub fn validate_builtin(name: &str) -> SqlResult<&'static str> {
    match name {
        "C" => Ok("C"),
        "C.UTF-8" | "C.UTF8" => Ok("C.UTF-8"),
        "PG_UNICODE_FAST" => Ok("PG_UNICODE_FAST"),
        _ => Err(SqlError::new(
            states::WRONG_OBJECT_TYPE,
            format!("invalid locale name \"{name}\" for builtin provider"),
        )),
    }
}

/// Checks that a locale of the Unicode provider can be opened.
pub fn validate_icu(name: &str) -> SqlResult<()> {
    icu_order(name).map(|_| ())
}

/// The version of the order a provider gives, as `pg_collation_actual_version` shows it.
pub fn actual_version(provider: u8) -> Option<&'static str> {
    match provider {
        pg_collation::COLLPROVIDER_BUILTIN => Some("1"),
        pg_collation::COLLPROVIDER_ICU => Some(teseladb_collation::uca_version()),
        _ => None,
    }
}

fn build(
    oid: Oid,
    provider: u8,
    name: &str,
    rules: Option<&str>,
    deterministic: bool,
) -> SqlResult<Locale> {
    if provider == pg_collation::COLLPROVIDER_BUILTIN {
        let letters = match validate_builtin(name)? {
            "C" => Letters::C,
            name => Letters::Builtin { full: name == "PG_UNICODE_FAST" },
        };
        return Ok(Locale { oid, deterministic: true, letters, ..Locale::C });
    }
    if provider == pg_collation::COLLPROVIDER_LIBC && matches!(name, "C" | "POSIX") {
        return Ok(Locale { oid, ..Locale::C });
    }
    if let Some(rules) = rules.filter(|r| !r.trim().is_empty()) {
        return Err(SqlError::unsupported(format!(
            "could not open collator for locale \"{name}\" with rules \"{rules}\": custom rules are not available in this server"
        )));
    }
    let IcuOrder { language, order, reorder } = icu_order(name)?;
    let turkic = matches!(language.split('_').next(), Some("tr" | "az"));
    Ok(Locale { oid, deterministic, letters: Letters::Icu { turkic }, order: Some(order), reorder })
}

fn optional(row: &Row, at: i16) -> SqlResult<Option<&str>> {
    row.get(at).map(Datum::as_str).transpose()
}

fn load(s: &mut Session, oid: Oid) -> SqlResult<Locale> {
    if oid == pg_collation::DEFAULT_COLLATION_OID {
        let database = s.database;
        let Some(row) = s.lookup(CacheId::Databaseoid, &[database.into()])? else {
            // The initial catalogs make every database with this one.
            return build(oid, pg_collation::COLLPROVIDER_BUILTIN, "C.UTF-8", None, true);
        };
        let provider = row.char(pg_database::DATLOCPROVIDER)?;
        let name = match provider {
            pg_collation::COLLPROVIDER_LIBC => row.str(pg_database::DATCOLLATE)?,
            _ => row.str(pg_database::DATLOCALE)?,
        };
        return build(oid, provider, name, optional(&row, pg_database::DATICURULES)?, true);
    }
    let row = s
        .lookup(CacheId::Colloid, &[oid.into()])?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for collation {oid}")))?;
    let provider = row.char(pg_collation::COLLPROVIDER)?;
    let name = match provider {
        pg_collation::COLLPROVIDER_LIBC => row.str(pg_collation::COLLCOLLATE)?,
        _ => row.str(pg_collation::COLLLOCALE)?,
    };
    let rules = optional(&row, pg_collation::COLLICURULES)?;
    let locale = build(oid, provider, name, rules, row.bool(pg_collation::COLLISDETERMINISTIC)?)?;
    let recorded = optional(&row, pg_collation::COLLVERSION)?;
    if let (Some(recorded), Some(actual)) = (recorded, actual_version(provider))
        && recorded != actual
    {
        let collation = row.str(pg_collation::COLLNAME)?;
        let schema = row.oid(pg_collation::COLLNAMESPACE)?;
        let schema = s.lookup(CacheId::Namespaceoid, &[schema.into()])?;
        let schema = schema.as_ref().map(|row| row.str(pg_namespace::NSPNAME)).transpose()?;
        let name = quote_qualified_identifier(s, schema, collation);
        let hint = format!(
            "Rebuild all objects affected by this collation and run ALTER COLLATION {name} REFRESH VERSION, or build {} with the right library version.",
            names::PRODUCT
        );
        s.notice(
            SqlError::message(
                Severity::Warning,
                states::WARNING,
                format!("collation \"{collation}\" has version mismatch"),
            )
            .detail(format!(
                "The collation in the database was created using version {recorded}, but the operating system provides version {actual}."
            ))
            .hint(hint),
        );
    }
    Ok(locale)
}

#[derive(Default)]
struct Cache {
    version: u64,
    locales: HashMap<Oid, Rc<Locale>>,
}

/// A collation by its identifier.
pub fn locale(s: &mut Session, oid: Oid) -> SqlResult<Rc<Locale>> {
    let version = s.catalog().version(s);
    let cache = s.slot::<Cache>();
    if cache.version != version {
        *cache = Cache { version, locales: HashMap::default() };
    }
    if let Some(locale) = cache.locales.get(&oid) {
        return Ok(locale.clone());
    }
    let new = if oid == pg_collation::C_COLLATION_OID { Locale::C } else { load(s, oid)? };
    let new = Rc::new(new);
    s.slot::<Cache>().locales.insert(oid, new.clone());
    Ok(new)
}

/// The collation of a call that needs one for `purpose`.
pub fn needed(s: &mut Session, oid: Oid, purpose: &str) -> SqlResult<Rc<Locale>> {
    if oid.is_valid() {
        return locale(s, oid);
    }
    Err(SqlError::new(
        states::INDETERMINATE_COLLATION,
        format!("could not determine which collation to use for {purpose}"),
    )
    .hint("Use the COLLATE clause to set the collation explicitly."))
}

/// The key an index keeps of a text. It only depends on the tables of this repository, so every node makes the same one;
/// a change of those tables changes `actual_version`, and the indexes that it orders have to be made again.
pub fn index_key(s: &mut Session, oid: Oid, value: &str) -> SqlResult<SortKey> {
    let locale = needed(s, oid, "string comparison")?;
    Ok(match &locale.order {
        None => SortKey::Bytes,
        Some(_) => SortKey::Key(locale.key(value)),
    })
}

/// The bytes a text hashes: two texts that are equal have the same.
pub fn hash_key<'a>(s: &mut Session, oid: Oid, value: &'a [u8]) -> SqlResult<Cow<'a, [u8]>> {
    let locale = needed(s, oid, "string hashing")?;
    if locale.deterministic {
        return Ok(value.into());
    }
    let mut key = locale.sort_key(value);
    key.push(0);
    Ok(key.into())
}

/// A collation that does not tell a letter from its other case.
#[cfg(test)]
pub(crate) fn without_case() -> Locale {
    build(Oid(1), pg_collation::COLLPROVIDER_ICU, "und-u-ks-level2", None, false).unwrap()
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::collate::SortKeys;

    use super::*;

    fn icu(name: &str) -> Locale {
        build(Oid(1), pg_collation::COLLPROVIDER_ICU, name, None, false).unwrap()
    }

    #[test]
    fn options_of_a_locale_change_its_order() {
        assert!(icu("und").compare(b"a", b"B").is_lt());
        assert!(icu("und-u-ks-level2").compare(b"abc", b"ABC").is_eq());
        assert!(icu("@colStrength=secondary").compare(b"abc", b"ABC").is_eq());
        assert!(icu("en-u-kn-true").compare(b"id-45", b"id-123").is_lt());
        assert!(icu("en-u-kf-upper").compare(b"A", b"a").is_lt());
        assert!(icu("sv-x-icu").compare("ö".as_bytes(), b"z").is_gt());
        assert!(build(Oid(1), b'i', "en-u-ks-bad", None, true).is_err());
    }

    #[test]
    fn the_scripts_go_in_the_order_a_locale_asks_for() {
        for (name, expected) in [
            ("en-u-kr-grek", " -+$1αaéZдאあ漢"),
            ("en@colReorder=Grek-digit", " -+$α1aéZдאあ漢"),
            ("en-u-kr-digit-space", "-+$1 aéZαдאあ漢"),
            ("ru", " -+$1дaéZαאあ漢"),
            ("ru-u-kr-latn", " -+$1aéZαдאあ漢"),
            ("ru-u-kr-zzzz", " -+$1aéZαдאあ漢"),
        ] {
            let mut letters: Vec<String> = expected.chars().rev().map(String::from).collect();
            letters.sort_by(|a, b| icu(name).compare(a.as_bytes(), b.as_bytes()));
            assert_eq!(letters.concat(), expected, "{name}");
        }
    }

    /// The reference opened a locale with each pair of codes: those of one group cannot go together, and those with none
    /// go with any.
    #[test]
    fn a_group_of_scripts_is_named_once() {
        const TOGETHER: [&str; 5] =
            ["copt qaac", "hani hans hant", "hira hrkt kana", "merc mero", "miao plrd"];
        let codes = || {
            SCRIPTS
                .split(' ')
                .chain(UNGROUPED.split(' '))
                .chain(["space", "punct", "symbol", "currency", "digit"])
        };
        for a in codes() {
            assert!(reordering(a).is_some(), "{a}");
            for b in codes() {
                let same = a == b && !UNGROUPED.split(' ').any(|code| code == a)
                    || TOGETHER.iter().any(|g| {
                        g.split(' ').any(|code| code == a) && g.split(' ').any(|code| code == b)
                    });
                assert_eq!(reordering(&format!("{a}-{b}")).is_none(), same, "{a}-{b}");
            }
        }
        for bad in
            ["", "true", "nope", "default", "others", "others-digit", "latn-default", "latin"]
        {
            assert!(reordering(bad).is_none(), "{bad}");
        }
        assert!(reordering("zzzz-latn-zzzz").is_none());
    }

    /// The rows come from the reference, with the script beside them.
    #[test]
    fn texts_are_in_the_order_of_the_reference() {
        let mut wrong = Vec::new();
        for line in include_str!("../tests/vectors/collation.tsv").lines() {
            let [name, a, b, sign] = line.split('\t').collect::<Vec<_>>()[..] else {
                panic!("{line}")
            };
            let deterministic = !name.starts_with("und-u-");
            let locale =
                build(Oid(1), pg_collation::COLLPROVIDER_ICU, name, None, deterministic).unwrap();
            let order = locale.compare(a.as_bytes(), b.as_bytes());
            let tie = if deterministic { a.cmp(b) } else { Ordering::Equal };
            let keys = locale.sort_key(a.as_bytes()).cmp(&locale.sort_key(b.as_bytes()));
            assert_eq!(keys.then(tie), order, "{line}");
            if order as i8 != sign.parse().unwrap() {
                wrong.push(line);
            }
        }
        assert!(wrong.is_empty(), "{} of them:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn an_index_takes_its_keys_from_the_session() {
        let mut kit = teseladb_rel_testkit::Kit::new(&[]);
        crate::prepare(&mut kit.session);
        let SortKeys(key) = *kit.session.slot::<SortKeys>();
        let c = key(&mut kit.session, pg_collation::C_COLLATION_OID, "b").unwrap();
        assert_eq!(c, SortKey::Bytes);
        // `unicode`, of the initial catalogs.
        let mut of = |text| match key(&mut kit.session, Oid(963), text).unwrap() {
            SortKey::Key(key) => key,
            SortKey::Bytes => panic!("the collation has an order"),
        };
        assert!(of("a") < of("B") && of("B") < of("ñ") && of("ñ") < of("z"));
        assert!(key(&mut kit.session, Oid::INVALID, "a").is_err());
    }

    #[test]
    fn words_start_where_the_provider_says() {
        let builtin = |full| Locale { letters: Letters::Builtin { full }, ..Locale::C };
        assert_eq!(builtin(false).title("hello wORLD's ñandú"), "Hello World'S Ñandú");
        assert_eq!(icu("und").title("hello wORLD's ñandú x.y"), "Hello World's Ñandú X.y");
        assert_eq!(Locale::C.title("hI ñU"), "Hi ñU");
        assert_eq!(icu("tr").upper("istanbul ı"), "İSTANBUL I");
        assert_eq!(icu("tr").lower("ISTANBUL İ"), "ıstanbul i");
    }
}
