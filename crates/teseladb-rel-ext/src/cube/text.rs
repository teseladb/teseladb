//! The text of a `cube`: `1,2` or `(1,2)` for a point and `(1,2),(3,4)` or `[(1,2),(3,4)]` for a box.

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_types::float::{format_f64, parse_f64};

use super::value::{Cube, MAX_DIMENSIONS};

struct Scanner<'a> {
    rest: &'a str,
}

fn invalid(detail: String) -> SqlError {
    let message = "invalid input syntax for cube";
    SqlError::new(states::INVALID_TEXT_REPRESENTATION, message).detail(detail)
}

/// How many bytes a number at the start of a text has, or zero without one.
fn number_length(text: &str) -> usize {
    let bytes = text.as_bytes();
    let digits = |from: usize| bytes[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let sign = |from: usize| usize::from(matches!(bytes.get(from), Some(b'+' | b'-')));
    let starts = |from: usize, word: &str| {
        text.get(from..from + word.len()).is_some_and(|t| t.eq_ignore_ascii_case(word))
    };
    if starts(0, "nan") {
        return 3;
    }
    let start = sign(0);
    for word in ["infinity", "inf"] {
        if starts(start, word) {
            return start + word.len();
        }
    }
    let whole = digits(start);
    let mut end = start + whole;
    if bytes.get(end) == Some(&b'.') {
        let fraction = digits(end + 1);
        if whole + fraction > 0 {
            end += 1 + fraction;
        }
    }
    if end == start {
        return 0;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let exponent = end + 1 + sign(end + 1);
        let digits = digits(exponent);
        if digits > 0 {
            return exponent + digits;
        }
    }
    end
}

impl<'a> Scanner<'a> {
    /// The next word, without going over it: a number or a character. The empty one is the end.
    fn peek(&mut self) -> &'a str {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0c', '\x0b']);
        let length = match number_length(self.rest) {
            0 => self.rest.chars().next().map_or(0, char::len_utf8),
            length => length,
        };
        &self.rest[..length]
    }

    fn wrong(&mut self) -> SqlError {
        match self.peek() {
            "" => invalid("syntax error at end of input".to_owned()),
            word => invalid(format!("syntax error at or near \"{word}\"")),
        }
    }

    /// Goes over a word if it is the next one.
    fn take(&mut self, word: &str) -> bool {
        let found = self.peek() == word;
        if found {
            self.rest = &self.rest[word.len()..];
        }
        found
    }

    fn expect(&mut self, word: &str) -> SqlResult<()> {
        if self.take(word) { Ok(()) } else { Err(self.wrong()) }
    }

    /// The end, which for the reference is also whatever is not of ASCII.
    fn at_end(&mut self) -> bool {
        self.peek().chars().next().is_none_or(|c| !c.is_ascii())
    }

    fn list(&mut self) -> SqlResult<Vec<&'a str>> {
        let mut numbers = Vec::new();
        loop {
            let word = self.peek();
            if number_length(word) == 0 {
                return Err(self.wrong());
            }
            self.rest = &self.rest[word.len()..];
            numbers.push(word);
            if !self.take(",") {
                return Ok(numbers);
            }
        }
    }

    /// The numbers of a corner, after its parenthesis.
    fn corner(&mut self) -> SqlResult<Vec<&'a str>> {
        if self.take(")") {
            return Ok(Vec::new());
        }
        let numbers = self.list()?;
        self.expect(")")?;
        Ok(numbers)
    }
}

fn read(numbers: &[&str]) -> SqlResult<Vec<f64>> {
    numbers.iter().map(|n| parse_f64(n)).collect()
}

fn check(numbers: &[&str]) -> SqlResult<()> {
    if numbers.len() <= MAX_DIMENSIONS {
        return Ok(());
    }
    Err(invalid(format!("A cube cannot have more than {MAX_DIMENSIONS} dimensions.")))
}

fn point(numbers: &[&str]) -> SqlResult<Cube> {
    check(numbers)?;
    read(numbers).map(Cube::point)
}

fn cube(first: &[&str], second: &[&str]) -> SqlResult<Cube> {
    if first.len() != second.len() {
        let [first, second] = [first, second].map(|corner| corner.join(","));
        return Err(invalid(format!("Different point dimensions in ({first}) and ({second}).")));
    }
    check(first)?;
    Ok(Cube::new(read(first)?, read(second)?))
}

/// Reads a box. What is wrong with its numbers comes before what is left after them.
pub(super) fn parse(text: &str) -> SqlResult<Cube> {
    let scanner = &mut Scanner { rest: text };
    let made = if scanner.take("[") {
        scanner.expect("(")?;
        let first = scanner.corner()?;
        scanner.expect(",")?;
        scanner.expect("(")?;
        let second = scanner.corner()?;
        scanner.expect("]")?;
        cube(&first, &second)?
    } else if scanner.take("(") {
        let first = scanner.corner()?;
        if scanner.take(",") {
            scanner.expect("(")?;
            cube(&first, &scanner.corner()?)?
        } else {
            point(&first)?
        }
    } else {
        point(&scanner.list()?)?
    };
    if scanner.at_end() { Ok(made) } else { Err(scanner.wrong()) }
}

/// Writes a box, with the digits that the session asks for.
pub(super) fn write(cube: &Cube, digits: i64) -> String {
    let corner = |numbers: &[f64]| {
        let numbers: Vec<String> = numbers.iter().map(|n| format_f64(*n, digits)).collect();
        format!("({})", numbers.join(", "))
    };
    let [first, second] = cube.corners().map(corner);
    if cube.is_point() { first } else { format!("{first},{second}") }
}
