//! The flags of the words and of the affixes. Translated from tsearch/spell.c of the reference (see NOTICE).

use teseladb_rel_core::SqlResult;

use super::super::files::{broken, space};
use super::Ispell;

/// How the flags are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlagMode {
    /// A character.
    #[default]
    Char,
    /// Two characters.
    Long,
    /// A number, and a comma between two of them.
    Num,
}

/// The largest number of a flag.
const MAX_FLAG: i64 = 1 << 16;

/// The number a text starts with and what follows, or `None` if there is none or it does not fit.
pub fn number(text: &str) -> Option<(i64, &str)> {
    let start = text.trim_start_matches(space);
    let digits = start.strip_prefix(['+', '-']).unwrap_or(start);
    let rest = digits.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() == digits.len() {
        return None;
    }
    let number = start[..start.len() - rest.len()].parse().ok()?;
    Some((number, rest))
}

/// The number of a flag and what follows it.
pub fn flag_number(text: &str) -> SqlResult<(i64, &str)> {
    let Some((number, rest)) = number(text) else {
        return Err(broken(format!("invalid affix flag \"{text}\"")));
    };
    if !(0..=MAX_FLAG).contains(&number) {
        return Err(broken(format!("affix flag \"{text}\" is out of range")));
    }
    Ok((number, rest))
}

/// Takes the next flag of a set.
pub fn next_flag(mode: FlagMode, set: &mut &str) -> SqlResult<String> {
    let whole = *set;
    if mode != FlagMode::Num {
        let count = if mode == FlagMode::Long { 2 } else { 1 };
        let end = whole.char_indices().nth(count).map_or(whole.len(), |(at, _)| at);
        if mode == FlagMode::Long && whole.chars().take(count).count() < count {
            let message = format!("invalid affix flag \"{whole}\" with \"long\" flag value");
            return Err(broken(message));
        }
        *set = &whole[end..];
        return Ok(whole[..end].to_owned());
    }
    let (number, mut rest) = flag_number(whole)?;
    let mut comma = false;
    while let Some(c) = rest.chars().next() {
        match c {
            '0'..='9' if comma => break,
            '0'..='9' => return Err(broken(format!("invalid affix flag \"{rest}\""))),
            ',' if comma => return Err(broken(format!("invalid affix flag \"{rest}\""))),
            ',' => comma = true,
            c if space(c) => {}
            _ => return Err(broken(format!("invalid character in affix flag \"{rest}\""))),
        }
        rest = &rest[c.len_utf8()..];
    }
    *set = rest;
    Ok(number.to_string())
}

impl Ispell {
    /// Whether a set of flags has one. All of them have the empty one.
    pub fn has_flag(&self, set: usize, flag: &str) -> SqlResult<bool> {
        if flag.is_empty() {
            return Ok(true);
        }
        let mut set = self.flag_sets.get(set).map_or("", String::as_str);
        while !set.is_empty() {
            if next_flag(self.flag_mode, &mut set)? == flag {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::{FlagMode, next_flag};

    fn all(mode: FlagMode, mut set: &str) -> Result<Vec<String>, String> {
        let mut flags = Vec::new();
        while !set.is_empty() {
            flags.push(next_flag(mode, &mut set).map_err(|e| e.message)?);
        }
        Ok(flags)
    }

    #[test]
    fn flags_are_taken_from_a_set_in_each_mode() {
        assert_eq!(all(FlagMode::Char, "Añ~").unwrap(), ["A", "ñ", "~"]);
        assert_eq!(all(FlagMode::Long, "ABñ*").unwrap(), ["AB", "ñ*"]);
        assert_eq!(all(FlagMode::Num, "200, 0205 ,50").unwrap(), ["200", "205", "50"]);
    }

    #[test]
    fn a_set_with_something_else_says_what_is_wrong() {
        let e = |mode, set| all(mode, set).unwrap_err();
        assert_eq!(e(FlagMode::Long, "ABC"), "invalid affix flag \"C\" with \"long\" flag value");
        assert_eq!(e(FlagMode::Num, "GJUS"), "invalid affix flag \"GJUS\"");
        assert_eq!(e(FlagMode::Num, "302,301,202,303 4"), "invalid affix flag \"4\"");
        assert_eq!(e(FlagMode::Num, "1,,2"), "invalid affix flag \",2\"");
        assert_eq!(e(FlagMode::Num, "1x"), "invalid character in affix flag \"x\"");
        assert_eq!(e(FlagMode::Num, "65537"), "affix flag \"65537\" is out of range");
    }
}
