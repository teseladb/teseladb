//! The words of a statement of the tests.

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    /// A name or a word, in lower case unless it was quoted.
    Name(String),
    Text(String),
    Number(String),
    /// An operator or a sign.
    Sign(String),
}

fn escaped(chars: &[char], mut at: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    loop {
        let c = *chars.get(at)?;
        at += 1;
        match c {
            '\'' if chars.get(at) == Some(&'\'') => at += 1,
            '\'' => return Some((out, at)),
            '\\' => {
                let e = *chars.get(at)?;
                at += 1;
                out.push(match e {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'x' | 'u' | '0'..='7' => return None,
                    other => other,
                });
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
}

fn quoted(chars: &[char], mut at: usize, quote: char) -> Option<(String, usize)> {
    let mut out = String::new();
    loop {
        let c = *chars.get(at)?;
        at += 1;
        if c == quote {
            if chars.get(at) != Some(&quote) {
                return Some((out, at));
            }
            at += 1;
        }
        out.push(c);
    }
}

/// The words of a text, or `None` when it has something the tests do not read.
pub fn tokens(text: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        let start = at;
        if c.is_whitespace() {
            at += 1;
        } else if c == '-' && chars.get(at + 1) == Some(&'-') {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
        } else if (c == 'E' || c == 'e') && chars.get(at + 1) == Some(&'\'') {
            let (text, end) = escaped(&chars, at + 2)?;
            out.push(Token::Text(text));
            at = end;
        } else if c == '\'' {
            let (text, end) = quoted(&chars, at + 1, '\'')?;
            out.push(Token::Text(text));
            at = end;
        } else if c == '$' && chars.get(at + 1) == Some(&'$') {
            let rest: String = chars[at + 2..].iter().collect();
            let end = rest.find("$$")?;
            out.push(Token::Text(rest[..end].to_owned()));
            at += 4 + rest[..end].chars().count();
        } else if c == '"' {
            let (text, end) = quoted(&chars, at + 1, '"')?;
            out.push(Token::Name(text));
            at = end;
        } else if c.is_alphabetic() || c == '_' {
            while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
                at += 1;
            }
            out.push(Token::Name(chars[start..at].iter().collect::<String>().to_lowercase()));
        } else if c.is_ascii_digit()
            || (c == '.' && chars.get(at + 1).is_some_and(char::is_ascii_digit))
        {
            while at < chars.len()
                && (chars[at].is_ascii_digit()
                    || chars[at] == '.'
                    || (chars[at] == 'e'
                        && chars.get(at + 1).is_some_and(|c| c.is_ascii_digit() || *c == '-'))
                    || (chars[at] == '-' && chars[at - 1] == 'e'))
            {
                at += 1;
            }
            out.push(Token::Number(chars[start..at].iter().collect()));
        } else if let Some(two) = [("::", 2), (":=", 2), ("=>", 2)]
            .iter()
            .find(|(s, _)| chars[at..].iter().take(2).collect::<String>() == **s)
        {
            out.push(Token::Sign(two.0.into()));
            at += two.1;
        } else if "()[],;.:".contains(c) {
            out.push(Token::Sign(c.into()));
            at += 1;
        } else {
            while at < chars.len() && "+-*/<>=~!@#%^&|`?".contains(chars[at]) {
                at += 1;
            }
            if at == start {
                return None;
            }
            let mut sign: String = chars[start..at].iter().collect();
            // A sign at the end is of the next number, unless the operator has one of the others.
            while sign.len() > 1
                && sign.ends_with(['+', '-'])
                && !sign.contains(['~', '!', '@', '#', '%', '^', '&', '|', '`', '?'])
            {
                sign.pop();
                at -= 1;
            }
            out.push(Token::Sign(sign));
        }
    }
    Some(out)
}
