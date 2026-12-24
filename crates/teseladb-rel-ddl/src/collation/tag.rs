//! The names of the locales of the Unicode provider: their standard form, as `uloc_toLanguageTag` of its library gives it in
//! its strict mode, and the languages it knows.

use std::collections::BTreeMap;

use teseladb_names::rel::MONGOLIAN_LOCALE;

/// The locales of the provider, each with the text that describes it, in the order of the reference.
const LOCALES: &str = include_str!("locales.tsv");

/// The name of a locale is not right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BadTag {
    /// Something in it is not of a locale.
    Argument,
    /// An option has no value.
    Format,
}

impl BadTag {
    /// The name the library gives to the error.
    pub(super) fn name(self) -> &'static str {
        match self {
            BadTag::Argument => "U_ILLEGAL_ARGUMENT_ERROR",
            BadTag::Format => "U_INVALID_FORMAT_ERROR",
        }
    }
}

type Tag<T> = Result<T, BadTag>;

/// The locales of the provider with their descriptions, which are not there when they are not of ASCII.
pub(super) fn locales() -> impl Iterator<Item = (&'static str, Option<&'static str>)> {
    let line = |line: &'static str| {
        let (tag, about) = line.split_once('\t').unwrap_or((line, ""));
        // One of the texts is written with the literals a client reads.
        let about = if about == "*" { MONGOLIAN_LOCALE } else { about };
        (tag, Some(about).filter(|a| !a.is_empty()))
    };
    LOCALES.lines().map(line)
}

/// The language of the name of a locale.
pub(super) fn language(name: &str) -> String {
    let end = name.find(['-', '_', '@', '.']).unwrap_or(name.len());
    name[..end].to_ascii_lowercase()
}

/// Whether the provider has the language.
pub(super) fn knows(wanted: &str) -> bool {
    matches!(wanted, "" | "root" | "und") || locales().any(|(tag, _)| language(tag) == wanted)
}

/// Whether the provider has a language as it is spoken in a region, in any of its scripts.
pub(super) fn has_place(language: &str, region: &str) -> bool {
    locales().any(|(tag, _)| {
        let mut parts = tag.split('-');
        parts.next() == Some(language) && parts.next_back() == Some(region)
    })
}

/// The options of a locale by the old names of the library.
const KEYS: &[(&str, &str)] = &[
    ("calendar", "ca"),
    ("collation", "co"),
    ("colalternate", "ka"),
    ("colbackwards", "kb"),
    ("colcasefirst", "kf"),
    ("colcaselevel", "kc"),
    ("colhiraganaquaternary", "kh"),
    ("colnormalization", "kk"),
    ("colnumeric", "kn"),
    ("colreorder", "kr"),
    ("colstrength", "ks"),
    ("currency", "cu"),
    ("hours", "hc"),
    ("numbers", "nu"),
    ("timezone", "tz"),
    ("variabletop", "vt"),
];

/// The values with an old name, by their option.
const VALUES: &[(&str, &str, &str)] = &[
    ("ca", "ethiopic-amete-alem", "ethioaa"),
    ("ca", "gregorian", "gregory"),
    ("ca", "islamic-civil", "islamicc"),
    ("co", "dictionary", "dict"),
    ("co", "gb2312han", "gb2312"),
    ("co", "phonebook", "phonebk"),
    ("co", "traditional", "trad"),
    ("ka", "non-ignorable", "noignore"),
    ("ks", "identical", "identic"),
    ("ks", "primary", "level1"),
    ("ks", "quarternary", "level4"),
    ("ks", "quaternary", "level4"),
    ("ks", "secondary", "level2"),
    ("ks", "tertiary", "level3"),
];

/// The names that go to another as a whole, and the languages that have a new one.
const RENAMED: &[(&str, &str)] = &[
    ("art-lojban", "jbo"),
    ("i-klingon", "tlh"),
    ("in", "id"),
    ("iw", "he"),
    ("ji", "yi"),
    ("mo", "ro"),
    ("zh-min-nan", "nan"),
];

fn renamed(name: &str) -> Option<&'static str> {
    RENAMED.iter().find(|(old, _)| old.eq_ignore_ascii_case(name)).map(|(_, new)| *new)
}

fn alnum(part: &str, from: usize, to: usize) -> bool {
    (from..=to).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn alpha(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphabetic())
}

fn digits(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
}

/// The pieces of a tag as they are read.
#[derive(Default)]
struct Pieces {
    /// The language, the script, the region and the variants, written as they go.
    base: Vec<String>,
    attributes: Vec<String>,
    /// The options of `-u-`.
    options: BTreeMap<String, String>,
    /// The other extensions by their letter, and what is private under `x`.
    others: BTreeMap<char, Vec<String>>,
}

impl Pieces {
    fn option(&mut self, key: &str, value: &str) -> Tag<()> {
        let known = VALUES.iter().find(|(k, old, _)| *k == key && *old == value);
        let value = match known.map_or(value, |(_, _, new)| new) {
            "" | "true" | "yes" => "",
            "no" => "false",
            other => other,
        };
        if !value.is_empty() && !value.split('-').all(|part| alnum(part, 3, 8)) {
            return Err(BadTag::Argument);
        }
        // The first one stays.
        self.options.entry(key.to_owned()).or_insert_with(|| value.to_owned());
        Ok(())
    }

    /// An option after `@`.
    fn keyword(&mut self, name: &str, value: &str) -> Tag<()> {
        let mut letters = name.chars();
        if let (Some(letter), None) = (letters.next(), letters.next()) {
            let parts: Vec<String> = value.split(['-', '_']).map(str::to_owned).collect();
            let shortest = if letter == 'x' { 1 } else { 2 };
            if !letter.is_ascii_alphanumeric() || !parts.iter().all(|p| alnum(p, shortest, 8)) {
                return Err(BadTag::Argument);
            }
            self.others.entry(letter).or_insert(parts);
            return Ok(());
        }
        let key = KEYS.iter().find(|(old, _)| *old == name).map_or(name, |(_, key)| key);
        if key.len() != 2 || !alnum(key, 2, 2) {
            return Err(BadTag::Argument);
        }
        self.option(key, value)
    }

    /// What goes before the extensions.
    fn read_base(&mut self, parts: &[&str]) -> Tag<()> {
        let mut parts = parts.iter().copied().peekable();
        let language = parts.next().unwrap_or_default().to_ascii_lowercase();
        self.base.push(match language.as_str() {
            "" => "und".to_owned(),
            name if alpha(name) && (2..=8).contains(&name.len()) => {
                renamed(name).unwrap_or(name).to_owned()
            }
            _ => return Err(BadTag::Argument),
        });
        if let Some(script) = parts.next_if(|p| p.len() == 4 && alpha(p)) {
            let (first, rest) = script.split_at(1);
            self.base.push(first.to_ascii_uppercase() + &rest.to_ascii_lowercase());
        }
        let region = |p: &&str| (p.len() == 2 && alpha(p)) || (p.len() == 3 && digits(p));
        if let Some(region) = parts.next_if(region) {
            self.base.push(region.to_ascii_uppercase());
        } else {
            // A variant with no region has nothing between the two signs.
            parts.next_if(|p| p.is_empty());
        }
        let mut variants = Vec::new();
        while let Some(part) = parts.next() {
            let part = part.to_ascii_lowercase();
            let numbered = part.starts_with(|c: char| c.is_ascii_digit()) && alnum(&part, 4, 4);
            match part.as_str() {
                "" if parts.peek().is_none() => {}
                "posix" => self.option("va", "posix")?,
                _ if alnum(&part, 5, 8) || numbered => variants.push(part),
                _ => return Err(BadTag::Argument),
            }
        }
        variants.sort();
        self.base.extend(variants);
        Ok(())
    }

    /// The extensions of a name that is a tag already.
    fn read_extensions(&mut self, parts: &[&str]) -> Tag<()> {
        let parts: Vec<String> = parts.iter().map(|p| p.to_ascii_lowercase()).collect();
        let mut at = 0;
        while let Some(letter) = parts.get(at).and_then(|p| p.chars().next()) {
            let private = letter == 'x';
            let ends = |p: &String| p.len() == 1 && !private;
            let end = parts[at + 1..].iter().position(ends).map_or(parts.len(), |n| at + 1 + n);
            let own = &parts[at + 1..end];
            let shortest = if private { 1 } else { 2 };
            if own.is_empty() || !own.iter().all(|p| alnum(p, shortest, 8)) {
                return Err(BadTag::Argument);
            }
            if letter == 'u' {
                self.read_options(own)?;
            } else {
                self.others.entry(letter).or_insert_with(|| own.to_vec());
            }
            at = end;
        }
        Ok(())
    }

    fn read_options(&mut self, parts: &[String]) -> Tag<()> {
        let first = parts.iter().position(|p| p.len() == 2).unwrap_or(parts.len());
        self.attributes.extend_from_slice(&parts[..first]);
        let mut rest = &parts[first..];
        while let Some((key, after)) = rest.split_first() {
            let end = after.iter().position(|p| p.len() == 2).unwrap_or(after.len());
            self.option(key, &after[..end].join("-"))?;
            rest = &after[end..];
        }
        Ok(())
    }

    fn write(mut self) -> String {
        if !self.attributes.is_empty() || !self.options.is_empty() {
            self.attributes.sort();
            let mut own = self.attributes;
            for (key, value) in self.options {
                own.push(key);
                own.extend(Some(value).filter(|v| !v.is_empty()));
            }
            self.others.insert('u', own);
        }
        let mut out = self.base;
        let private = self.others.remove(&'x');
        for (letter, parts) in self.others.into_iter().chain(private.map(|parts| ('x', parts))) {
            out.push(letter.to_string());
            out.extend(parts);
        }
        out.join("-")
    }
}

/// The standard form of the name of a locale.
pub(super) fn language_tag(name: &str) -> Tag<String> {
    if name == "root" {
        return Ok("und".to_owned());
    }
    let (base, keywords) = name.split_once('@').unwrap_or((name, ""));
    let base = base.split('.').next().unwrap_or_default();
    let base = renamed(base).unwrap_or(base);
    let parts: Vec<&str> = base.split(['-', '_']).collect();
    let extended = parts.iter().position(|p| p.len() == 1).unwrap_or(parts.len());
    let mut pieces = Pieces::default();
    pieces.read_base(&parts[..extended])?;
    pieces.read_extensions(&parts[extended..])?;
    for option in keywords.split(';').map(str::trim).filter(|o| !o.is_empty()) {
        let (name, value) = option.split_once('=').ok_or(BadTag::Argument)?;
        if value.trim().is_empty() {
            return Err(BadTag::Format);
        }
        pieces.keyword(&name.trim().to_ascii_lowercase(), &value.trim().to_ascii_lowercase())?;
    }
    Ok(pieces.write())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the reference says of a name when a wrong one is an error: its tag, or `!` and the error.
    #[test]
    fn the_names_have_the_form_of_the_reference() {
        let mut wrong = Vec::new();
        for line in include_str!("tags.tsv").lines() {
            let (name, expected) = line.split_once('\t').expect(line);
            let given = match language_tag(name) {
                Ok(tag) if !knows(&language(&tag)) => {
                    let of = language(&tag);
                    format!("!ERROR:  ICU locale \"{tag}\" has unknown language \"{of}\"")
                }
                // Whether it can be opened is not of this module.
                Ok(tag) if expected.contains(&format!("collator for locale \"{tag}\"")) => {
                    expected.to_owned()
                }
                Ok(tag) => tag,
                Err(bad) => format!(
                    "!ERROR:  could not convert locale name \"{name}\" to language tag: {}",
                    bad.name()
                ),
            };
            if given != expected {
                wrong.push(format!("{name}\n  expected {expected}\n  given    {given}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn the_locales_of_the_provider_are_already_in_that_form() {
        assert_eq!(locales().count(), 907);
        for (tag, _) in locales() {
            assert_eq!(language_tag(tag).as_deref(), Ok(tag));
        }
        assert_eq!(locales().nth(2), Some(("af-NA", Some("Afrikaans (Namibia)"))));
    }
}
