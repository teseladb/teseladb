//! Soundex and metaphone: codes of how an English word sounds.

/// The length of a soundex code.
pub(super) const SOUNDEX: usize = 4;

/// The digit of each letter; the letters with 0 are not coded.
const SOUNDEX_DIGITS: &[u8; 26] = b"01230120022455012623010202";

/// The digit of a letter. Any other character is its own.
fn soundex_digit(c: u8) -> u8 {
    if c.is_ascii_alphabetic() {
        SOUNDEX_DIGITS[usize::from(c.to_ascii_uppercase() - b'A')]
    } else {
        c
    }
}

/// The soundex code, empty for a text without letters.
pub(super) fn soundex(text: &str) -> String {
    let text = text.as_bytes();
    let Some(first) = text.iter().position(u8::is_ascii_alphabetic) else {
        return String::new();
    };
    let mut code = String::from(char::from(text[first].to_ascii_uppercase()));
    for pair in text[first..].windows(2) {
        if code.len() == SOUNDEX {
            break;
        }
        let digit = soundex_digit(pair[1]);
        if pair[1].is_ascii_alphabetic() && digit != soundex_digit(pair[0]) && digit != b'0' {
            code.push(char::from(digit));
        }
    }
    while code.len() < SOUNDEX {
        code.push('0');
    }
    code
}

/// What `sh` and `th` sound as.
const SH: char = 'X';
const TH: char = '0';

fn is_vowel(c: u8) -> bool {
    matches!(c, b'A' | b'E' | b'I' | b'O' | b'U')
}

/// Whether the letter makes a C or a G before it soft.
fn softens(c: u8) -> bool {
    matches!(c, b'E' | b'I' | b'Y')
}

/// The first `length` sounds of a word, with the letters that are not of the alphabet left out.
pub(super) fn metaphone(word: &str, length: usize) -> String {
    let word = word.as_bytes();
    let at = |i: usize| word.get(i).map_or(0, u8::to_ascii_uppercase);
    let mut code = String::new();
    let Some(mut i) = word.iter().position(u8::is_ascii_alphabetic) else {
        return code;
    };
    // The first sound is apart.
    match (at(i), at(i + 1)) {
        (b'A', b'E') => {
            code.push('E');
            i += 2;
        }
        (b'G' | b'K' | b'P', b'N') => {
            code.push('N');
            i += 2;
        }
        (b'W', next @ (b'H' | b'R')) => {
            code.push(char::from(next));
            i += 2;
        }
        (b'W', next) if is_vowel(next) => {
            code.push('W');
            i += 2;
        }
        (b'X', _) => {
            code.push('S');
            i += 1;
        }
        (vowel, _) if is_vowel(vowel) => {
            code.push(char::from(vowel));
            i += 1;
        }
        _ => {}
    }
    while i < word.len() && code.len() < length {
        let letter = at(i);
        let before = |n: usize| i.checked_sub(n).map_or(0, at);
        let mut skipped = 0;
        // Doubles are one, but not CC.
        if letter.is_ascii_alphabetic() && (letter != before(1) || letter == b'C') {
            let (sound, more) = sound(letter, before, |n| at(i + n));
            code.extend(sound);
            skipped = more;
            if letter == b'X' && code.len() < length {
                code.push('S');
            }
        }
        i += 1 + skipped;
    }
    code
}

/// The sound of a letter and how many of those after it are in it.
fn sound(
    letter: u8,
    before: impl Fn(usize) -> u8,
    after: impl Fn(usize) -> u8,
) -> (Option<char>, usize) {
    let (last, next) = (before(1), after(1));
    // `-IA-` and `-IO-`, which turn an S and a T into a `sh`.
    let sh = next == b'I' && matches!(after(2), b'O' | b'A');
    let sound = match letter {
        b'B' => (last != b'M').then_some('B'),
        b'C' if softens(next) => match (next, after(2), last) {
            (b'I', b'A', _) => Some(SH),
            (_, _, b'S') => None,
            _ => Some('S'),
        },
        // "Christ", "School"
        b'C' if next == b'H' => {
            return (Some(if after(2) == b'R' || last == b'S' { 'K' } else { SH }), 1);
        }
        b'C' | b'Q' => Some('K'),
        b'D' if next == b'G' && softens(after(2)) => return (Some('J'), 1),
        b'D' => Some('T'),
        b'G' if next == b'H' => {
            let silent = matches!(before(3), b'B' | b'D' | b'H') || before(4) == b'H';
            return if silent { (None, 0) } else { (Some('F'), 1) };
        }
        b'G' if next == b'N' => {
            let end = !after(2).is_ascii_alphabetic() || (after(2) == b'E' && after(3) == b'D');
            (!end).then_some('K')
        }
        b'G' if softens(next) && last != b'G' => Some('J'),
        b'G' => Some('K'),
        b'H' => {
            (is_vowel(next) && !matches!(last, b'C' | b'G' | b'P' | b'S' | b'T')).then_some('H')
        }
        b'K' => (last != b'C').then_some('K'),
        b'P' => Some(if next == b'H' { 'F' } else { 'P' }),
        b'S' | b'T' if sh => Some(SH),
        b'S' if next == b'H' => return (Some(SH), 1),
        b'S' if next == b'C' && after(2) == b'H' && after(3) == b'W' => return (Some(SH), 2),
        b'S' | b'Z' => Some('S'),
        b'T' if next == b'H' => return (Some(TH), 1),
        b'T' => Some('T'),
        b'V' => Some('F'),
        b'W' | b'Y' => is_vowel(next).then_some(char::from(letter)),
        // And an S after it.
        b'X' => Some('K'),
        b'F' | b'J' | b'L' | b'M' | b'N' | b'R' => Some(char::from(letter)),
        _ => None,
    };
    (sound, 0)
}
