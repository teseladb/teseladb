//! The abbreviations of time zones that a session knows whatever its zone, from the sets that `timezone_abbreviations`
//! names.

/// What an abbreviation means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    /// Always the same seconds east of UTC, and whether it is daylight saving time.
    Fixed(i32, bool),
    /// What it means in a zone at each moment.
    In(&'static str),
}

/// A set of abbreviations, in order.
#[derive(Debug)]
pub struct Abbreviations {
    entries: Vec<(String, Meaning)>,
}

const DEFAULT: &str = include_str!("abbreviations/default.txt");
const AUSTRALIA: &str = include_str!("abbreviations/australia.txt");
const INDIA: &str = include_str!("abbreviations/india.txt");

/// How many bytes of a word are compared.
pub const MAX_TOKEN: usize = 10;

impl Abbreviations {
    /// The set with a name.
    pub fn named(name: &str) -> Option<Abbreviations> {
        let changes = match name {
            "Default" => "",
            "Australia" => AUSTRALIA,
            "India" => INDIA,
            _ => return None,
        };
        let mut set = Abbreviations { entries: vec![] };
        DEFAULT.lines().chain(changes.lines()).filter_map(entry).for_each(|e| set.add(e));
        Some(set)
    }

    fn add(&mut self, (name, meaning): (String, Meaning)) {
        match self.entries.binary_search_by(|e| e.0.cmp(&name)) {
            Ok(at) => self.entries[at].1 = meaning,
            Err(at) => self.entries.insert(at, (name, meaning)),
        }
    }

    /// What a word in lower case means.
    pub fn get(&self, word: &str) -> Option<Meaning> {
        let word = &word.as_bytes()[..word.len().min(MAX_TOKEN)];
        let at = self.entries.binary_search_by(|e| e.0.as_bytes().cmp(word)).ok()?;
        Some(self.entries[at].1)
    }

    /// All of them, in order.
    pub fn entries(&self) -> &[(String, Meaning)] {
        &self.entries
    }
}

fn entry(line: &'static str) -> Option<(String, Meaning)> {
    let mut words = line.split(' ');
    let (name, value) = (words.next()?, words.next()?);
    let meaning = match value.parse() {
        Ok(east) => Meaning::Fixed(east, words.next().is_some()),
        Err(_) => Meaning::In(value),
    };
    Some((name.to_ascii_lowercase(), meaning))
}
