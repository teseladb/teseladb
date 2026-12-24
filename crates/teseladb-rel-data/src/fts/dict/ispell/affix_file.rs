//! The file of the affixes, in the old format and in the one of the spell checkers. Translated from tsearch/spell.c of the
//! reference (see NOTICE).

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_types::collation::Locale;

use super::super::files::{ConfigFile, broken, is_letter, letters, space};
use super::build::{Builder, CompoundFlag};
use super::flags::{FlagMode, flag_number, number};
use super::{
    Affix, COMPOUND_BEGIN, COMPOUND_FLAG, COMPOUND_FORBID, COMPOUND_LAST, COMPOUND_MIDDLE,
    COMPOUND_ONLY, COMPOUND_PERMIT, CROSS_PRODUCT, Mask,
};

/// The longest field, in bytes with its end.
const FIELD: usize = 8192;

/// The commands about compound words, and what the flag of each one says.
const COMPOUND_COMMANDS: [(&str, u8); 8] = [
    ("COMPOUNDFLAG", COMPOUND_FLAG),
    ("COMPOUNDBEGIN", COMPOUND_BEGIN),
    ("COMPOUNDLAST", COMPOUND_LAST),
    ("COMPOUNDEND", COMPOUND_LAST),
    ("COMPOUNDMIDDLE", COMPOUND_MIDDLE),
    ("ONLYINCOMPOUND", COMPOUND_ONLY),
    ("COMPOUNDPERMITFLAG", COMPOUND_PERMIT),
    ("COMPOUNDFORBIDFLAG", COMPOUND_FORBID),
];

/// Adds a character if there is room for it.
fn put(field: &mut String, c: char) {
    if field.len() + c.len_utf8() < FIELD {
        field.push(c);
    }
}

/// Takes the next field of a line, before a comment.
fn next_field(line: &mut &str) -> Option<String> {
    let start = line.trim_start_matches(space);
    if start.is_empty() || start.starts_with('#') {
        return None;
    }
    let end = start.find(space).unwrap_or(start.len());
    *line = &start[end..];
    let mut field = String::new();
    start[..end].chars().for_each(|c| put(&mut field, c));
    Some(field)
}

/// A rule of the old format, `mask > [-strip,] add`: the mask, what it takes out and what it adds.
fn old_rule(letters: &Locale, line: &str) -> SqlResult<Option<[String; 3]>> {
    enum State {
        WaitMask,
        Mask,
        WaitStrip,
        Strip,
        WaitAdd,
        Add,
    }
    let mut state = State::WaitMask;
    let [mut mask, mut strip, mut add] = [const { String::new() }; 3];
    for c in line.chars() {
        let (letter, wrong) = (is_letter(letters, c), || broken("syntax error"));
        match state {
            State::WaitMask if c == '#' => return Ok(None),
            State::Mask if c == '>' => state = State::WaitStrip,
            State::WaitStrip if c == '-' => state = State::Strip,
            State::Strip if c == ',' => state = State::WaitAdd,
            State::WaitAdd if c == '-' => break,
            State::Add if c == '#' => break,
            _ if space(c) => {}
            State::WaitMask | State::Mask => {
                put(&mut mask, c);
                state = State::Mask;
            }
            State::WaitStrip if letter || c == '\'' => {
                put(&mut add, c);
                state = State::Add;
            }
            State::Strip if letter => put(&mut strip, c),
            State::WaitAdd | State::Add if letter => {
                put(&mut add, c);
                state = State::Add;
            }
            _ => return Err(wrong()),
        }
    }
    let rule = !mask.is_empty() && !(strip.is_empty() && add.is_empty());
    Ok(rule.then_some([mask, strip, add]))
}

impl Builder {
    fn add_compound_flag(&mut self, text: &str, value: u8) -> SqlResult<()> {
        let start = text.trim_start_matches(space);
        if start.is_empty() {
            return Err(broken("syntax error"));
        }
        let mut flag = String::new();
        start.chars().take_while(|c| !space(*c)).for_each(|c| put(&mut flag, c));
        self.compound_flags.push(CompoundFlag { flag, value });
        self.ispell.uses_compounds = true;
        Ok(())
    }

    /// Checks the flags about compound words, now that how they are written is known.
    fn finish_compound_flags(&mut self) -> SqlResult<()> {
        if self.ispell.flag_mode != FlagMode::Num {
            self.compound_flags.sort_by(|a, b| a.flag.cmp(&b.flag));
            return Ok(());
        }
        for flag in &mut self.compound_flags {
            flag.flag = flag_number(&flag.flag)?.0.to_string();
        }
        self.compound_flags.sort_by_key(|f| f.flag.parse::<i64>().unwrap_or(0));
        Ok(())
    }

    /// Reads a file of affixes in either format.
    pub fn read_affixes(&mut self, s: &mut Session, file: &ConfigFile) -> SqlResult<()> {
        let letters = letters(s)?;
        let (mut flag, mut flags) = (String::new(), 0);
        // Which rules follow, once one of the two headers is there.
        let mut suffix = None;
        let (mut old, mut new) = (false, false);
        file.lines(|line| {
            let lower = letters.lower(line);
            if lower.starts_with(['#', '\n']) {
                return Ok(true);
            }
            if lower.starts_with("compoundwords")
                && let Some(at) = line.find(['l', 'L'])
            {
                let rest = line[at..].trim_start_matches(|c| !space(c)).trim_start_matches(space);
                if rest.starts_with(|c: char| c.is_ascii()) {
                    self.add_compound_flag(rest, COMPOUND_FLAG)?;
                }
                old = true;
                return Ok(true);
            }
            for (header, is_suffix) in [("suffixes", true), ("prefixes", false)] {
                if lower.starts_with(header) {
                    (suffix, old) = (Some(is_suffix), true);
                    return Ok(true);
                }
            }
            let is_flag = lower.starts_with("flag");
            if is_flag {
                let rest = line.get(4..).unwrap_or_default().trim_start_matches(space);
                let (value, rest) = match rest.as_bytes().first() {
                    Some(b'*') => (CROSS_PRODUCT, &rest[1..]),
                    Some(b'~') => (COMPOUND_ONLY, &rest[1..]),
                    _ => (0, rest),
                };
                flags = value;
                let rest = rest.strip_prefix('\\').unwrap_or(rest);
                if rest.starts_with(|c: char| c.is_ascii()) {
                    flag = rest[..1].to_owned();
                    let after = &rest[1..];
                    if after.is_empty() || after.starts_with(|c| matches!(c, '#' | ':') || space(c))
                    {
                        old = true;
                        return Ok(true);
                    }
                }
            }
            let commands = ["COMPOUNDFLAG", "COMPOUNDMIN", "PFX", "SFX"];
            if is_flag || commands.iter().any(|c| line.starts_with(c)) {
                if old {
                    let message = "affix file contains both old-style and new-style commands";
                    return Err(broken(message));
                }
                new = true;
                return Ok(false);
            }
            let Some(suffix) = suffix else { return Ok(true) };
            if let Some([mask, strip, add]) = old_rule(&letters, &lower)? {
                let flag = flag.clone();
                let affix = Affix { flag, suffix, flags, mask: Mask::Any, strip, add };
                self.add_affix(s, &letters, &mask, affix)?;
            }
            Ok(true)
        })?;
        if new { self.read_new_format(s, &letters, file) } else { self.finish_compound_flags() }
    }

    /// Reads the options, which may be anywhere in the file.
    fn read_options(&mut self, line: &str) -> SqlResult<()> {
        if let Some((command, value)) = COMPOUND_COMMANDS.iter().find(|(c, _)| line.starts_with(c))
        {
            return self.add_compound_flag(&line[command.len()..], *value);
        }
        let Some(mode) = line.strip_prefix("FLAG") else { return Ok(()) };
        let mode = mode.trim_start_matches(space);
        if mode.starts_with("long") {
            self.ispell.flag_mode = FlagMode::Long;
        } else if mode.starts_with("num") {
            self.ispell.flag_mode = FlagMode::Num;
        } else if !mode.is_empty() && !mode.starts_with("default") {
            return Err(broken(
                "Ispell dictionary supports only \"default\", \"long\", and \"num\" flag values",
            ));
        }
        Ok(())
    }

    /// A line `AF`: how many sets of flags there are, or one of them.
    fn read_alias(&mut self, value: String) -> SqlResult<()> {
        if self.aliases {
            if self.ispell.flag_sets.len() >= self.alias_count {
                let count = self.alias_count - 1;
                let message = format!("number of aliases exceeds specified number {count}");
                return Err(broken(message));
            }
            self.ispell.flag_sets.push(value);
            return Ok(());
        }
        self.aliases = true;
        let count = number(&value).and_then(|(n, _)| i32::try_from(n).ok()).unwrap_or(0);
        if count <= 0 {
            return Err(broken("invalid number of flag vector aliases"));
        }
        self.alias_count = count as usize + 1;
        self.ispell.flag_sets.push(String::new());
        Ok(())
    }

    fn read_new_format(
        &mut self,
        s: &mut Session,
        letters: &Locale,
        file: &ConfigFile,
    ) -> SqlResult<()> {
        let skipped = |line: &str| line.is_empty() || line.starts_with(|c| c == '#' || space(c));
        self.compound_flags.clear();
        self.ispell.uses_compounds = false;
        file.lines(|line| {
            if !skipped(line) {
                self.read_options(line)?;
            }
            Ok(true)
        })?;
        self.finish_compound_flags()?;
        let (mut suffix, mut cross) = (false, 0);
        file.lines(|line| {
            if skipped(line) {
                return Ok(true);
            }
            let mut rest = line;
            let mut fields: Vec<String> = Vec::new();
            while fields.len() < 5
                && let Some(field) = next_field(&mut rest)
            {
                fields.push(field);
            }
            let kind = fields.first().map(|f| letters.lower(f)).unwrap_or_default();
            if kind.starts_with("af") {
                self.read_alias(fields.into_iter().nth(1).unwrap_or_default())?;
                return Ok(true);
            }
            let is_suffix = kind.starts_with("sfx");
            if fields.len() < 4 || !(is_suffix || kind.starts_with("pfx")) {
                return Ok(true);
            }
            let most = match self.ispell.flag_mode {
                FlagMode::Char => 1,
                FlagMode::Long => 2,
                FlagMode::Num => usize::MAX,
            };
            if fields[1].len() > most {
                return Ok(true);
            }
            let [_, flag, strip, add, mask] = match <[String; 5]>::try_from(fields) {
                Ok(fields) => fields,
                // The header of the rules of a flag.
                Err(fields) => {
                    suffix = is_suffix;
                    cross = if fields[2].starts_with(['y', 'Y']) { CROSS_PRODUCT } else { 0 };
                    return Ok(true);
                }
            };
            let (text, set) = add.split_once('/').unwrap_or((&add, ""));
            let flags = cross | self.compound_value(self.flag_set(set)?)?;
            let lower = |t: &str| if t.starts_with('0') { String::new() } else { letters.lower(t) };
            let (strip, add) = (lower(&strip), lower(text));
            let affix = Affix { flag, suffix, flags, mask: Mask::Any, strip, add };
            self.add_affix(s, letters, &letters.lower(&mask), affix)?;
            Ok(true)
        })?;
        if self.aliases && self.ispell.flag_sets.len() != self.alias_count {
            let count = self.alias_count - 1;
            let message = format!("number of aliases is less than specified number {count}");
            return Err(broken(message));
        }
        Ok(())
    }
}
